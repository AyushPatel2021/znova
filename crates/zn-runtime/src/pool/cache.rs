//! The runtimes kept between calls, accounted by their measured memory against one budget for the
//! whole pool (docs/decisions.md 2.1 "Runtime cache by memory"; RT-1).
//!
//! A runtime lives on its engine thread (it is not `Send`), but its account lives here, shared by
//! every thread: its bytes as last measured ([`crate::LogicInstance::memory_held`], read after its
//! build and after each call, a field read; the thread re-measures each runtime called since its
//! last measure once a tick, [`Cache::resize`]), whether a call is running on it, and when it was
//! last used. When the runtimes kept would pass [`PoolConfig::memory_budget`], the least recently used
//! idle ones go, whichever thread holds them; when one tenant's would pass its share
//! ([`PoolConfig::tenant_memory`]), that tenant's own least recently used idle ones go first, so a
//! tenant never pushes out others' runtimes beyond its share (CLAUDE.md rule 18).
//!
//! A runtime running a call is never evicted. Each thread runs one call at a time and a runtime
//! holds at most [`Limits::memory_bytes`](crate::Limits::memory_bytes), which `PoolConfig::validate`
//! makes fit the budget `threads` times over, so evicting every idle runtime always makes room. The
//! same holds per tenant only up to its running calls: a tenant whose runtimes on several threads
//! all run at once may pass its share by those, never by an idle one.
//!
//! A runtime of another thread is evicted here at once (its bytes leave the account) and handed to
//! its thread through an inbox, which the thread empties before its next call and at least every
//! tick. So the memory itself is freed within the longer of one tick and the call that thread is
//! running (up to the call's deadline): until then it counts as unfreed ([`CacheStats::unfreed`]),
//! and real memory may pass the budget by those bytes. Every account carries an id, so a thread
//! never drops a newer runtime for an older eviction of the same key.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{ModuleKey, PoolConfig};

/// Why a kept runtime was dropped (rule 20: counted per reason).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    /// The pool's memory budget needed the room.
    Memory,
    /// Its tenant's share of the budget needed the room.
    Share,
    /// Unused for [`PoolConfig::idle`].
    Idle,
    /// Its module was reinstalled at another version, or uninstalled.
    Version,
    /// It hit a limit (CPU or memory) and is never trusted again.
    Limit,
    /// Its thread recovered from a panic.
    Panic,
}

/// The least a kept runtime is accounted at, whatever it measured: an engine runtime holds more
/// (QuickJS-ng about 105 KiB empty), so this only keeps an engine that reports nothing from
/// keeping runtimes without bound.
pub(super) const FLOOR: usize = 64 << 10;

/// A runtime evicted from the account that its thread still has to drop: its key and its id.
pub(super) type Evicted = (Arc<ModuleKey>, u64);

/// What the cache holds now and what it dropped since start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct CacheStats {
    pub runtimes: u64,
    pub bytes: u64,
    pub memory: u64,
    pub share: u64,
    pub idle: u64,
    pub version: u64,
    pub limit: u64,
    pub panic: u64,
    /// Bytes of runtimes evicted from the account whose thread has not dropped them yet.
    pub unfreed: u64,
}

struct Entry {
    key: Arc<ModuleKey>,
    thread: usize,
    id: u64,
    bytes: usize,
    /// When it was last used, while no call runs on it; `None` while one does.
    idle_since: Option<u64>,
}

#[derive(Default)]
struct Tenant {
    bytes: usize,
    runtimes: usize,
    /// The tenant's idle runtimes, least recently used first.
    idle: BTreeMap<u64, Arc<ModuleKey>>,
}

struct Index {
    entries: HashMap<Arc<ModuleKey>, Entry>,
    /// Every idle runtime, least recently used first.
    idle: BTreeMap<u64, Arc<ModuleKey>>,
    tenants: HashMap<i64, Tenant>,
    /// Per thread: its runtimes evicted by another thread, still to drop, and their bytes.
    inbox: Vec<Vec<Evicted>>,
    unfreed: Vec<usize>,
    bytes: usize,
    /// A logical clock: ids and use times, never repeated.
    clock: u64,
    dropped: CacheStats,
}

