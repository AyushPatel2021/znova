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
//! **Shared, built once** (SV-3). An entry holds the principal and what its source derived from it
//! (the server: the expanded role set, [`crate::PrincipalSource::Grants`]) behind shared pointers
//! ([`Signed`]): a hit clones two reference counts under the shard lock, never the principal.
//!
//! **One refresh per token** (SV-2). A lookup that cannot be served joins the token's flight: the
//! first request runs the refresh (a touch when only that is due, else the joined read; the two
//! kinds fly apart, so a request whose entry expired never takes a touch's answer), every
//! request that joins meanwhile gets its outcome, and whoever lands it drops the flight in the same
//! lock as its put, so a later request finds the entry, or a new flight. A forget drops the flights
//! it covers (the token's, or all of the tenant's) with the entries, so a request that arrives
//! after a forget never takes the answer of a read that began before it. A refresh whose requests
//! all went away leaves its flight to the next request, and the last one out removes it.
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
//! **Unknown tokens** (SEC-2). A token the database did not know (no live session, or its user no
//! longer loads) is kept per tenant by its SHA-256 for `unknown_ttl` (a few seconds) and answered
//! `ZN-A502` from memory meanwhile ([`Look::Unknown`]), so a client repeating a dead cookie costs
//! one read, not one per request. Entries have one fixed size ([`UNKNOWN_ENTRY_BYTES`]), at most
//! `unknown_capacity` in all and `unknown_tenant_capacity` per tenant; a tenant at either evicts
//! its own oldest, never another tenant's, and stores nothing when it has none. A sign-in that
//! issues a token drops that token's entry and stamps the tenant ([`Cache::issued`]), so a refusal
//! read before the session was committed can never be stored after it: a token just issued is never
//! shadowed. A tenant forget (a user reactivated, roles changed) drops them all with the principals.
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
use crate::error::AuthError;
use crate::store::Session;
use crate::time::Micros;

/// Shortest time between two prunes of the whole cache, in microseconds (one second).
pub(crate) const PRUNE_EVERY: Micros = 1_000_000;

/// How long an empty shard is kept after its last forget before a prune may remove it, in
/// microseconds (one minute): far longer than any read of a session can take, since every database
/// wait on that path is bounded well under it.
pub(crate) const RECLAIM_AFTER: Micros = 60_000_000;

/// The bytes an entry costs besides its variable parts: the key's shared allocation header, the
/// entry in the map by token, its key in the order by use, the slots of both, and the shared
/// principal and grants with their reference counts.
const fn overhead<G>() -> usize {
    size_of::<(Arc<str>, Entry<G>)>()
        + size_of::<(u64, Arc<str>)>()
        + 2 * size_of::<usize>()
        + 32
        + size_of::<Principal>()
        + size_of::<G>()
        + 4 * size_of::<usize>()
}

/// A token's SHA-256 as the key of an unknown token.
type Sha = [u8; 32];

/// What an unknown token costs: its key in the map and in the order of insertion, the span it is
/// served in and its place in that order, and the slots of both.
pub(crate) const UNKNOWN_ENTRY_BYTES: usize =
    size_of::<(Sha, Refusal)>() + size_of::<(u64, Sha)>() + 2 * size_of::<usize>() + 16;

/// An unknown token: refused from memory at `since` and after, until `until`; the read that found
/// it says nothing about earlier instants (a session past its expiry was live before it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refusal {
    since: Micros,
    until: Micros,
    /// Its key in `Shard::unknown_order`.
    tick: u64,
}

impl Refusal {
    fn serves(self, now: Micros) -> bool {
        self.since <= now && now < self.until
    }
}

