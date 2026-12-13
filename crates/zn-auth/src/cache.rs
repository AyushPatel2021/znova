//! Principals cached per session (docs/decisions.md 7.1 "Principal cache", CLAUDE.md rules 17 and
//! 18), so a signed-in request that hits the cache sends nothing to the database before its handler
//! runs.
//!
//! An entry is the session row and the principal read together for one token; it is served until the
//! earlier of `ttl` after that read and the session's own expiry, never longer. In this process the
//! entries go at once when the session ends (logout), its user's credential changes (password set,
//! sessions revoked) or the record API writes the principal or role model ([`Cache::forget_tenant`]).
//! Another process changing the same rows is bounded by `ttl`.
//!
//! **Shards.** Entries live in one shard per tenant, each behind its own lock: a forget, a prune or
//! an eviction of one tenant never holds up another tenant's reads (audit2 C1). `forget_tenant`
//! empties one shard (the entries are freed after its lock is released), `forget_user` scans one.
//!
//! **Generations.** A read racing a forget cannot store what it read: [`Cache::generation`] reads a
//! global clock before the database read, every forget of a live session stamps its shard with a new
//! clock value, and [`Cache::put`] stores only when the shard was not stamped after the read began. A
//! forget in one tenant therefore never discards another tenant's put. A token the database does not
//! know, or whose principal is inactive, only drops its own key ([`Cache::drop_token`]): one map
//! removal, no stamp, so a flood of unknown tokens can neither hold a lock for long nor stop the
//! cache storing.
//!
//! **Bounds.** At most `capacity` entries and `bytes` bytes in all, and `tenant_capacity` entries
//! and `tenant_bytes` bytes per tenant, counted from each entry's token, roles, companies and zone
//! ([`entry_bytes`]), so one tenant can take neither every entry slot nor every byte. A tenant at
//! either of its own budgets, or a full cache, first drops expired entries (the whole cache at most once per
//! [`PRUNE_EVERY`]) and then evicts that tenant's least recently used entries, never another
//! tenant's; if that cannot make room (the cache is full of other tenants' live entries, or one
//! entry is above a budget on its own) the entry is not stored and the request is answered from the
//! database as usual. Nobody is refused for holding many companies: an entry too large is only not
//! cached.
//!
//! **Eviction order.** Each shard keeps its keys ordered by last use (a tick per shard), so the
//! least recently used entry is found in logarithmic time under the tenant's lock, never by a scan.
//!
//! An empty shard is removed by a prune once its last forget is [`RECLAIM_AFTER`] old and nobody
//! holds it (a put or forget that found the shard before the prune keeps it, so its stamp and its
//! counted entry never land on a shard the map no longer reaches); puts that began before that
//! forget are still refused through a watermark.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use zn_sql::query::TenantId;

use crate::Principal;
use crate::store::Session;
use crate::time::Micros;

/// Shortest time between two prunes of the whole cache, in microseconds (one second).
pub(crate) const PRUNE_EVERY: Micros = 1_000_000;

/// How long an empty shard is kept after its last forget before a prune may remove it, in
/// microseconds (one minute): far longer than any read of a session can take, since every database
/// wait on that path is bounded well under it.
pub(crate) const RECLAIM_AFTER: Micros = 60_000_000;

/// The bytes an entry costs besides its variable parts: the key's shared allocation header, the
/// entry in the map by token, its key in the order by use, and the slots of both.
const ENTRY_OVERHEAD: usize =
    size_of::<(Arc<str>, Entry)>() + size_of::<(u64, Arc<str>)>() + 2 * size_of::<usize>() + 32;

/// The bytes an entry for `token_sha256` and `principal` is counted as.
pub(crate) fn entry_bytes(token_sha256: &str, principal: &Principal) -> usize {
    let roles: usize = principal
        .roles
        .iter()
        .map(|r| size_of::<String>().saturating_add(r.len()))
        .sum();
    ENTRY_OVERHEAD
        .saturating_add(token_sha256.len())
        .saturating_add(principal.companies.len().saturating_mul(size_of::<i64>()))
        .saturating_add(roles)
        .saturating_add(principal.tz.len())
}

/// The cache's bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bounds {
    /// How long an entry is served after its read; zero stores nothing.
    pub ttl: Micros,
    /// Most entries in all.
    pub capacity: usize,
    /// Most bytes in all.
    pub bytes: usize,
    /// Most bytes of one tenant.
    pub tenant_bytes: usize,
    /// Most entries of one tenant.
    pub tenant_capacity: usize,
}

