//! The host cache: resolved hosts in [`SHARDS`] shards, each behind its own lock, so a hit takes one
//! uncontended lock and allocates nothing (docs/decisions.md 7.1 "Host lookups").
//!
//! Known hosts (hits) and unknown ones (misses) are kept apart, each with its own bound, so a flood
//! of unknown hosts can only ever evict other misses, never a known host. A full kind evicts one
//! entry by the CLOCK rule: the first the hand finds expired or unused since it last passed (not
//! strictly an expired one first, which would scan the whole map), never the whole map. Misses live
//! a short time ([`MISS_TTL`]): a repeat of an unknown host costs nothing. A known host past the TTL
//! stays as a stale entry until it is refreshed or evicted. A host is looked up once for all
//! concurrent requests that ask for it: the requests queued behind a lookup, and only those, take
//! its answer, success or failure, and send nothing. One never known (or evicted since) is looked
//! up only after the client's network got a token for it ([`super::lookups`]), while the refresh of
//! a stale known host takes none, so a client draining its network's allowance never stops the
//! tenants already served.

use std::any::Any;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;

use super::changes::Watch;
use super::clock::{Clock, Put};
use super::lookups::{DEFAULT_NETWORKS, HostRate, Lookups};

/// `ZN_TENANT_CACHE_KNOWN`: most known hosts kept, by default and its bounds.
pub const DEFAULT_KNOWN: usize = 100_000;
pub const MIN_KNOWN: usize = 1_000;
pub const MAX_KNOWN: usize = 10_000_000;
/// `ZN_TENANT_CACHE_UNKNOWN`: most unknown hosts kept, by default and its bounds.
pub const DEFAULT_UNKNOWN: usize = 10_000;
pub const MIN_UNKNOWN: usize = 1_000;
pub const MAX_UNKNOWN: usize = 1_000_000;
/// How long an unknown host is remembered, at most.
pub const MISS_TTL: Duration = Duration::from_secs(5);
/// Shards of the cache: enough that request threads rarely meet on one lock.
pub const SHARDS: usize = 64;
/// Hosts read per statement when the cache is warmed at start.
pub const WARM_PAGE: u32 = 1_000;

/// The operator's bounds of the host cache (docs/decisions.md 7.1 "Host lookups"); each map holds
/// its share per shard, rounded up, so a bound is reached to within one entry per shard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostBounds {
    /// `ZN_TENANT_CACHE_KNOWN` (100,000, 1,000 to 10,000,000): known hosts kept.
    pub known: usize,
    /// `ZN_TENANT_CACHE_UNKNOWN` (10,000, 1,000 to 1,000,000): unknown hosts kept.
    pub unknown: usize,
    /// `ZN_UNKNOWN_HOSTS_NETWORKS` (65,536, 1,024 to 4,194,304): client networks with a bucket.
    pub networks: usize,
}

impl HostBounds {
    pub const DEFAULT: Self = Self {
        known: DEFAULT_KNOWN,
        unknown: DEFAULT_UNKNOWN,
        networks: DEFAULT_NETWORKS,
    };
}

/// What the cache holds for a host at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Peek {
    /// A fresh answer: the tenant, or `None` for an unknown host.
    Fresh(Option<TenantId>),
    /// A known host past the TTL: refreshed without a token.
    Stale,
    /// Nothing, or an expired unknown host.
    Absent,
}

/// Why [`TenantCache::resolve`] gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused<E> {
    /// The client's network has no lookup of an unknown host left; retry after this long.
    Limited(Duration),
    /// The lookup failed (not cached).
    Lookup(E),
}

/// What the host cache holds and did since start (rule 20; `crate::metrics` reads it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostStats {
    /// Known hosts cached now.
    pub known: u64,
    /// Unknown hosts cached now.
    pub unknown: u64,
    /// Lookups that found a tenant.
    pub found: u64,
    /// Lookups that found none.
    pub missing: u64,
    /// Lookups that failed.
    pub failed: u64,
    /// Lookups that refreshed a known host past the TTL, taking no token (also counted by result).
    pub refreshed: u64,
    /// Lookups refused before they were sent (`ZN-H428`).
    pub limited: u64,
    /// Known hosts evicted to make room for others.
    pub evicted_known: u64,
    /// Unknown hosts evicted to make room for others.
    pub evicted_unknown: u64,
    /// Client networks with a lookup bucket now.
    pub networks: u64,
    /// Lookup buckets evicted to make room for other networks.
    pub evicted_networks: u64,
    /// Reads of the host change log that succeeded ([`super::changes`]).
    pub change_reads: u64,
    /// Reads of the host change log that failed (`ZN-H507`; the cache kept, the TTL the bound).
    pub change_failures: u64,
    /// Failed reads of the host change log since the last success.
    pub change_failing: u64,
    /// Cached hosts expired because the change log named them (or all, after a read with no mark).
    pub changed: u64,
    /// Rows of the change log past their retention that the reads deleted.
    pub change_pruned: u64,
}

