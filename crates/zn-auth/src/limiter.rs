//! Sign-in rate limits per `(tenant, login, client network)` and per client network (the /32 of IPv4,
//! the /64 of IPv6; see [`crate::prefix`]).
//!
//! Each key has a token bucket: `burst` attempts at once, refilled evenly over `per`. Keying the login
//! bucket on the network too means an attacker exhausting it does not lock the user out from home.
//! The maps are bounded: when one is full, buckets that have refilled completely (equal to an absent
//! key) are dropped, at most once a second so a flood never makes every request scan the map under
//! the lock; if it is still full, new keys are refused, so flooding the map with fresh keys fails
//! closed instead of evicting the buckets of an attack in progress.
//!
//! ponytail: per process only; several server instances each allow the full rate. Move the buckets to
//! Valkey when the server scales out. The failure locks in the database are already shared.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;

use crate::prefix::Prefix;

/// Shortest time between two prunes of a full map.
const PRUNE_EVERY: Duration = Duration::from_secs(1);

/// `burst` attempts, refilled evenly over `per`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    pub burst: u32,
    pub per: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

struct Buckets<K> {
    rate: Rate,
    capacity: usize,
    map: HashMap<K, Bucket>,
    last_prune: Option<Instant>,
}

impl<K: Hash + Eq + Clone> Buckets<K> {
    fn new(rate: Rate, capacity: usize) -> Self {
        Self {
            rate,
            capacity,
            map: HashMap::new(),
            last_prune: None,
        }
    }

    fn burst(&self) -> f64 {
        f64::from(self.rate.burst)
    }

    /// Tokens refilled per second.
    fn refill(&self) -> f64 {
        let per = self.rate.per.as_secs_f64();
        if per > 0.0 {
            self.burst() / per
        } else {
            f64::INFINITY
        }
    }

    fn level(&self, b: Bucket, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(b.at).as_secs_f64();
        (b.tokens + elapsed * self.refill()).min(self.burst())
    }

    fn refused(&self) -> Duration {
        self.rate.per.max(Duration::from_secs(1))
    }

    /// Takes one token for `key`, or returns how long until one is available.
    fn take(&mut self, key: &K, now: Instant) -> Result<(), Duration> {
        if self.rate.burst == 0 {
            return Err(self.refused());
        }
        let current = if let Some(b) = self.map.get(key) {
            self.level(*b, now)
        } else {
            if self.map.len() >= self.capacity {
                self.prune(now);
            }
            if self.map.len() >= self.capacity {
                return Err(self.refused());
            }
            self.burst()
        };
        if current >= 1.0 {
            self.map.insert(
                key.clone(),
                Bucket {
                    tokens: current - 1.0,
                    at: now,
                },
            );
            Ok(())
        } else {
            let wait = (1.0 - current) / self.refill();
            Err(Duration::try_from_secs_f64(wait).unwrap_or(self.rate.per))
        }
    }

    /// Drops the buckets that are full again, unless the last prune was under a second ago.
    fn prune(&mut self, now: Instant) {
        if self
            .last_prune
            .is_some_and(|at| now.saturating_duration_since(at) < PRUNE_EVERY)
        {
            return;
        }
        self.last_prune = Some(now);
        let burst = self.burst();
        let refill = self.refill();
        self.map.retain(|_, b| {
            let elapsed = now.saturating_duration_since(b.at).as_secs_f64();
            b.tokens + elapsed * refill < burst
        });
    }
}

/// Both limits, shared by every request of the process.
pub struct Limiter {
    logins: Mutex<Buckets<(TenantId, String, Prefix)>>,
    networks: Mutex<Buckets<Prefix>>,
}

impl std::fmt::Debug for Limiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Limiter").finish_non_exhaustive()
    }
}

impl Limiter {
    /// `per_login` applies per `(tenant, login, client network)`, `per_network` per client network;
    /// `capacity` bounds each map.
    #[must_use]
    pub fn new(per_login: Rate, per_network: Rate, capacity: usize) -> Self {
        Self {
            logins: Mutex::new(Buckets::new(per_login, capacity)),
            networks: Mutex::new(Buckets::new(per_network, capacity)),
        }
    }

    /// Takes one attempt from the network bucket, then from the login bucket.
    ///
    /// # Errors
    /// The `Retry-After` delay when either bucket is empty.
    pub fn check(
        &self,
        tenant: TenantId,
        login: &str,
        address: IpAddr,
        now: Instant,
    ) -> Result<(), Duration> {
        let network = Prefix::of(address);
        self.networks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(&network, now)?;
        self.logins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(&(tenant, login.to_owned(), network), now)
    }
}

#[cfg(test)]
mod tests;