pub(super) struct Cache {
    budget: usize,
    share: usize,
    index: Mutex<Index>,
    /// Per thread: its inbox holds something (read without the lock on every call).
    pending: Vec<AtomicBool>,
}

impl Cache {
    pub(super) fn new(config: &PoolConfig) -> Self {
        Self {
            budget: config.memory_budget,
            share: config.tenant_memory,
            index: Mutex::new(Index {
                entries: HashMap::new(),
                idle: BTreeMap::new(),
                tenants: HashMap::new(),
                inbox: (0..config.threads).map(|_| Vec::new()).collect(),
                unfreed: vec![0; config.threads],
                bytes: 0,
                clock: 0,
                dropped: CacheStats::default(),
            }),
            pending: (0..config.threads)
                .map(|_| AtomicBool::new(false))
                .collect(),
        }
    }

    /// Accounts a runtime `thread` just built for `key`, holding `bytes`, with a call about to run
    /// on it, and evicts what no longer fits. Returns its id and `thread`'s own runtimes evicted
    /// for it (the caller drops them); other threads' go to their inboxes.
    pub(super) fn admit(
        &self,
        thread: usize,
        key: &ModuleKey,
        bytes: usize,
    ) -> (u64, Vec<Evicted>) {
        let bytes = bytes.max(FLOOR);
        let mut index = self.lock();
        // An account left for the key (its thread drops the runtime before it builds again) is
        // replaced; the thread already let go of that runtime.
        if let Some(old) = index.entries.get(key).map(|e| e.id) {
            index.remove(key, old);
        }
        index.clock += 1;
        let id = index.clock;
        let key = Arc::new(key.clone());
        let tenant = index.tenants.entry(key.tenant).or_default();
        tenant.bytes = tenant.bytes.saturating_add(bytes);
        tenant.runtimes += 1;
        index.bytes = index.bytes.saturating_add(bytes);
        index.entries.insert(
            Arc::clone(&key),
            Entry {
                key: Arc::clone(&key),
                thread,
                id,
                bytes,
                idle_since: None,
            },
        );
        let own = self.fit(&mut index, key.tenant, thread);
        (id, own)
    }

    /// Takes the runtime `id` of `key` for a call: true while it is still accounted, and then no
    /// other thread evicts it until [`Cache::release`]. False when it was evicted meanwhile (the
    /// caller drops it and builds another).
    pub(super) fn take(&self, key: &ModuleKey, id: u64) -> bool {
        let mut index = self.lock();
        let Some(entry) = index.entries.get_mut(key).filter(|e| e.id == id) else {
            return false;
        };
        if let Some(since) = entry.idle_since.take() {
            let tenant = entry.key.tenant;
            index.idle.remove(&since);
            if let Some(t) = index.tenants.get_mut(&tenant) {
                t.idle.remove(&since);
            }
        }
        true
    }

    /// Gives back the runtime `id` of `key` after its call, holding `bytes` now, and evicts what no
    /// longer fits; returns `thread`'s own runtimes evicted (possibly this one), or `None` when the
    /// runtime has no account (the caller drops it: an untracked runtime would escape the budget).
    pub(super) fn release(
        &self,
        thread: usize,
        key: &ModuleKey,
        id: u64,
        bytes: usize,
    ) -> Option<Vec<Evicted>> {
        let bytes = bytes.max(FLOOR);
        let mut index = self.lock();
        index.clock += 1;
        let now = index.clock;
        let entry = index.entries.get_mut(key).filter(|e| e.id == id)?;
        let (was, shared) = (entry.bytes, Arc::clone(&entry.key));
        entry.bytes = bytes;
        if let Some(since) = entry.idle_since.replace(now) {
            // Not taken (a release without a take): its old place in the order goes.
            index.idle.remove(&since);
            if let Some(t) = index.tenants.get_mut(&shared.tenant) {
                t.idle.remove(&since);
            }
        }
        index.bytes = index.bytes.saturating_sub(was).saturating_add(bytes);
        let tenant = index.tenants.entry(shared.tenant).or_default();
        tenant.bytes = tenant.bytes.saturating_sub(was).saturating_add(bytes);
        tenant.idle.insert(now, Arc::clone(&shared));
        index.idle.insert(now, Arc::clone(&shared));
        Some(self.fit(&mut index, shared.tenant, thread))
    }