/// What the cache holds and did (rule 20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Entries held now.
    pub entries: usize,
    /// Bytes held now ([`Cache`] counts them per entry).
    pub bytes: usize,
    /// Tenants with a shard now.
    pub shards: usize,
    /// Requests answered from memory.
    pub hits: u64,
    /// Requests that read the database (absent, expired or due a touch).
    pub misses: u64,
    /// Entries stored.
    pub stored: u64,
    /// Puts discarded because their tenant forgot something after the read began.
    pub discarded: u64,
    /// Puts not stored for want of room, or because the entry is above a budget on its own.
    pub refused: u64,
    /// Entries evicted to make room for another of the same tenant.
    pub evicted: u64,
}

struct Entry {
    principal: Principal,
    session: Session,
    /// Served while `now` is before this.
    until: Micros,
    /// Counted against the budgets.
    bytes: usize,
    /// The shard's tick when last stored or served: the least recently used goes first.
    used: u64,
}

#[derive(Default)]
struct Shard {
    /// By token hash.
    entries: HashMap<Arc<str>, Entry>,
    /// The same keys by [`Entry::used`]: the first is the least recently used.
    by_use: BTreeMap<u64, Arc<str>>,
    bytes: usize,
    /// The clock value of the last forget of a live session; puts that began before it are refused.
    forgotten: u64,
    /// When that forget happened.
    forgotten_at: Micros,
    tick: u64,
}

impl Shard {
    fn take(&mut self, key: &str) -> Option<Entry> {
        let e = self.entries.remove(key)?;
        self.by_use.remove(&e.used);
        self.bytes = self.bytes.saturating_sub(e.bytes);
        Some(e)
    }

    /// The key of the least recently used entry.
    fn oldest(&self) -> Option<Arc<str>> {
        self.by_use.first_key_value().map(|(_, k)| Arc::clone(k))
    }

    /// The next tick: every store and every lookup takes one, so ticks never repeat in a shard.
    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    /// Marks the entry under `key` used at `tick`.
    fn used(&mut self, key: &str, tick: u64) {
        let Some(e) = self.entries.get_mut(key) else {
            return;
        };
        if let Some(k) = self.by_use.remove(&e.used) {
            self.by_use.insert(tick, k);
        }
        e.used = tick;
    }

    /// Stores `entry` under `key`, which must not be held, as used now.
    fn insert(&mut self, key: &str, mut entry: Entry) {
        let tick = self.next_tick();
        entry.used = tick;
        let key: Arc<str> = Arc::from(key);
        self.bytes = self.bytes.saturating_add(entry.bytes);
        self.by_use.insert(tick, Arc::clone(&key));
        self.entries.insert(key, entry);
    }

    /// Keeps the entries `keep` accepts; answers how many entries and bytes went.
    fn retain(&mut self, mut keep: impl FnMut(&Entry) -> bool) -> (usize, usize) {
        let before = (self.entries.len(), self.bytes);
        let by_use = &mut self.by_use;
        self.entries.retain(|_, e| {
            let kept = keep(e);
            if !kept {
                by_use.remove(&e.used);
            }
            kept
        });
        self.bytes = self.entries.values().map(|e| e.bytes).sum();
        (
            before.0.saturating_sub(self.entries.len()),
            before.1.saturating_sub(self.bytes),
        )
    }
}

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    stored: AtomicU64,
    discarded: AtomicU64,
    refused: AtomicU64,
    evicted: AtomicU64,
}

fn bump(n: &AtomicU64) {
    n.fetch_add(1, Ordering::Relaxed);
}

type ShardRef = Arc<Mutex<Shard>>;