/// A known host's entry.
#[derive(Debug, Clone, Copy)]
struct Hit {
    tenant: TenantId,
    /// When it was looked up.
    at: Instant,
    /// Marked stale before its TTL ([`TenantCache::expire_hosts`]).
    expired: bool,
}

impl Hit {
    fn fresh(&self, now: Instant, ttl: Duration) -> bool {
        !self.expired && fresh(self.at, now, ttl)
    }
}

/// How warming the cache ended ([`TenantCache::warm`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarmEnd<E> {
    /// Every served host was read, or the room for known hosts filled.
    Done,
    /// `ZN_TENANT_CACHE_WARM_MS` ran out first; the other hosts resolve on first use.
    Deadline,
    /// A page failed; the other hosts resolve on first use.
    Failed(E),
    /// Nothing was read: a zero TTL or a zero warm-up time.
    Off,
}

/// What warming the cache did: the hosts it added and the pages it read, and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warmed<E> {
    pub hosts: usize,
    pub pages: usize,
    pub end: WarmEnd<E>,
    /// Hosts left out because their shard was full (each shard holds its share of the room).
    pub skipped: usize,
}

/// What warming did with one host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WarmOne {
    Added,
    /// Already cached: refreshed in place.
    Kept,
    /// Its shard was full: left out, evicting nothing.
    Skipped,
}

struct Shard {
    /// Each known host with its tenant and when it was looked up.
    hits: Clock<Arc<str>, Hit>,
    /// Each unknown host with when it was looked up.
    misses: Clock<Arc<str>, Instant>,
}

#[derive(Default)]
struct Counters {
    found: AtomicU64,
    missing: AtomicU64,
    failed: AtomicU64,
    refreshed: AtomicU64,
    evicted_known: AtomicU64,
    evicted_unknown: AtomicU64,
}

fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

fn fresh(at: Instant, now: Instant, ttl: Duration) -> bool {
    now.saturating_duration_since(at) < ttl
}

fn arc(host: &str) -> Arc<str> {
    Arc::from(host)
}

/// A lookup's answer, kept in the host's slot for the requests queued behind it; the error is the
/// lookup's own type, cloned, behind `Any` because the cache is not generic over it.
type Answer = Result<Option<TenantId>, Box<dyn Any + Send + Sync>>;

/// A host's lookup lock and the answer of the last lookup made under it, numbered: an answer goes
/// only to the requests that queued before it was published, never to one that came later.
#[derive(Default)]
struct Turn {
    /// Answers published under this lock; read and raised only under `pending`, so a request's
    /// [`Slot::take`] falls wholly before or after each publication.
    done: AtomicU64,
    /// The last answer with its number (`done` when it was published).
    answer: tokio::sync::Mutex<Option<(u64, Answer)>>,
}

type Pending = Mutex<HashMap<String, Arc<Turn>>>;

/// Resolved hosts: known ones for the configured TTL, unknown ones for at most [`MISS_TTL`].
pub struct TenantCache {
    ttl: Duration,
    /// Picks a host's shard; keyed per process, so nobody can aim hosts at one shard.
    hasher: RandomState,
    shards: Box<[Mutex<Shard>]>,
    /// `shards.len()`, at least 1.
    shard_count: u64,
    /// One lock per host being looked up right now, so concurrent requests share the lookup.
    pending: Pending,
    lookups: Lookups,
    counters: Counters,
    /// The operator's bounds, once set ([`TenantCache::set_bounds`]).
    bounds: std::sync::OnceLock<HostBounds>,
    /// Raised before every batch of expirations ([`TenantCache::expire_hosts`]): a lookup sent
    /// before it and stored after cannot be trusted past it ([`TenantCache::resolve`]).
    epoch: AtomicU64,
    /// Where the change log was read up to, and the reads' counts ([`super::changes`]).
    changes: Watch,
}