/// The key of the hex digest `token_sha256`; `None` for anything that is not 64 hex digits (never
/// a digest this crate made).
fn sha_key(token_sha256: &str) -> Option<Sha> {
    let digits = token_sha256.as_bytes();
    if digits.len() != 64 {
        return None;
    }
    let nibble = |b: u8| {
        char::from(b)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let (pairs, _) = digits.as_chunks::<2>();
    let mut out = [0; 32];
    for (byte, &[high, low]) in out.iter_mut().zip(pairs) {
        *byte = (nibble(high)? << 4) | nibble(low)?;
    }
    Some(out)
}

/// The bytes an entry for `token_sha256` and `principal` is counted as.
pub(crate) fn entry_bytes<G>(token_sha256: &str, principal: &Principal) -> usize {
    let roles: usize = principal
        .roles
        .iter()
        .map(|r| size_of::<String>().saturating_add(r.len()))
        .sum();
    overhead::<G>()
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
    /// How long an unknown token is answered from memory; zero stores none.
    pub unknown_ttl: Micros,
    /// Most unknown tokens in all.
    pub unknown_capacity: usize,
    /// Most unknown tokens of one tenant.
    pub unknown_tenant_capacity: usize,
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
    /// Requests not answered from memory (absent, expired or due a touch).
    pub misses: u64,
    /// Joined reads of a session and its principal that misses ran.
    pub refreshes: u64,
    /// Touches that misses ran instead, for a cached session due one; the principal is kept.
    pub touches: u64,
    /// Misses answered by another request's refresh or touch of the same token.
    pub shared: u64,
    /// Entries stored.
    pub stored: u64,
    /// Puts discarded because their tenant forgot something after the read began.
    pub discarded: u64,
    /// Puts not stored for want of room, or because the entry is above a budget on its own.
    pub refused: u64,
    /// Entries evicted to make room for another of the same tenant.
    pub evicted: u64,
    /// Unknown tokens held now.
    pub unknown_entries: usize,
    /// Their bytes ([`UNKNOWN_ENTRY_BYTES`] each).
    pub unknown_bytes: usize,
    /// Requests refused from memory because their token was found unknown moments before.
    pub unknown_hits: u64,
    /// Unknown tokens stored.
    pub unknown_stored: u64,
    /// Unknown tokens not stored because their tenant forgot something or issued a token after
    /// the read began.
    pub unknown_discarded: u64,
    /// Unknown tokens not stored for want of room.
    pub unknown_refused: u64,
    /// Unknown tokens evicted to make room for another of the same tenant.
    pub unknown_evicted: u64,
}

/// A session's principal and its source's grants, shared by every request of the session: a clone
/// is two reference counts.
pub struct Signed<G> {
    pub principal: Arc<Principal>,
    pub grants: Arc<G>,
}

impl<G> Signed<G> {
    pub(crate) fn new(principal: Principal, grants: G) -> Self {
        Self {
            principal: Arc::new(principal),
            grants: Arc::new(grants),
        }
    }
}

impl<G> Clone for Signed<G> {
    fn clone(&self) -> Self {
        Self {
            principal: Arc::clone(&self.principal),
            grants: Arc::clone(&self.grants),
        }
    }
}

impl<G> std::fmt::Debug for Signed<G> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signed")
            .field("principal", &self.principal)
            .finish_non_exhaustive()
    }
}

/// The outcome of one refresh, shared by every request that joined it.
pub(crate) type Outcome<G> = Result<Signed<G>, AuthError>;

/// One token's refresh in flight.
pub(crate) type Flight<G> = tokio::sync::OnceCell<Outcome<G>>;

/// What a lookup found.
pub(crate) enum Look<G> {
    /// Served from memory.
    Hit(Signed<G>),
    /// Refused from memory: the token was found unknown less than `unknown_ttl` ago.
    Unknown,
    /// Not served from memory: the request joins the token's refresh. `due` holds the cached
    /// session and principal when only a touch is due.
    Refresh {
        due: Option<(Session, Signed<G>)>,
        flight: Joined<G>,
    },
}