    /// Drops the account of the runtime `id` of `key`, which its own thread let go for `reason`.
    pub(super) fn forget(&self, key: &ModuleKey, id: u64, reason: Reason) {
        let mut index = self.lock();
        if index.remove(key, id) {
            index.count(reason);
        }
    }

    /// Accounts the idle runtime `id` of `key` at `bytes`, as its thread re-measured it, without
    /// moving it in the order, and evicts what no longer fits; returns `thread`'s own runtimes
    /// evicted (possibly this one), or `None` when it has no account (the caller drops it).
    pub(super) fn resize(
        &self,
        thread: usize,
        key: &ModuleKey,
        id: u64,
        bytes: usize,
    ) -> Option<Vec<Evicted>> {
        let bytes = bytes.max(FLOOR);
        let mut index = self.lock();
        let entry = index.entries.get_mut(key).filter(|e| e.id == id)?;
        let (was, tenant) = (entry.bytes, entry.key.tenant);
        entry.bytes = bytes;
        index.bytes = index.bytes.saturating_sub(was).saturating_add(bytes);
        if let Some(t) = index.tenants.get_mut(&tenant) {
            t.bytes = t.bytes.saturating_sub(was).saturating_add(bytes);
        }
        Some(self.fit(&mut index, tenant, thread))
    }

    /// `thread`'s runtimes evicted by other threads since it last looked; cheap when there are none.
    pub(super) fn inbox(&self, thread: usize) -> Vec<Evicted> {
        let Some(pending) = self.pending.get(thread) else {
            return Vec::new();
        };
        // A plain load first: the common case writes nothing to a line other threads may write.
        if !pending.load(Ordering::Acquire) || !pending.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        let mut index = self.lock();
        if let Some(bytes) = index.unfreed.get_mut(thread) {
            *bytes = 0;
        }
        index
            .inbox
            .get_mut(thread)
            .map_or_else(Vec::new, std::mem::take)
    }

    pub(super) fn stats(&self) -> CacheStats {
        let index = self.lock();
        CacheStats {
            runtimes: u64::try_from(index.entries.len()).unwrap_or(u64::MAX),
            bytes: u64::try_from(index.bytes).unwrap_or(u64::MAX),
            unfreed: u64::try_from(index.unfreed.iter().sum::<usize>()).unwrap_or(u64::MAX),
            ..index.dropped
        }
    }

    fn lock(&self) -> MutexGuard<'_, Index> {
        // Nothing under the lock panics, and every update leaves the index whole.
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Evicts idle runtimes until `tenant` is within its share and the pool within its budget:
    /// the tenant's own least recently used first, then anyone's. Returns `thread`'s own.
    fn fit(&self, index: &mut Index, tenant: i64, thread: usize) -> Vec<Evicted> {
        let mut own = Vec::new();
        while index
            .tenants
            .get(&tenant)
            .is_some_and(|t| t.bytes > self.share)
        {
            let oldest = index
                .tenants
                .get(&tenant)
                .and_then(|t| t.idle.first_key_value())
                .map(|(_, k)| Arc::clone(k));
            let Some(key) = oldest else { break };
            self.evict(index, &key, Reason::Share, thread, &mut own);
        }
        while index.bytes > self.budget {
            let Some(key) = index.idle.first_key_value().map(|(_, k)| Arc::clone(k)) else {
                break;
            };
            self.evict(index, &key, Reason::Memory, thread, &mut own);
        }
        own
    }

