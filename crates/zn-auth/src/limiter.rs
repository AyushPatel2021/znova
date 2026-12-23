//! Sign-in rate limits per `(tenant, login, client network)` and per client network at every level
//! of its hierarchy (see [`crate::prefix::Net::levels`]): an IPv4 address and its /24, an IPv6 /64,
//! its /56 and its /48. A coarser level allows a multiple of the per-network rate, so one party's
//! allocation (a /48 holds 65 536 /64s) gets a bounded share however many addresses it rotates
//! through, and an attempt the coarse level refuses never creates a bucket for the finer one.
//!
//! Each key has a token bucket: `burst` attempts at once, refilled evenly over `per`. Keying the login
//! bucket on the network too means an attacker exhausting it does not lock the user out from home.
//! An attempt is admitted only when every bucket it is counted in has a token, and only an admitted
//! attempt takes them: a network hammering while refused does not drain the share of its neighbours.
//!
//! The maps are bounded: each holds at most `capacity` buckets (`limiter_capacity`, at least
//! [`MIN_CAPACITY`]) of a fixed size, the login kept only as a keyed digest. A new key in a full map
//! evicts the least recently used bucket, so a full map never refuses an unrelated network: failing
//! is per network, never global. A refused attempt refreshes its buckets, so the buckets of an attack
//! in progress stay; only buckets nobody used for the longest are lost, and the database lockout per
//! login stays the hard limit. A bucket nobody took from for a whole period is full again, the same
//! as none: each attempt drops a few of those, oldest first, so a map empties once the traffic ends.
//!
//! ponytail: per process only; several server instances each allow the full rate. Tenant-affine
//! routing keeps the buckets keyed by tenant (the login buckets) nearly global per tenant when the
//! server scales out (docs/decisions.md section 12 "Load balancer"); the buckets per client network
//! stay per instance. The failure locks in the database are already shared.

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use zn_sql::query::TenantId;

use crate::error::AuthError;
use crate::prefix::{Net, Prefix};

/// The fewest buckets a map holds: one attempt puts up to three network levels and a login, and a
/// smaller map would evict an attempt's own buckets while counting it.
pub const MIN_CAPACITY: usize = 4;

/// The most refilled buckets each map drops per attempt (more than an attempt adds, so it keeps up).
pub(crate) const EXPIRE_PER_CHECK: usize = 4;

/// A login as its bucket key: the first 16 bytes of SHA-256 over the limiter's random key and the
/// login, so every bucket has the same size and nobody can choose logins that collide.
type LoginDigest = [u8; 16];

/// `burst` attempts, refilled evenly over `per`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    pub burst: u32,
    pub per: Duration,
}

impl Rate {
    /// `factor` times this rate: `factor` times the burst over the same period.
    pub(crate) fn times(self, factor: u32) -> Self {
        Self {
            burst: self.burst.saturating_mul(factor),
            per: self.per,
        }
    }

    pub(crate) fn burst(self) -> f64 {
        f64::from(self.burst)
    }

    /// Tokens refilled per second.
    fn refill(self) -> f64 {
        let per = self.per.as_secs_f64();
        if per > 0.0 {
            self.burst() / per
        } else {
            f64::INFINITY
        }
    }

    /// The tokens of `bucket` at `now`; a key with no bucket is full.
    pub(crate) fn level(self, bucket: Option<Bucket>, now: Instant) -> f64 {
        match bucket {
            None => self.burst(),
            Some(b) => {
                let elapsed = now.saturating_duration_since(b.at).as_secs_f64();
                (b.tokens + elapsed * self.refill()).min(self.burst())
            }
        }
    }