struct Entry<G> {
    signed: Signed<G>,
    session: Session,
    /// Served while `now` is before this.
    until: Micros,
    /// Counted against the budgets.
    bytes: usize,
    /// The shard's tick when last stored or served: the least recently used goes first.
    used: u64,
}

struct Shard<G> {
    /// By token hash.
    entries: HashMap<Arc<str>, Entry<G>>,
    /// The same keys by [`Entry::used`]: the first is the least recently used.
    by_use: BTreeMap<u64, Arc<str>>,
    bytes: usize,
    /// The clock value of the last forget of a live session; puts that began before it are refused.
    forgotten: u64,
    /// When that forget happened.
    forgotten_at: Micros,
    tick: u64,
    /// The joined reads in flight, by token hash.
    flights: HashMap<Arc<str>, Arc<Flight<G>>>,
    /// The touches in flight, by token hash: apart from the reads, so a request that found its
    /// entry expired never takes a touch's answer (the cached principal).
    touches: HashMap<Arc<str>, Arc<Flight<G>>>,
    /// Unknown tokens by their digest.
    unknown: HashMap<Sha, Refusal>,
    /// The same keys by the tick they were stored at: the first is the oldest, which also expires
    /// first (one TTL for all).
    unknown_order: BTreeMap<u64, Sha>,
    /// The clock value of the last token issued in the tenant; unknown tokens read before it are
    /// not stored.
    issued: u64,
}

impl<G> Shard<G> {
    fn new(forgotten: u64) -> Self {
        Self {
            entries: HashMap::new(),
            by_use: BTreeMap::new(),
            bytes: 0,
            forgotten,
            forgotten_at: 0,
            tick: 0,
            flights: HashMap::new(),
            touches: HashMap::new(),
            unknown: HashMap::new(),
            unknown_order: BTreeMap::new(),
            issued: forgotten,
        }
    }

    /// The flights of one kind: touches, or joined reads.
    fn flights(&mut self, touch: bool) -> &mut HashMap<Arc<str>, Arc<Flight<G>>> {
        if touch {
            &mut self.touches
        } else {
            &mut self.flights
        }
    }

    /// Whether no flight of either kind is in the shard.
    fn grounded(&self) -> bool {
        self.flights.is_empty() && self.touches.is_empty()
    }