impl TenantCache {
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        let b = HostBounds::DEFAULT;
        Self::bounded(ttl, b.known, b.unknown, SHARDS, b.networks)
    }

    /// At most `hits` known and `misses` unknown hosts over `shards` shards (each holds its share,
    /// rounded up) and `networks` lookup buckets.
    pub(crate) fn bounded(
        ttl: Duration,
        hits: usize,
        misses: usize,
        shards: usize,
        networks: usize,
    ) -> Self {
        let shards = shards.max(1);
        Self {
            shard_count: u64::try_from(shards).unwrap_or(1),
            ttl,
            hasher: RandomState::new(),
            shards: (0..shards)
                .map(|_| {
                    Mutex::new(Shard {
                        hits: Clock::new(hits.div_ceil(shards)),
                        misses: Clock::new(misses.div_ceil(shards)),
                    })
                })
                .collect(),
            pending: Mutex::new(HashMap::new()),
            lookups: Lookups::new(networks),
            counters: Counters::default(),
            bounds: std::sync::OnceLock::new(),
            epoch: AtomicU64::new(0),
            changes: Watch::default(),
        }
    }

    /// Sets the allowance of lookups of unknown hosts per client network
    /// (`ZN_UNKNOWN_HOSTS_PER_MINUTE`); as `AppState::set_reads`, only the first call counts and
    /// it must come before the first request (a later call is logged and ignored).
    pub fn set_unknown_hosts(&self, rate: HostRate) {
        if !self.lookups.set_rate(rate) {
            tracing::warn!(
                "the unknown host allowance was already fixed; the later one is ignored"
            );
        }
    }

    fn miss_ttl(&self) -> Duration {
        self.ttl.min(MISS_TTL)
    }

    fn shard(&self, host: &str) -> std::sync::MutexGuard<'_, Shard> {
        // Below `shards.len()`, which is at least 1 (`bounded`), so the index is in range.
        let at = usize::try_from(self.hasher.hash_one(host) % self.shard_count).unwrap_or(0);
        self.shards[at]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The cached answer for `host` at `now`: `Some(answer)` while fresh. A known host past the TTL
    /// stays (stale, refreshed without a token); an expired unknown host is dropped on the way.
    pub fn get(&self, host: &str, now: Instant) -> Option<Option<TenantId>> {
        match self.peek(host, now) {
            Peek::Fresh(found) => Some(found),
            Peek::Stale | Peek::Absent => None,
        }
    }

    fn peek(&self, host: &str, now: Instant) -> Peek {
        let mut shard = self.shard(host);
        if let Some(&mut hit) = shard.hits.get_mut(host) {
            return if hit.fresh(now, self.ttl) {
                Peek::Fresh(Some(hit.tenant))
            } else {
                Peek::Stale
            };
        }
        let Some(&mut at) = shard.misses.get_mut(host) else {
            return Peek::Absent;
        };
        if fresh(at, now, self.miss_ttl()) {
            return Peek::Fresh(None);
        }
        shard.misses.remove(host);
        Peek::Absent
    }

    /// Caches the answer for `host` looked up at `now`; a zero TTL keeps nothing.
    pub fn put(&self, host: &str, found: Option<TenantId>, now: Instant) {
        self.store(host, found, now, None);
    }

    /// [`TenantCache::put`], answering what the map did (`None`: nothing kept). With `seen`, the
    /// epoch read before the lookup was sent: when expirations came since, the answer may predate
    /// a change the log named, so a tenant is kept stale (its next request refreshes it, taking no
    /// token) and an unknown host is not kept at all. Read under the shard's lock, so an expiry
    /// either sees the stored entry or the store sees its epoch.
    fn store(
        &self,
        host: &str,
        found: Option<TenantId>,
        now: Instant,
        seen: Option<u64>,
    ) -> Option<Put> {
        if self.ttl.is_zero() {
            return None;
        }
        let (ttl, miss_ttl) = (self.ttl, self.miss_ttl());
        let mut shard = self.shard(host);
        let moved = seen.is_some_and(|e| e != self.epoch.load(Ordering::SeqCst));
        if moved && found.is_none() {
            return None;
        }
        let (put, evicted) = if let Some(tenant) = found {
            shard.misses.remove(host);
            let stale = |hit: &Hit| !hit.fresh(now, ttl);
            let hit = Hit {
                tenant,
                at: now,
                expired: moved,
            };
            let put = shard.hits.put(host, hit, arc, stale);
            (put, &self.counters.evicted_known)
        } else {
            shard.hits.remove(host);
            let stale = |&at: &Instant| !fresh(at, now, miss_ttl);
            let put = shard.misses.put(host, now, arc, stale);
            (put, &self.counters.evicted_unknown)
        };
        drop(shard);
        if put == Put::Evicted {
            bump(evicted);
        }
        Some(put)
    }

    /// Hosts cached, known and unknown.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|s| {
                let s = s.lock().unwrap_or_else(PoisonError::into_inner);
                s.hits.len() + s.misses.len()
            })
            .sum()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What the cache holds and did since start.
    #[must_use]
    pub fn stats(&self) -> HostStats {
        let (mut known, mut unknown) = (0, 0);
        for s in &self.shards {
            let s = s.lock().unwrap_or_else(PoisonError::into_inner);
            known += s.hits.len();
            unknown += s.misses.len();
        }
        let (limited, evicted_networks, networks) = self.lookups.counts();
        let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let load = |c: &AtomicU64| c.load(Ordering::Relaxed);
        HostStats {
            known: wide(known),
            unknown: wide(unknown),
            found: load(&self.counters.found),
            missing: load(&self.counters.missing),
            failed: load(&self.counters.failed),
            refreshed: load(&self.counters.refreshed),
            limited,
            evicted_known: load(&self.counters.evicted_known),
            evicted_unknown: load(&self.counters.evicted_unknown),
            networks: wide(networks),
            evicted_networks,
            change_reads: self.changes.reads(),
            change_failures: self.changes.failures(),
            change_failing: self.changes.failing(),
            changed: self.changes.changed(),
            change_pruned: self.changes.pruned(),
        }
    }

    /// The tenant of `host` asked for by `client`: from the cache, else from `lookup`, run once for
    /// all requests that ask for the same host at the same time. A host never known (or evicted)
    /// is looked up only when `client`'s network has a lookup of an unknown host left (given back
    /// when the host is known); a known host past the TTL is refreshed without one.
    ///
    /// # Errors
    /// [`Refused::Limited`] when the network has none left (nothing is sent);
    /// [`Refused::Lookup`] with whatever `lookup` fails with, for every request queued behind it
    /// too (failures are never cached: a request that comes after the answer looks up again, and a
    /// stale known host stays stale: it is not served past its TTL, and its next refresh takes no
    /// token either).
    pub async fn resolve<E, F>(
        &self,
        host: &str,
        client: Option<IpAddr>,
        lookup: F,
    ) -> Result<Option<TenantId>, Refused<E>>
    where
        E: Clone + Send + Sync + 'static,
        F: AsyncFnOnce() -> Result<Option<TenantId>, E>,
    {
        if let Peek::Fresh(found) = self.peek(host, Instant::now()) {
            return Ok(found);
        }
        let slot = Slot::take(&self.pending, host);
        let mut turn = slot.lock().answer.lock().await;
        // The lookup of a request ahead in the queue answers this one too, success or failure, so
        // N requests for one host send one statement even while the lookups fail (a cancelled or
        // refused one left no answer). Only an answer published after this request queued counts:
        // one from before is not cached, so serving it to a later request would be a failure (or a
        // zero TTL answer) kept past its lookup. An error of another type cannot happen (one lookup
        // per host and process); it would only mean a lookup of its own.
        match turn.as_ref() {
            Some((at, Ok(found))) if *at > slot.seen => return Ok(*found),
            Some((at, Err(e))) if *at > slot.seen => {
                if let Some(e) = e.downcast_ref::<E>() {
                    return Err(Refused::Lookup(e.clone()));
                }
            }
            _ => {}
        }
        // Or the entry was evicted, or answered from outside the queue.
        let taken = match self.peek(host, Instant::now()) {
            Peek::Fresh(found) => return Ok(found),
            // Bounded without a token: one lookup per host at a time (the lock), one per TTL when it
            // succeeds, and at most the known hosts kept.
            Peek::Stale => {
                bump(&self.counters.refreshed);
                None
            }
            Peek::Absent => Some(
                self.lookups
                    .take(client, Instant::now())
                    .map_err(Refused::Limited)?,
            ),
        };
        let seen = self.epoch.load(Ordering::SeqCst);
        let found = lookup().await;
        let now = Instant::now();
        match found {
            Ok(Some(_)) => {
                if let Some(taken) = taken {
                    self.lookups.give_back(taken, now);
                }
                bump(&self.counters.found);
            }
            // The token stays spent: an unknown host, or a lookup that cost a statement anyway.
            Ok(None) => bump(&self.counters.missing),
            Err(_) => bump(&self.counters.failed),
        }
        let answer: Answer = match &found {
            Ok(found) => Ok(*found),
            Err(e) => Err(Box::new(e.clone())),
        };
        // Cached before the turn is released, so a request that takes the turn next finds the
        // host instead of looking it up again.
        if let Ok(found) = found {
            self.store(host, found, now, Some(seen));
        }
        *turn = Some((slot.publish(), answer));
        drop(turn);
        found.map_err(Refused::Lookup)
    }

    /// Sets the operator's bounds (`ZN_TENANT_CACHE_KNOWN`, `ZN_TENANT_CACHE_UNKNOWN`,
    /// `ZN_UNKNOWN_HOSTS_NETWORKS`); as [`TenantCache::set_unknown_hosts`], only the first call
    /// counts (a later one is logged and ignored). Meant for the start, before the first request;
    /// a smaller bound than what is held evicts the excess at once.
    pub fn set_bounds(&self, bounds: HostBounds) {
        if self.bounds.set(bounds).is_err() {
            tracing::warn!("the host cache bounds were already fixed; the later ones are ignored");
            return;
        }
        let shards = self.shards.len().max(1);
        for shard in &self.shards {
            let mut shard = shard.lock().unwrap_or_else(PoisonError::into_inner);
            shard.hits.set_max(bounds.known.div_ceil(shards));
            shard.misses.set_max(bounds.unknown.div_ceil(shards));
        }
        self.lookups.set_max(bounds.networks);
    }

    /// Fills the known hosts at start from `page` (the hosts of active tenants after a host, at most
    /// so many, by host), page after page until the hosts or the room for known hosts
    /// (`ZN_TENANT_CACHE_KNOWN`, counting the hosts added) run out, or `deadline`
    /// (`ZN_TENANT_CACHE_WARM_MS`) passes, so a restart does not make every tenant spend its
    /// network's allowance again. A host whose shard is full is skipped, never evicting another, so
    /// the hosts counted are exactly those added. Each page is fresh from just before its read; the
    /// pages read stay whatever the end. A zero TTL or a zero `deadline` reads nothing.
    pub async fn warm<E, F>(&self, deadline: Duration, mut page: F) -> Warmed<E>
    where
        F: AsyncFnMut(&str, u32) -> Result<Vec<(String, TenantId)>, E>,
    {
        let mut warmed = Warmed {
            hosts: 0,
            pages: 0,
            end: WarmEnd::Done,
            skipped: 0,
        };
        if self.ttl.is_zero() || deadline.is_zero() {
            warmed.end = WarmEnd::Off;
            return warmed;
        }
        let until = tokio::time::Instant::now() + deadline;
        let room = self
            .bounds
            .get()
            .copied()
            .unwrap_or(HostBounds::DEFAULT)
            .known;
        let mut after = String::new();
        while warmed.hosts < room {
            let at = Instant::now();
            let hosts = match tokio::time::timeout_at(until, page(&after, WARM_PAGE)).await {
                Ok(Ok(hosts)) => hosts,
                Ok(Err(e)) => {
                    warmed.end = WarmEnd::Failed(e);
                    return warmed;
                }
                Err(_) => {
                    warmed.end = WarmEnd::Deadline;
                    return warmed;
                }
            };
            warmed.pages += 1;
            let last = hosts.len() < usize::try_from(WARM_PAGE).unwrap_or(usize::MAX);
            for (host, tenant) in hosts {
                if warmed.hosts >= room {
                    break;
                }
                match self.warm_one(&host, tenant, at) {
                    WarmOne::Added => warmed.hosts += 1,
                    WarmOne::Skipped => warmed.skipped += 1,
                    WarmOne::Kept => {}
                }
                after = host;
            }
            if last {
                break;
            }
        }
        warmed
    }

    /// Adds `host` as known when its shard has room or holds it already (refreshed in place).
    fn warm_one(&self, host: &str, tenant: TenantId, at: Instant) -> WarmOne {
        let mut shard = self.shard(host);
        if !shard.hits.has_room() && shard.hits.get_mut(host).is_none() {
            return WarmOne::Skipped;
        }
        drop(shard);
        if self.store(host, Some(tenant), at, None) == Some(Put::Added) {
            WarmOne::Added
        } else {
            WarmOne::Kept
        }
    }

    /// Marks the cached known `host` stale, as if past the TTL (the epoch raised first, as
    /// [`TenantCache::expire_hosts`] does): its next request refreshes it without spending the
    /// network's allowance. An unknown host is left alone. Answers whether `host` was a cached
    /// known host.
    pub fn expire(&self, host: &str) -> bool {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let mut shard = self.shard(host);
        shard
            .hits
            .get_mut(host)
            .map(|hit| hit.expired = true)
            .is_some()
    }

    // ── Host changes (decisions 7.1 "Host changes") ──

    /// Marks each cached known host of `hosts` stale, as if past the TTL, and forgets each cached
    /// unknown one, after raising the epoch once: the next request for a known host refreshes it
    /// without spending the network's allowance, one for an unknown host looks it up (a tenant
    /// made active again, a host just added). A lookup sent before and stored after keeps no fresh
    /// answer ([`TenantCache::resolve`]). Answers how many were cached.
    pub fn expire_hosts<'a>(&self, hosts: impl IntoIterator<Item = &'a str>) -> usize {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let mut cached = 0;
        for host in hosts {
            let mut shard = self.shard(host);
            let hit = shard.hits.get_mut(host).map(|hit| hit.expired = true);
            let miss = hit.is_none() && shard.misses.remove(host).is_some();
            if hit.is_some() || miss {
                cached += 1;
            }
        }
        cached
    }

    /// Marks every cached known host stale and forgets every unknown one (the epoch raised first),
    /// for a change log read with no mark yet: what was cached before cannot be checked against it.
    /// Answers how many hosts were cached. O(hosts cached), once.
    pub fn expire_all(&self) -> usize {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let mut cached = 0;
        for shard in &self.shards {
            let mut shard = shard.lock().unwrap_or_else(PoisonError::into_inner);
            cached += shard.hits.len() + shard.misses.len();
            shard.hits.for_each_mut(|hit| hit.expired = true);
            shard.misses.clear();
        }
        cached
    }

    /// How long a resolved host is trusted; zero: nothing is cached.
    #[must_use]
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Where the change log was read up to, and the reads' counts.
    #[must_use]
    pub fn changes(&self) -> &Watch {
        &self.changes
    }
}