    /// How long until a bucket at `level` (below one token) has one.
    pub(crate) fn wait(self, level: f64) -> Duration {
        if self.burst == 0 {
            return self.per.max(Duration::from_secs(1));
        }
        Duration::try_from_secs_f64((1.0 - level) / self.refill()).unwrap_or(self.per)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Bucket {
    pub(crate) tokens: f64,
    pub(crate) at: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    bucket: Bucket,
    /// When the key was last used, on the map's own clock.
    used: u64,
}

/// Token buckets by key, at most `capacity` of them, the least recently used evicted first.
pub(crate) struct Buckets<K> {
    capacity: usize,
    map: HashMap<K, Slot>,
    /// Every key by its `used` tick, oldest first.
    order: BTreeMap<u64, K>,
    clock: u64,
}

impl<K: Hash + Eq + Clone> Buckets<K> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            // A map that holds nothing would limit nothing.
            capacity: capacity.max(1),
            map: HashMap::new(),
            order: BTreeMap::new(),
            clock: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn get(&self, key: &K) -> Option<Bucket> {
        self.map.get(key).map(|s| s.bucket)
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Marks `key` used now, if it has a bucket.
    pub(crate) fn touch(&mut self, key: &K) {
        let now = self.tick();
        if let Some(slot) = self.map.get_mut(key) {
            self.order.remove(&slot.used);
            slot.used = now;
            self.order.insert(now, key.clone());
        }
    }

    /// Stores `bucket` for `key`, used now; a new key in a full map evicts the least recently used.
    /// Answers how many buckets that evicted.
    pub(crate) fn put(&mut self, key: &K, bucket: Bucket) -> usize {
        let now = self.tick();
        let mut evicted = 0;
        if let Some(slot) = self.map.get_mut(key) {
            self.order.remove(&slot.used);
            *slot = Slot { bucket, used: now };
        } else {
            while self.map.len() >= self.capacity {
                let Some((_, oldest)) = self.order.pop_first() else {
                    break;
                };
                self.map.remove(&oldest);
                evicted += 1;
            }
            self.map.insert(key.clone(), Slot { bucket, used: now });
        }
        self.order.insert(now, key.clone());
        evicted
    }

    /// Drops up to `max` of the least recently used buckets that are full again at `now` (nothing
    /// taken from them for `per`, which refills any bucket), stopping at the first that is not.
    pub(crate) fn expire(&mut self, now: Instant, per: Duration, max: usize) {
        for _ in 0..max {
            let Some(oldest) = self.order.first_entry() else {
                return;
            };
            let full = self
                .map
                .get(oldest.get())
                .is_none_or(|s| now.saturating_duration_since(s.bucket.at) >= per);
            if !full {
                return;
            }
            let key = oldest.remove();
            self.map.remove(&key);
        }
    }
}

/// One attempt's buckets in one map: each key, its rate and its level now.
struct Counted<K> {
    key: K,
    rate: Rate,
    level: f64,
}

impl<K> Counted<K> {
    /// The bucket after this attempt took its token.
    fn taken(&self, now: Instant) -> Bucket {
        Bucket {
            tokens: self.level - 1.0,
            at: now,
        }
    }
}

/// Both maps, behind one lock so an attempt is counted in all of them or in none.
struct State {
    per_login: Rate,
    per_network: Rate,
    logins: Buckets<(TenantId, LoginDigest, Prefix)>,
    networks: Buckets<Net>,
    /// The secret the login digests are keyed with, drawn once per limiter.
    key: [u8; 32],
}

impl State {
    fn digest(&self, login: &str) -> LoginDigest {
        let full = Sha256::new()
            .chain_update(self.key)
            .chain_update(login.as_bytes())
            .finalize();
        let mut out = [0; 16];
        out.copy_from_slice(&full[..16]);
        out
    }
}

/// The sign-in limits, shared by every request of the process.
pub struct Limiter {
    state: Mutex<State>,
}

impl std::fmt::Debug for Limiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Limiter").finish_non_exhaustive()
    }
}

/// The longest wait of the buckets in `counted` with less than one token; `None` when all have one.
fn refused<K>(counted: &[Counted<K>]) -> Option<Duration> {
    counted
        .iter()
        .filter(|c| c.level < 1.0)
        .map(|c| c.rate.wait(c.level))
        .max()
}

impl Limiter {
    /// `per_login` applies per `(tenant, login, client network)`, `per_network` per client network
    /// (a multiple of it per coarser level); `capacity` bounds each map (at least [`MIN_CAPACITY`]).
    ///
    /// # Errors
    /// `ZN-A516` when the operating system cannot give the digest key.
    pub fn new(per_login: Rate, per_network: Rate, capacity: usize) -> Result<Self, AuthError> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|_| AuthError::Random)?;
        let capacity = capacity.max(MIN_CAPACITY);
        Ok(Self {
            state: Mutex::new(State {
                per_login,
                per_network,
                logins: Buckets::new(capacity),
                networks: Buckets::new(capacity),
                key,
            }),
        })
    }

    /// Takes one attempt from every network level of `address` and from the login's bucket, or
    /// from none of them.
    ///
    /// # Errors
    /// The `Retry-After` delay (the longest of the empty buckets) when any bucket is empty.
    pub fn check(
        &self,
        tenant: TenantId,
        login: &str,
        address: IpAddr,
        now: Instant,
    ) -> Result<(), Duration> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let s = &mut *state;
        s.networks.expire(now, s.per_network.per, EXPIRE_PER_CHECK);
        s.logins.expire(now, s.per_login.per, EXPIRE_PER_CHECK);
        let networks: Vec<Counted<Net>> = Net::levels(address)
            .into_iter()
            .flatten()
            .map(|(net, factor)| {
                let rate = s.per_network.times(factor);
                Counted {
                    key: net,
                    rate,
                    level: rate.level(s.networks.get(&net), now),
                }
            })
            .collect();
        let key = (tenant, s.digest(login), Prefix::of(address));
        let rate = s.per_login;
        let level = rate.level(s.logins.get(&key), now);
        let login = [Counted { key, rate, level }];
        let wait = [refused(&networks), refused(&login)]
            .into_iter()
            .flatten()
            .max();
        if let Some(wait) = wait {
            // Kept fresh, so a full map evicts the buckets nobody uses before these.
            for c in &networks {
                s.networks.touch(&c.key);
            }
            for c in &login {
                s.logins.touch(&c.key);
            }
            return Err(wait);
        }
        for c in &networks {
            s.networks.put(&c.key, c.taken(now));
        }
        for c in &login {
            s.logins.put(&c.key, c.taken(now));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