    fn take(&mut self, key: &str) -> Option<Entry<G>> {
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
    fn insert(&mut self, key: &str, mut entry: Entry<G>) {
        let tick = self.next_tick();
        entry.used = tick;
        let key: Arc<str> = Arc::from(key);
        self.bytes = self.bytes.saturating_add(entry.bytes);
        self.by_use.insert(tick, Arc::clone(&key));
        self.entries.insert(key, entry);
    }

    /// Keeps the entries `keep` accepts; answers how many entries and bytes went.
    fn retain(&mut self, mut keep: impl FnMut(&Entry<G>) -> bool) -> (usize, usize) {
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

    // ── Unknown tokens (SEC-2) ──

    /// Drops the unknown token `key`; answers how many went (0 or 1).
    fn take_unknown(&mut self, key: &Sha) -> usize {
        match self.unknown.remove(key) {
            Some(gone) => {
                self.unknown_order.remove(&gone.tick);
                1
            }
            None => 0,
        }
    }

    /// Drops the oldest unknown token; answers how many went (0 or 1).
    fn evict_unknown(&mut self) -> usize {
        match self.unknown_order.pop_first() {
            Some((_, key)) => usize::from(self.unknown.remove(&key).is_some()),
            None => 0,
        }
    }

    /// Drops the unknown tokens no longer served at `now`, oldest first, stopping at the first
    /// still served; answers how many went.
    fn expire_unknown(&mut self, now: Micros) -> usize {
        let mut gone = 0;
        while let Some((_, key)) = self.unknown_order.first_key_value() {
            let live = self.unknown.get(key).is_some_and(|r| now < r.until);
            if live {
                break;
            }
            gone += self.evict_unknown();
        }
        gone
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
    refreshes: AtomicU64,
    touches: AtomicU64,
    shared: AtomicU64,
    unknown_hits: AtomicU64,
    unknown_stored: AtomicU64,
    unknown_discarded: AtomicU64,
    unknown_refused: AtomicU64,
    unknown_evicted: AtomicU64,
}

fn bump(n: &AtomicU64) {
    n.fetch_add(1, Ordering::Relaxed);
}

type ShardRef<G> = Arc<Mutex<Shard<G>>>;

pub(crate) struct Cache<G> {
    bounds: Bounds,
    shards: RwLock<HashMap<i64, ShardRef<G>>>,
    /// Moves on every forget of a live session, in any tenant.
    clock: AtomicU64,
    /// The highest `forgotten` of a removed shard: a new shard starts there.
    reclaimed: AtomicU64,
    entries: AtomicUsize,
    bytes: AtomicUsize,
    /// Unknown tokens held, in all shards.
    unknown: AtomicUsize,
    /// When the whole cache was last pruned.
    pruned_at: Mutex<Option<Micros>>,
    counters: Counters,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding a lock leaves plain maps and counters, still valid.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<G> Cache<G> {
    pub(crate) fn new(bounds: Bounds) -> Self {
        Self {
            bounds,
            shards: RwLock::new(HashMap::new()),
            clock: AtomicU64::new(0),
            reclaimed: AtomicU64::new(0),
            entries: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
            unknown: AtomicUsize::new(0),
            pruned_at: Mutex::new(None),
            counters: Counters::default(),
        }
    }

    fn shard(&self, tenant: TenantId) -> Option<ShardRef<G>> {
        let shards = self.shards.read().unwrap_or_else(PoisonError::into_inner);
        shards.get(&tenant.0).cloned()
    }

    /// The tenant's shard, made if missing; a new shard refuses the puts a removed one would have.
    fn shard_or_new(&self, tenant: TenantId) -> ShardRef<G> {
        if let Some(s) = self.shard(tenant) {
            return s;
        }
        let mut shards = self.shards.write().unwrap_or_else(PoisonError::into_inner);
        shards
            .entry(tenant.0)
            .or_insert_with(|| {
                Arc::new(Mutex::new(Shard::new(
                    self.reclaimed.load(Ordering::SeqCst),
                )))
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
    fn stamp(&self, shard: &mut Shard<G>, now: Micros) {
        shard.forgotten = self.clock.fetch_add(1, Ordering::SeqCst) + 1;
        shard.forgotten_at = now;
    }

    /// The cached principal of `token_sha256` while still served at `now` and its session was seen
    /// less than `touch_every` ago; else the token's refresh to join, with the cached session and
    /// principal when only a touch is due (an expired entry goes).
    pub(crate) fn look(
        &self,
        tenant: TenantId,
        token_sha256: &str,
        now: Micros,
        touch_every: Micros,
    ) -> Look<G> {
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        let tick = s.next_tick();
        let mut due = None;
        match s.entries.get(token_sha256) {
            Some(e) if now < e.until => {
                if now.saturating_sub(e.session.last_seen) < touch_every {
                    let hit = e.signed.clone();
                    s.used(token_sha256, tick);
                    drop(s);
                    bump(&self.counters.hits);
                    return Look::Hit(hit);
                }
                due = Some((e.session, e.signed.clone()));
            }
            Some(_) => {
                if let Some(e) = s.take(token_sha256) {
                    self.release(1, e.bytes);
                }
            }
            None => {}
        }
        if due.is_none()
            && let Some(key) = sha_key(token_sha256)
            && let Some(&refusal) = s.unknown.get(&key)
        {
            if refusal.serves(now) {
                drop(s);
                bump(&self.counters.unknown_hits);
                return Look::Unknown;
            }
            // Expired goes; one stored for a later instant stays for its own time.
            if now >= refusal.until {
                let gone = s.take_unknown(&key);
                self.unknown.fetch_sub(gone, Ordering::SeqCst);
            }
        }
        let touch = due.is_some();
        let map = s.flights(touch);
        let (key, flight) = if let Some((k, f)) = map.get_key_value(token_sha256) {
            (Arc::clone(k), Arc::clone(f))
        } else {
            let key: Arc<str> = Arc::from(token_sha256);
            let flight = Arc::new(Flight::new());
            map.insert(Arc::clone(&key), Arc::clone(&flight));
            (key, flight)
        };
        drop(s);
        bump(&self.counters.misses);
        Look::Refresh {
            due,
            flight: Joined {
                shard,
                key,
                touch,
                flight: Some(flight),
            },
        }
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
        (session, signed): (Session, Signed<G>),
        generation: u64,
        now: Micros,
    ) {
        if self.bounds.ttl <= 0 {
            return;
        }
        let size = entry_bytes::<G>(token_sha256, &signed.principal);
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
        if let Some(key) = sha_key(token_sha256) {
            let gone = s.take_unknown(&key);
            self.unknown.fetch_sub(gone, Ordering::SeqCst);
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
                signed,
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
        let all: Vec<(i64, ShardRef<G>)> = {
            let shards = self.shards.read().unwrap_or_else(PoisonError::into_inner);
            shards.iter().map(|(t, s)| (*t, s.clone())).collect()
        };
        let mut empty = Vec::new();
        for (tenant, shard) in all {
            let mut s = lock(&shard);
            let (entries, bytes) = s.retain(|e| now < e.until);
            self.release(entries, bytes);
            let expired = s.expire_unknown(now);
            self.unknown.fetch_sub(expired, Ordering::SeqCst);
            if s.entries.is_empty()
                && s.unknown.is_empty()
                && s.grounded()
                && now.saturating_sub(s.forgotten_at) >= RECLAIM_AFTER
            {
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
            if !s.entries.is_empty()
                || !s.unknown.is_empty()
                || !s.grounded()
                || now.saturating_sub(s.forgotten_at) < RECLAIM_AFTER
            {
                continue;
            }
            // A new shard starts at both stamps, so no put begun before either lands in it.
            self.reclaimed
                .fetch_max(s.forgotten.max(s.issued), Ordering::SeqCst);
            drop(s);
            shards.remove(&tenant);
        }
    }

    /// Drops the entry and the flight of one session that ends (logout) and stamps its tenant, so
    /// a read racing the end can neither store the session again nor answer a later request.
    pub(crate) fn forget_token(&self, tenant: TenantId, token_sha256: &str, now: Micros) {
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        if let Some(e) = s.take(token_sha256) {
            self.release(1, e.bytes);
        }
        if let Some(key) = sha_key(token_sha256) {
            let gone = s.take_unknown(&key);
            self.unknown.fetch_sub(gone, Ordering::SeqCst);
        }
        let flight = (
            s.flights.remove(token_sha256),
            s.touches.remove(token_sha256),
        );
        self.stamp(&mut s, now);
        drop(s);
        drop(flight);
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

    /// Drops every entry of `user` in `tenant`, a scan of that tenant's shard only, and every
    /// flight of the tenant (whose users are not known before their reads land).
    pub(crate) fn forget_user(&self, tenant: TenantId, user: i64, now: Micros) {
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        let (entries, bytes) = s.retain(|e| e.session.user != user);
        self.release(entries, bytes);
        let flights = (
            std::mem::take(&mut s.flights),
            std::mem::take(&mut s.touches),
        );
        self.stamp(&mut s, now);
        drop(s);
        drop(flights);
    }

    /// Drops every entry of `tenant`: its shard is emptied under its lock and the entries freed
    /// after it is released.
    pub(crate) fn forget_tenant(&self, tenant: TenantId, now: Micros) {
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        let entries = std::mem::take(&mut s.entries);
        let by_use = std::mem::take(&mut s.by_use);
        let bytes = std::mem::take(&mut s.bytes);
        let flights = (
            std::mem::take(&mut s.flights),
            std::mem::take(&mut s.touches),
        );
        let unknown = (
            std::mem::take(&mut s.unknown),
            std::mem::take(&mut s.unknown_order),
        );
        self.stamp(&mut s, now);
        drop(s);
        self.release(entries.len(), bytes);
        self.unknown.fetch_sub(unknown.0.len(), Ordering::SeqCst);
        drop((entries, by_use, flights, unknown));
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
            refreshes: load(&c.refreshes),
            touches: load(&c.touches),
            shared: load(&c.shared),
            unknown_entries: self.unknown.load(Ordering::SeqCst),
            unknown_bytes: self
                .unknown
                .load(Ordering::SeqCst)
                .saturating_mul(UNKNOWN_ENTRY_BYTES),
            unknown_hits: load(&c.unknown_hits),
            unknown_stored: load(&c.unknown_stored),
            unknown_discarded: load(&c.unknown_discarded),
            unknown_refused: load(&c.unknown_refused),
            unknown_evicted: load(&c.unknown_evicted),
        }
    }

    // ── One refresh per token, and touches that keep the principal (SV-2) ──

    /// Updates the cached session of `token_sha256` after a touch, unless its tenant forgot
    /// something since `generation` was taken; the principal and the time it is served until stay
    /// as they were read (the touch reads no principal).
    pub(crate) fn touched(
        &self,
        tenant: TenantId,
        token_sha256: &str,
        session: Session,
        generation: u64,
    ) {
        let Some(shard) = self.shard(tenant) else {
            return;
        };
        let mut s = lock(&shard);
        if s.forgotten > generation {
            bump(&self.counters.discarded);
            return;
        }
        if let Some(e) = s.entries.get_mut(token_sha256)
            && e.session.id == session.id
        {
            e.session = session;
            e.until = e.until.min(session.expires_at);
        }
    }

    /// Ends `flight` for later requests: it leaves the map if it is still the token's.
    pub(crate) fn land(&self, tenant: TenantId, token_sha256: &str, flight: &Arc<Flight<G>>) {
        let Some(shard) = self.shard(tenant) else {
            return;
        };
        let mut s = lock(&shard);
        let mut gone = None;
        for touch in [false, true] {
            let map = s.flights(touch);
            if map
                .get(token_sha256)
                .is_some_and(|f| Arc::ptr_eq(f, flight))
            {
                gone = map.remove(token_sha256);
            }
        }
        drop(s);
        drop(gone);
    }

    /// Counts a joined read, a touch, or a miss another request answered.
    pub(crate) fn count(&self, ran: Ran) {
        bump(match ran {
            Ran::Refresh => &self.counters.refreshes,
            Ran::Touch => &self.counters.touches,
            Ran::Shared => &self.counters.shared,
        });
    }

    // ── Unknown tokens (SEC-2) ──

    /// Whether `token_sha256` was found unknown in `tenant` and is still answered from memory at
    /// `now`, without counting a hit or making a shard (logout asks this).
    pub(crate) fn is_unknown(&self, tenant: TenantId, token_sha256: &str, now: Micros) -> bool {
        let Some(key) = sha_key(token_sha256) else {
            return false;
        };
        let Some(shard) = self.shard(tenant) else {
            return false;
        };
        let s = lock(&shard);
        s.unknown.get(&key).is_some_and(|r| r.serves(now))
    }

    /// Stores that the database did not know `token_sha256` at `now`, unless the tenant forgot
    /// something or issued a token since `generation` was taken; makes room by evicting the
    /// tenant's own oldest unknown tokens, else stores nothing. Drops the token's principal too.
    pub(crate) fn put_unknown(
        &self,
        tenant: TenantId,
        token_sha256: &str,
        generation: u64,
        now: Micros,
    ) {
        if self.bounds.unknown_ttl <= 0 || self.bounds.unknown_tenant_capacity == 0 {
            return;
        }
        let Some(key) = sha_key(token_sha256) else {
            return;
        };
        if self.unknown.load(Ordering::SeqCst) >= self.bounds.unknown_capacity {
            self.prune(now);
        }
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        if s.forgotten.max(s.issued) > generation {
            bump(&self.counters.unknown_discarded);
            return;
        }
        if let Some(e) = s.take(token_sha256) {
            self.release(1, e.bytes);
        }
        let mut gone = s.take_unknown(&key) + s.expire_unknown(now);
        self.unknown.fetch_sub(gone, Ordering::SeqCst);
        // The tenant's own bound, then the global one: room is only ever made in this tenant.
        loop {
            let own = s.unknown.len() < self.bounds.unknown_tenant_capacity;
            if own && self.reserve_unknown() {
                break;
            }
            gone = s.evict_unknown();
            if gone == 0 {
                bump(&self.counters.unknown_refused);
                return;
            }
            self.unknown.fetch_sub(gone, Ordering::SeqCst);
            bump(&self.counters.unknown_evicted);
        }
        let tick = s.next_tick();
        let until = now.saturating_add(self.bounds.unknown_ttl);
        s.unknown.insert(
            key,
            Refusal {
                since: now,
                until,
                tick,
            },
        );
        s.unknown_order.insert(tick, key);
        drop(s);
        bump(&self.counters.unknown_stored);
    }

    /// Counts one more unknown token, or `false` when the global bound would pass.
    fn reserve_unknown(&self) -> bool {
        let capacity = self.bounds.unknown_capacity;
        self.unknown
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < capacity).then_some(n + 1)
            })
            .is_ok()
    }

    /// A sign-in issued `token_sha256` in `tenant` (its session committed): drops any unknown
    /// entry of it and stamps the tenant, so a refusal read before the commit is never stored.
    pub(crate) fn issued(&self, tenant: TenantId, token_sha256: &str) {
        let shard = self.shard_or_new(tenant);
        let mut s = lock(&shard);
        s.issued = self.clock.fetch_add(1, Ordering::SeqCst) + 1;
        let gone = sha_key(token_sha256).map_or(0, |key| s.take_unknown(&key));
        drop(s);
        self.unknown.fetch_sub(gone, Ordering::SeqCst);
    }
}

/// What a miss did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ran {
    Refresh,
    Touch,
    Shared,
}

/// One request's share of a token's flight. Dropping it (also when the request is cancelled
/// mid-refresh) releases the share, and the last one out removes a flight still in the map, so a
/// refresh nobody waits for any more never stays behind.
pub(crate) struct Joined<G> {
    shard: ShardRef<G>,
    key: Arc<str>,
    /// A touch's flight, not a joined read's.
    touch: bool,
    /// `None` only while dropping.
    flight: Option<Arc<Flight<G>>>,
}

impl<G> Joined<G> {
    /// The flight; set from [`Cache::look`] until drop.
    pub(crate) fn flight(&self) -> Option<&Arc<Flight<G>>> {
        self.flight.as_ref()
    }
}

impl<G> Drop for Joined<G> {
    fn drop(&mut self) {
        // Handles are cloned only under the shard's lock (in `look`), so with the lock held the
        // last one out sees the map's handle and its own alone.
        let mut s = lock(&self.shard);
        let Some(mine) = self.flight.take() else {
            return;
        };
        let map = s.flights(self.touch);
        let last = map
            .get(&*self.key)
            .is_some_and(|f| Arc::ptr_eq(f, &mine) && Arc::strong_count(f) == 2);
        // Released under the lock, so a share dropping at the same time counts it gone.
        drop(mine);
        let gone = if last { map.remove(&*self.key) } else { None };
        drop(s);
        drop(gone);
    }
}

#[cfg(test)]
mod tests;