    fn evict(
        &self,
        index: &mut Index,
        key: &Arc<ModuleKey>,
        reason: Reason,
        thread: usize,
        own: &mut Vec<Evicted>,
    ) {
        let Some((owner, id, bytes)) = index.entries.get(&**key).map(|e| (e.thread, e.id, e.bytes))
        else {
            return;
        };
        index.remove(key, id);
        index.count(reason);
        if owner == thread {
            own.push((Arc::clone(key), id));
        } else if let (Some(inbox), Some(pending)) =
            (index.inbox.get_mut(owner), self.pending.get(owner))
        {
            inbox.push((Arc::clone(key), id));
            if let Some(unfreed) = index.unfreed.get_mut(owner) {
                *unfreed = unfreed.saturating_add(bytes);
            }
            pending.store(true, Ordering::Release);
        }
    }
}

impl Index {
    /// Removes the account `id` of `key`; false when there is none.
    fn remove(&mut self, key: &ModuleKey, id: u64) -> bool {
        if self.entries.get(key).is_none_or(|e| e.id != id) {
            return false;
        }
        let Some(entry) = self.entries.remove(key) else {
            return false;
        };
        if let Some(since) = entry.idle_since {
            self.idle.remove(&since);
        }
        self.bytes = self.bytes.saturating_sub(entry.bytes);
        let tenant = entry.key.tenant;
        if let Some(t) = self.tenants.get_mut(&tenant) {
            if let Some(since) = entry.idle_since {
                t.idle.remove(&since);
            }
            t.bytes = t.bytes.saturating_sub(entry.bytes);
            t.runtimes = t.runtimes.saturating_sub(1);
            if t.runtimes == 0 {
                self.tenants.remove(&tenant);
            }
        }
        true
    }

