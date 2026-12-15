//! The host cache: resolved hosts in [`SHARDS`] shards, each behind its own lock, so a hit takes one
//! uncontended lock and allocates nothing (docs/decisions.md 7.1 "Host lookups").
//!
//! Known hosts (hits) and unknown ones (misses) are kept apart, each with its own bound, so a flood
//! of unknown hosts can only ever evict other misses, never a known host. A full kind evicts one
//! entry by the CLOCK rule (an expired one first), never the whole map. Misses live a short time
//! ([`MISS_TTL`]): a repeat of an unknown host costs nothing. A known host past the TTL stays as a
//! stale entry until it is refreshed or evicted. A host is looked up once for all concurrent
//! requests that ask for it; one never known (or evicted since) only after the client's network got
//! a token for it ([`super::lookups`]), while the refresh of a stale known host takes none, so a
//! client draining its network's allowance never stops the tenants already served.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;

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
}

struct Shard {
    /// Each known host with its tenant and when it was looked up.
    hits: Clock<Arc<str>, (TenantId, Instant)>,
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

type Pending = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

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
        if let Some(&mut (tenant, at)) = shard.hits.get_mut(host) {
            return if fresh(at, now, self.ttl) {
                Peek::Fresh(Some(tenant))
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
        if self.ttl.is_zero() {
            return;
        }
        let (ttl, miss_ttl) = (self.ttl, self.miss_ttl());
        let mut shard = self.shard(host);
        let (put, evicted) = if let Some(tenant) = found {
            shard.misses.remove(host);
            let stale = |&(_, at): &(TenantId, Instant)| !fresh(at, now, ttl);
            let put = shard.hits.put(host, (tenant, now), arc, stale);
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
        }
    }

    /// The tenant of `host` asked for by `client`: from the cache, else from `lookup`, run once for
    /// all requests that ask for the same host at the same time. A host never known (or evicted)
    /// is looked up only when `client`'s network has a lookup of an unknown host left (given back
    /// when the host is known); a known host past the TTL is refreshed without one.
    ///
    /// # Errors
    /// [`Refused::Limited`] when the network has none left (nothing is sent);
    /// [`Refused::Lookup`] with whatever `lookup` fails with (failures are not cached, and a stale
    /// known host stays stale: it is not served past its TTL, and its next refresh takes no token
    /// either).
    pub async fn resolve<E, F>(
        &self,
        host: &str,
        client: Option<IpAddr>,
        lookup: F,
    ) -> Result<Option<TenantId>, Refused<E>>
    where
        F: AsyncFnOnce() -> Result<Option<TenantId>, E>,
    {
        if let Peek::Fresh(found) = self.peek(host, Instant::now()) {
            return Ok(found);
        }
        let slot = Slot::take(&self.pending, host);
        let _turn = slot.lock().lock().await;
        // Whoever held the lock before may have answered already, or the entry was evicted.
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
        let found = found.map_err(Refused::Lookup)?;
        self.put(host, found, now);
        Ok(found)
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
    /// (`ZN_TENANT_CACHE_KNOWN`) run out, so a restart does not make every tenant spend its
    /// network's allowance again. Each page is fresh from just before its read. A zero TTL reads
    /// nothing. Answers the hosts put.
    ///
    /// # Errors
    /// Whatever `page` fails with; the hosts of the pages before stay.
    pub async fn warm<E, F>(&self, mut page: F) -> Result<usize, E>
    where
        F: AsyncFnMut(&str, u32) -> Result<Vec<(String, TenantId)>, E>,
    {
        if self.ttl.is_zero() {
            return Ok(0);
        }
        let room = self
            .bounds
            .get()
            .copied()
            .unwrap_or(HostBounds::DEFAULT)
            .known;
        let mut after = String::new();
        let mut put = 0;
        while put < room {
            let want = u32::try_from(room - put).map_or(WARM_PAGE, |left| left.min(WARM_PAGE));
            let at = Instant::now();
            let hosts = page(&after, want).await?;
            let last = hosts.len() < usize::try_from(want).unwrap_or(usize::MAX);
            for (host, tenant) in hosts {
                self.put(&host, Some(tenant), at);
                after = host;
                put += 1;
            }
            if last {
                break;
            }
        }
        Ok(put)
    }
}

/// One request's share of a host's lookup lock. Dropping it (also when the request is cancelled
/// mid-lookup) releases the share, and the last one out removes the host from the map.
struct Slot<'a> {
    pending: &'a Pending,
    host: &'a str,
    /// `None` only while dropping.
    lock: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl<'a> Slot<'a> {
    fn take(pending: &'a Pending, host: &'a str) -> Self {
        let lock = Arc::clone(
            pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(host.to_owned())
                .or_default(),
        );
        Self {
            pending,
            host,
            lock: Some(lock),
        }
    }

    fn lock(&self) -> &tokio::sync::Mutex<()> {
        // Set from `take` until `drop`.
        self.lock.as_deref().unwrap_or(&NEVER_HELD)
    }
}

/// Stands in for a slot's lock after it was released; never reached.
static NEVER_HELD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