/// One request's share of a host's lookup lock. Dropping it (also when the request is cancelled
/// mid-lookup) releases the share, and the last one out removes the host from the map.
struct Slot<'a> {
    pending: &'a Pending,
    host: &'a str,
    /// `None` only while dropping.
    lock: Option<Arc<Turn>>,
    /// The answers published under the lock when this share was taken: only a later one is this
    /// request's.
    seen: u64,
}

impl<'a> Slot<'a> {
    fn take(pending: &'a Pending, host: &'a str) -> Self {
        let mut map = pending.lock().unwrap_or_else(PoisonError::into_inner);
        let lock = Arc::clone(map.entry(host.to_owned()).or_default());
        let seen = lock.done.load(Ordering::Relaxed);
        drop(map);
        Self {
            pending,
            host,
            lock: Some(lock),
            seen,
        }
    }

    /// Numbers the answer about to be stored under the held lock: one past the last, raised under
    /// `pending`, so every share taken before this call accepts it and every share taken after
    /// does not.
    fn publish(&self) -> u64 {
        let _map = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        self.lock().done.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn lock(&self) -> &Turn {
        // Set from `take` until `drop`.
        self.lock.as_deref().unwrap_or(&NEVER_HELD)
    }
}

/// Stands in for a slot's lock after it was released; never reached.
static NEVER_HELD: Turn = Turn {
    done: AtomicU64::new(0),
    answer: tokio::sync::Mutex::const_new(None),
};

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        // Clones and drops of the per-host locks happen only under `pending`, so the last one out
        // sees the map's reference alone and removes the host.
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        drop(self.lock.take());
        if pending
            .get(self.host)
            .is_some_and(|l| Arc::strong_count(l) == 1)
        {
            pending.remove(self.host);
        }
    }
}

#[cfg(test)]
mod tests;