    fn count(&mut self, reason: Reason) {
        let d = &mut self.dropped;
        let n = match reason {
            Reason::Memory => &mut d.memory,
            Reason::Share => &mut d.share,
            Reason::Idle => &mut d.idle,
            Reason::Version => &mut d.version,
            Reason::Limit => &mut d.limit,
            Reason::Panic => &mut d.panic,
        };
        *n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    /// A cache of `threads` threads, a budget and a tenant share, in MiB.
    fn cache(threads: usize, budget: usize, share: usize) -> Cache {
        Cache::new(&PoolConfig {
            threads,
            memory_budget: budget * MIB,
            tenant_memory: share * MIB,
            ..PoolConfig::default()
        })
    }

    fn key(tenant: i64, module: &str) -> ModuleKey {
        ModuleKey::new(tenant, module)
    }

    /// Admits and releases at once: an idle runtime of `mib` MiB on `thread`.
    fn kept(c: &Cache, thread: usize, k: &ModuleKey, mib: usize) -> u64 {
        let (id, own) = c.admit(thread, k, mib * MIB);
        assert_eq!(keys(&own), Vec::<(i64, &str)>::new());
        assert_eq!(
            keys(&got(c.release(thread, k, id, mib * MIB))),
            Vec::<(i64, &str)>::new()
        );
        id
    }

    /// The evicted runtimes of a release or resize that found its account.
    fn got(evicted: Option<Vec<Evicted>>) -> Vec<Evicted> {
        evicted.expect("the runtime is accounted")
    }

    fn keys(evicted: &[Evicted]) -> Vec<(i64, &str)> {
        evicted
            .iter()
            .map(|(k, _)| (k.tenant, k.module.as_str()))
            .collect()
    }

    #[test]
    fn an_account_is_taken_only_by_its_id_and_only_while_it_lasts() {
        let c = cache(1, 64, 64);
        let k = key(1, "m");
        assert!(!c.take(&k, 1), "nothing accounted");
        let id = kept(&c, 0, &k, 1);
        assert!(!c.take(&k, id + 1), "another id");
        assert!(c.take(&k, id));
        assert!(c.take(&k, id), "taken twice: still accounted");
        assert_eq!(c.release(0, &k, id + 1, MIB), None, "another id");
        assert_eq!(c.resize(0, &k, id + 1, MIB), None, "another id");
        // Released twice without a take: the second moves it in the order, nothing more.
        assert_eq!(
            keys(&got(c.release(0, &k, id, MIB))),
            Vec::<(i64, &str)>::new()
        );
        assert_eq!(
            keys(&got(c.release(0, &k, id, 2 * MIB))),
            Vec::<(i64, &str)>::new()
        );
        let s = c.stats();
        assert_eq!((s.runtimes, s.bytes), (1, 2 << 20));
        c.forget(&k, id + 1, Reason::Idle);
        assert_eq!(c.stats().idle, 0, "another id is not forgotten");
        c.forget(&k, id, Reason::Idle);
        let s = c.stats();
        assert_eq!((s.runtimes, s.bytes, s.idle), (0, 0, 1));
        assert_eq!(c.lock().tenants.len(), 0, "no tenant left without runtimes");
        assert_eq!(c.lock().idle.len(), 0);
    }

    #[test]
    fn a_runtime_counts_at_least_the_floor() {
        let c = cache(1, 64, 64);
        let k = key(1, "m");
        let (id, _) = c.admit(0, &k, 0);
        assert_eq!(c.stats().bytes, 64 << 10);
        got(c.release(0, &k, id, 1));
        assert_eq!(c.stats().bytes, 64 << 10);
    }

    #[test]
    fn a_new_account_for_a_key_replaces_the_old_one() {
        let c = cache(1, 64, 64);
        let k = key(1, "m");
        let old = kept(&c, 0, &k, 4);
        let new = kept(&c, 0, &k, 2);
        assert_ne!(old, new);
        assert!(!c.take(&k, old));
        let s = c.stats();
        assert_eq!((s.runtimes, s.bytes, s.memory), (1, 2 << 20, 0));
    }

    #[test]
    fn the_budget_evicts_the_least_recently_used_idle_runtime_of_any_thread() {
        let c = cache(2, 128, 128);
        let (k1, k2, k3) = (key(1, "m"), key(2, "m"), key(3, "m"));
        let a_id = kept(&c, 0, &k1, 60);
        kept(&c, 1, &k2, 60);
        // A third on thread 1 passes the budget: the oldest (thread 0's) goes to thread 0's inbox.
        let (_, own) = c.admit(1, &k3, 60 * MIB);
        assert_eq!(keys(&own), Vec::<(i64, &str)>::new(), "not thread 1's own");
        assert_eq!(keys(&c.inbox(1)), Vec::<(i64, &str)>::new());
        let inbox = c.inbox(0);
        assert_eq!(keys(&inbox), vec![(1, "m")]);
        assert_eq!(inbox.first().map(|e| e.1), Some(a_id));
        assert_eq!(keys(&c.inbox(0)), Vec::<(i64, &str)>::new(), "emptied");
        assert_eq!(
            keys(&c.inbox(7)),
            Vec::<(i64, &str)>::new(),
            "no such thread"
        );
        let s = c.stats();
        assert_eq!((s.runtimes, s.bytes, s.memory), (2, 120 << 20, 1));
    }

    #[test]
    fn a_runtime_running_a_call_is_never_evicted() {
        let c = cache(2, 128, 128);
        let (k1, k2, k3) = (key(1, "m"), key(2, "m"), key(3, "m"));
        let a_id = kept(&c, 0, &k1, 60);
        assert!(c.take(&k1, a_id), "a call runs on it");
        kept(&c, 1, &k2, 60);
        // Past the budget: b goes (idle), never a (running), and d stays (being admitted).
        let (_, own) = c.admit(1, &k3, 60 * MIB);
        assert_eq!(keys(&own), vec![(2, "m")], "thread 1's own");
        // Every one running: past the budget, nothing to evict, nothing breaks.
        let (k4, k5) = (key(4, "m"), key(5, "m"));
        let (_, own) = c.admit(1, &k4, 60 * MIB);
        assert_eq!(keys(&own), Vec::<(i64, &str)>::new());
        assert_eq!(c.stats().bytes, 180 << 20, "over while every runtime runs");
        let (_, own) = c.admit(0, &k5, MIB);
        assert_eq!(keys(&own), Vec::<(i64, &str)>::new());
        // a's call ends: it is the oldest idle one now and goes, back within the budget.
        let own = got(c.release(0, &k1, a_id, 60 * MIB));
        assert_eq!(keys(&own), vec![(1, "m")]);
        assert_eq!(c.stats().bytes, 121 << 20);
    }

    #[test]
    fn a_tenant_past_its_share_loses_its_own_runtimes_first() {
        let c = cache(1, 256, 64);
        kept(&c, 0, &key(2, "m0"), 30);
        for i in 0..4 {
            kept(&c, 0, &key(1, &format!("m{i}")), 16);
        }
        let s = c.stats();
        assert_eq!((s.share, s.memory), (0, 0));
        // The fifth passes the share: tenant 1's oldest goes, tenant 2's stays.
        let (_, own) = c.admit(0, &key(1, "m4"), 16 * MIB);
        assert_eq!(keys(&own), vec![(1, "m0")]);
        let s = c.stats();
        assert_eq!((s.share, s.memory, s.runtimes), (1, 0, 5));
        // A runtime that grows past the share alone on its release: the tenant's others go.
        let id = c.lock().entries.get(&key(1, "m4")).map(|e| e.id);
        let own = got(c.release(0, &key(1, "m4"), id.unwrap_or_default(), 64 * MIB));
        assert_eq!(keys(&own), vec![(1, "m1"), (1, "m2"), (1, "m3")]);
        let s = c.stats();
        assert_eq!((s.share, s.runtimes, s.bytes), (4, 2, 94 << 20));
    }

    #[test]
    fn every_reason_is_counted_apart() {
        let c = cache(1, 64, 64);
        let reasons = [
            Reason::Memory,
            Reason::Share,
            Reason::Idle,
            Reason::Version,
            Reason::Limit,
            Reason::Panic,
        ];
        for (i, reason) in reasons.into_iter().enumerate() {
            let k = key(i64::try_from(i).unwrap_or(0), "m");
            let id = kept(&c, 0, &k, 1);
            c.forget(&k, id, reason);
        }
        let s = c.stats();
        assert_eq!(
            (s.memory, s.share, s.idle, s.version, s.limit, s.panic),
            (1, 1, 1, 1, 1, 1)
        );
        assert_eq!((s.runtimes, s.bytes), (0, 0));
    }

    #[test]
    fn a_resize_accounts_a_runtime_again_in_place_and_evicts_what_no_longer_fits() {
        let c = cache(1, 64, 64);
        let (k1, k2) = (key(1, "m"), key(2, "m"));
        let first = kept(&c, 0, &k1, 10);
        kept(&c, 0, &k2, 10);
        // k1 grew between measures: it keeps its place (still the oldest) and fits.
        assert_eq!(
            keys(&got(c.resize(0, &k1, first, 30 * MIB))),
            Vec::<(i64, &str)>::new()
        );
        assert_eq!(c.stats().bytes, 40 << 20);
        // k1 grows past the budget: the oldest idle runtime goes, here k1 itself.
        assert_eq!(
            keys(&got(c.resize(0, &k1, first, 60 * MIB))),
            vec![(1, "m")]
        );
        let s = c.stats();
        assert_eq!((s.runtimes, s.bytes, s.memory), (1, 10 << 20, 1));
    }

    #[test]
    fn bytes_evicted_for_another_thread_count_as_unfreed_until_it_looks() {
        let c = cache(2, 128, 128);
        kept(&c, 0, &key(1, "m"), 60);
        kept(&c, 1, &key(2, "m"), 60);
        let (_, own) = c.admit(1, &key(3, "m"), 60 * MIB);
        assert_eq!(keys(&own), Vec::<(i64, &str)>::new());
        assert_eq!(c.stats().unfreed, 60 << 20, "thread 0 has not looked yet");
        assert_eq!(keys(&c.inbox(1)), Vec::<(i64, &str)>::new());
        assert_eq!(c.stats().unfreed, 60 << 20, "only its own thread frees it");
        assert_eq!(keys(&c.inbox(0)), vec![(1, "m")]);
        assert_eq!(c.stats().unfreed, 0);
    }
}
