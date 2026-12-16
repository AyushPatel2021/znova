//! The runtimes kept between calls, accounted by their measured memory against one budget for the
//! whole pool (docs/decisions.md 2.1 "Runtime cache by memory"; RT-1).
//!
//! A runtime lives on its engine thread (it is not `Send`), but its account lives here, shared by
//! every thread: its bytes as last measured ([`crate::LogicInstance::memory_held`], read after its
//! build and after each call, a field read), whether a call is running on it, and when it was last
//! used. When the runtimes kept would pass [`PoolConfig::memory_budget`], the least recently used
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
//! tick, so the memory itself is freed within one tick. Every account carries an id, so a thread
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
    /// Per thread: its runtimes evicted by another thread, still to drop.
    inbox: Vec<Vec<Evicted>>,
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
    /// longer fits; returns `thread`'s own runtimes evicted (possibly this one).
    pub(super) fn release(
        &self,
        thread: usize,
        key: &ModuleKey,
        id: u64,
        bytes: usize,
    ) -> Vec<Evicted> {
        let bytes = bytes.max(FLOOR);
        let mut index = self.lock();
        index.clock += 1;
        let now = index.clock;
        let Some(entry) = index.entries.get_mut(key).filter(|e| e.id == id) else {
            return Vec::new();
        };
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
        self.fit(&mut index, shared.tenant, thread)
    }

    /// Drops the account of the runtime `id` of `key`, which its own thread let go for `reason`.
    pub(super) fn forget(&self, key: &ModuleKey, id: u64, reason: Reason) {
        let mut index = self.lock();
        if index.remove(key, id) {
            index.count(reason);
        }
    }

    /// `thread`'s runtimes evicted by other threads since it last looked; cheap when there are none.
    pub(super) fn inbox(&self, thread: usize) -> Vec<Evicted> {
        let Some(pending) = self.pending.get(thread) else {
            return Vec::new();
        };
        if !pending.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        let mut index = self.lock();
        index
            .inbox
            .get_mut(thread)
            .map(std::mem::take)
            .unwrap_or_default()
    }

    pub(super) fn stats(&self) -> CacheStats {
        let index = self.lock();
        CacheStats {
            runtimes: u64::try_from(index.entries.len()).unwrap_or(u64::MAX),
            bytes: u64::try_from(index.bytes).unwrap_or(u64::MAX),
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
        let Some((owner, id)) = index.entries.get(&**key).map(|e| (e.thread, e.id)) else {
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
            pending.store(true, Ordering::Release);
        }
    }
}

impl Index {
    /// Removes the account `id` of `key`; false when there is none.
    fn remove(&mut self, key: &ModuleKey, id: u64) -> bool {
        if !self.entries.get(key).is_some_and(|e| e.id == id) {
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