pub(crate) struct Cache {
    bounds: Bounds,
    shards: RwLock<HashMap<i64, ShardRef>>,
    /// Moves on every forget of a live session, in any tenant.
    clock: AtomicU64,
    /// The highest `forgotten` of a removed shard: a new shard starts there.
    reclaimed: AtomicU64,
    entries: AtomicUsize,
    bytes: AtomicUsize,
    /// When the whole cache was last pruned.
    pruned_at: Mutex<Option<Micros>>,
    counters: Counters,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding a lock leaves plain maps and counters, still valid.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Cache {
    pub(crate) fn new(bounds: Bounds) -> Self {
        Self {
            bounds,
            shards: RwLock::new(HashMap::new()),
            clock: AtomicU64::new(0),
            reclaimed: AtomicU64::new(0),
            entries: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
            pruned_at: Mutex::new(None),
            counters: Counters::default(),
        }
    }

    fn shard(&self, tenant: TenantId) -> Option<ShardRef> {
        let shards = self.shards.read().unwrap_or_else(PoisonError::into_inner);
        shards.get(&tenant.0).cloned()
    }

    /// The tenant's shard, made if missing; a new shard refuses the puts a removed one would have.
    fn shard_or_new(&self, tenant: TenantId) -> ShardRef {
        if let Some(s) = self.shard(tenant) {
            return s;
        }
        let mut shards = self.shards.write().unwrap_or_else(PoisonError::into_inner);
        shards
            .entry(tenant.0)
            .or_insert_with(|| {
                Arc::new(Mutex::new(Shard {
                    forgotten: self.reclaimed.load(Ordering::SeqCst),
                    ..Shard::default()
                }))
            })
            .clone()
    }

    /// Gives back what dropped entries counted.
    fn release(&self, entries: usize, bytes: usize) {
        self.entries.fetch_sub(entries, Ordering::SeqCst);
        self.bytes.fetch_sub(bytes, Ordering::SeqCst);
    }

    /// Counts one more entry of `bytes`, or `false` when either global bound would pass.
    fn reserve(&self, bytes: usize) -> bool {
        let capacity = self.bounds.capacity;
        if self
            .entries
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < capacity).then_some(n + 1)
            })
            .is_err()
        {
            return false;
        }
        let budget = self.bounds.bytes;
        let fits = self
            .bytes
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                n.checked_add(bytes).filter(|t| *t <= budget)
            })
            .is_ok();
        if !fits {
            self.entries.fetch_sub(1, Ordering::SeqCst);
        }
        fits
    }

    /// Stamps a shard with a new clock value: puts that began before now are refused.
    fn stamp(&self, shard: &mut Shard, now: Micros) {
        shard.forgotten = self.clock.fetch_add(1, Ordering::SeqCst) + 1;
        shard.forgotten_at = now;
    }

    /// The cached session and principal of `token_sha256`, while still served at `now` and its
    /// session was seen less than `touch_every` ago (a session due a touch is read again, its entry
    /// left for the put that follows).
    pub(crate) fn get(
        &self,
        tenant: TenantId,
        token_sha256: &str,
        now: Micros,
        touch_every: Micros,
    ) -> Option<(Session, Principal)> {
        let found = self.shard(tenant).and_then(|shard| {
            let mut s = lock(&shard);
            let tick = s.next_tick();
            match s.entries.get(token_sha256) {
                Some(e) if now < e.until => {
                    if now.saturating_sub(e.session.last_seen) >= touch_every {
                        return None;
                    }
                    let found = (e.session, e.principal.clone());
                    s.used(token_sha256, tick);
                    Some(found)
                }
                Some(_) => {
                    if let Some(e) = s.take(token_sha256) {
                        self.release(1, e.bytes);
                    }
                    None
                }
                None => None,
            }
        });
        bump(if found.is_some() {
            &self.counters.hits
        } else {
            &self.counters.misses
        });
        found
    }

    /// The generation to hand to [`Cache::put`]; take it before reading the database.
    pub(crate) fn generation(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    /// Stores what was read from the database at `now`, unless the tenant forgot something since
    /// `generation` was taken, evicting the tenant's own least recently used entries for room.
    pub(crate) fn put(
        &self,
        tenant: TenantId,
        token_sha256: &str,
        (session, principal): (Session, Principal),
        generation: u64,
        now: Micros,
    ) {
        if self.bounds.ttl <= 0 {
            return;
        }
        let size = entry_bytes(token_sha256, &principal);
        if size > self.bounds.tenant_bytes || size > self.bounds.bytes {
            bump(&self.counters.refused);
            return;
        }
        let full = self.entries.load(Ordering::SeqCst) >= self.bounds.capacity
            || self.bytes.load(Ordering::SeqCst).saturating_add(size) > self.bounds.bytes;
        if full {
            self.prune(now);
        }
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        if s.forgotten > generation {
            bump(&self.counters.discarded);
            return;
        }
        if let Some(old) = s.take(token_sha256) {
            self.release(1, old.bytes);
        }
        let mut evicted = Vec::new();
        // The tenant's own budgets, then the global bounds: room is only ever made in this tenant.
        loop {
            let own = s.bytes.saturating_add(size) <= self.bounds.tenant_bytes
                && s.entries.len() < self.bounds.tenant_capacity;
            if own && self.reserve(size) {
                break;
            }
            let Some(oldest) = s.oldest() else {
                bump(&self.counters.refused);
                return;
            };
            if let Some(e) = s.take(&oldest) {
                self.release(1, e.bytes);
                bump(&self.counters.evicted);
                evicted.push(e);
            }
        }
        s.insert(
            token_sha256,
            Entry {
                principal,
                session,
                until: now.saturating_add(self.bounds.ttl).min(session.expires_at),
                bytes: size,
                used: 0,
            },
        );
        drop(s);
        drop(evicted);
        bump(&self.counters.stored);
    }

    /// Drops expired entries of every shard, one shard lock at a time, and removes empty shards
    /// whose last forget is [`RECLAIM_AFTER`] old; at most once per [`PRUNE_EVERY`].
    fn prune(&self, now: Micros) {
        {
            let mut at = lock(&self.pruned_at);
            if at.is_some_and(|t| now.saturating_sub(t) < PRUNE_EVERY) {
                return;
            }
            *at = Some(now);
        }
        let all: Vec<(i64, ShardRef)> = {
            let shards = self.shards.read().unwrap_or_else(PoisonError::into_inner);
            shards.iter().map(|(t, s)| (*t, s.clone())).collect()
        };
        let mut empty = Vec::new();
        for (tenant, shard) in all {
            let mut s = lock(&shard);
            let (entries, bytes) = s.retain(|e| now < e.until);
            self.release(entries, bytes);
            if s.entries.is_empty() && now.saturating_sub(s.forgotten_at) >= RECLAIM_AFTER {
                empty.push(tenant);
            }
        }
        if empty.is_empty() {
            return;
        }
        let mut shards = self.shards.write().unwrap_or_else(PoisonError::into_inner);
        for tenant in empty {
            let Some(shard) = shards.get(&tenant) else {
                continue;
            };
            // Held by a put or forget that found it before this pass (the map's own reference is
            // the only other): kept, so what that caller counts or stamps stays reachable. Nobody
            // can take a new reference while the map is locked for writing.
            if Arc::strong_count(shard) > 1 {
                continue;
            }
            let s = lock(shard);
            if !s.entries.is_empty() || now.saturating_sub(s.forgotten_at) < RECLAIM_AFTER {
                continue;
            }
            self.reclaimed.fetch_max(s.forgotten, Ordering::SeqCst);
            drop(s);
            shards.remove(&tenant);
        }
    }

    /// Drops the entry of one session that ends (logout) and stamps its tenant, so a read racing
    /// the end cannot store the session again.
    pub(crate) fn forget_token(&self, tenant: TenantId, token_sha256: &str, now: Micros) {
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        if let Some(e) = s.take(token_sha256) {
            self.release(1, e.bytes);
        }
        self.stamp(&mut s, now);
    }

    /// Drops the entry of a token the database refused (unknown, expired, an inactive principal),
    /// leaving every other entry and the stamps alone.
    pub(crate) fn drop_token(&self, tenant: TenantId, token_sha256: &str) {
        let Some(shard) = self.shard(tenant) else {
            return;
        };
        let mut s = lock(&shard);
        if let Some(e) = s.take(token_sha256) {
            self.release(1, e.bytes);
        }
    }

    /// Drops every entry of `user` in `tenant`: a scan of that tenant's shard only.
    pub(crate) fn forget_user(&self, tenant: TenantId, user: i64, now: Micros) {
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        let (entries, bytes) = s.retain(|e| e.session.user != user);
        self.release(entries, bytes);
        self.stamp(&mut s, now);
    }

    /// Drops every entry of `tenant`: its shard is emptied under its lock and the entries freed
    /// after it is released.
    pub(crate) fn forget_tenant(&self, tenant: TenantId, now: Micros) {
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        let entries = std::mem::take(&mut s.entries);
        let by_use = std::mem::take(&mut s.by_use);
        let bytes = std::mem::take(&mut s.bytes);
        self.stamp(&mut s, now);
        drop(s);
        self.release(entries.len(), bytes);
        drop((entries, by_use));
    }

    /// What the cache holds and did.
    pub(crate) fn stats(&self) -> CacheStats {
        let c = &self.counters;
        let load = |n: &AtomicU64| n.load(Ordering::Relaxed);
        CacheStats {
            entries: self.entries.load(Ordering::SeqCst),
            bytes: self.bytes.load(Ordering::SeqCst),
            shards: self
                .shards
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
            hits: load(&c.hits),
            misses: load(&c.misses),
            stored: load(&c.stored),
            discarded: load(&c.discarded),
            refused: load(&c.refused),
            evicted: load(&c.evicted),
        }
    }
}

#[cfg(test)]
mod tests;
