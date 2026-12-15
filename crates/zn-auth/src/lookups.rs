//! The allowance of session lookups that find no session, per client network (CLAUDE.md rules 18
//! and 19: an expensive operation is rate limited; docs/decisions.md 7.1 "Unknown tokens").
//!
//! A session token the principal cache does not answer costs one statement. Each client network
//! has a token bucket of `burst` lookups refilled evenly over `per` (`unknown_per_network`,
//! `ZN_AUTH_UNKNOWN_PER_MINUTE`): a lookup takes a token first and gives it back when it finds a
//! live session (or fails in the database, or another request's lookup of the same token answered
//! it), so only lookups that end in a refusal spend the allowance, and a client with a live session
//! is never limited by its own requests. A network with no token left is refused before the lookup
//! (`429 ZN-A533`), so N random tokens send at most the allowance of statements, however fast they
//! come, and N lookups in flight at once hold at most the allowance.
//!
//! The networks are the sign-in limiter's ([`crate::prefix::Net`], and the unknown-host allowance
//! of the server's tenant layer): an IPv4 address and its /24 (16 times the rate), an IPv6 /64, its
//! /56 (4 times) and its /48 (16 times), so rotating addresses inside one allocation does not
//! multiply the allowance. A request without a client address (in-process callers) counts against
//! one network of its own. A refusal takes no token, so a network hammering while refused does not
//! drain the coarser levels it shares with its neighbours.
//!
//! The map is bounded (`limiter_capacity` buckets, at least [`crate::limiter::MIN_CAPACITY`]); a new
//! network in a full map evicts the least recently used bucket, and refused networks keep theirs
//! fresh, so a flood of addresses never clears the buckets of an attack in progress.
//!
//! ponytail: per process only, like the sign-in limiter; moves to Valkey when the server scales out.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::limiter::{Bucket, Buckets, EXPIRE_PER_CHECK, MIN_CAPACITY, Rate};
use crate::prefix::Net;

/// A client network, or the one network of requests without an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Net(Net),
    Local,
}

/// The networks `client` is counted in, finest first, with their share factor; at most three.
fn levels(client: Option<IpAddr>) -> Vec<(Key, u32)> {
    match client {
        None => vec![(Key::Local, 1)],
        Some(ip) => Net::levels(ip)
            .into_iter()
            .map(|(net, factor)| (Key::Net(net), factor))
            .collect(),
    }
}

/// What the allowance did (rule 20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LookupStats {
    /// Lookups refused since start (`ZN-A533`).
    pub refused: u64,
    /// Lookups that found no session and kept their token.
    pub spent: u64,
    /// Buckets evicted from the full map since start.
    pub evicted: u64,
    /// Networks with a bucket now.
    pub networks: usize,
}

/// A token taken from every level of one client's networks, for one lookup: given back when the
/// lookup finds a session ([`Lookups::give_back`]), kept otherwise ([`Lookups::spend`]).
#[derive(Debug)]
#[must_use]
pub(crate) struct Taken {
    keys: Vec<(Key, u32)>,
}

/// The buckets, shared by every request of the process.
pub(crate) struct Lookups {
    rate: Rate,
    buckets: Mutex<Buckets<Key>>,
    refused: AtomicU64,
    spent: AtomicU64,
    evicted: AtomicU64,
}

impl std::fmt::Debug for Lookups {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lookups")
            .field("rate", &self.rate)
            .finish_non_exhaustive()
    }
}

impl Lookups {
    /// `rate` per client network (a multiple of it per coarser level), at most `capacity` buckets
    /// (at least [`MIN_CAPACITY`]).
    pub(crate) fn new(rate: Rate, capacity: usize) -> Self {
        Self {
            rate,
            buckets: Mutex::new(Buckets::new(capacity.max(MIN_CAPACITY))),
            refused: AtomicU64::new(0),
            spent: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
        }
    }

    /// Takes a token from every network of `client` at `now`, or from none of them.
    ///
    /// # Errors
    /// The `Retry-After` delay (the longest of the empty levels) when any level has no token.
    pub(crate) fn take(&self, client: Option<IpAddr>, now: Instant) -> Result<Taken, Duration> {
        let keys = levels(client);
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        buckets.expire(now, self.rate.per, EXPIRE_PER_CHECK);
        let levels: Vec<(Rate, f64)> = keys
            .iter()
            .map(|&(key, factor)| {
                let rate = self.rate.times(factor);
                (rate, rate.level(buckets.get(&key), now))
            })
            .collect();
        let wait = levels
            .iter()
            .filter(|(_, level)| *level < 1.0)
            .map(|&(rate, level)| rate.wait(level))
            .max();
        if let Some(wait) = wait {
            // Kept fresh, so a full map evicts the buckets nobody uses before these.
            for (key, _) in &keys {
                buckets.touch(key);
            }
            drop(buckets);
            self.refused.fetch_add(1, Ordering::Relaxed);
            return Err(wait);
        }
        let mut evicted = 0;
        for ((key, _), (_, level)) in keys.iter().zip(levels) {
            let bucket = Bucket {
                tokens: level - 1.0,
                at: now,
            };
            evicted += buckets.put(key, bucket);
        }
        drop(buckets);
        if evicted > 0 {
            self.evicted.fetch_add(
                u64::try_from(evicted).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
        }
        Ok(Taken { keys })
    }

    /// Gives back the tokens of a lookup that found a session (a bucket evicted meanwhile is full).
    pub(crate) fn give_back(&self, taken: Taken, now: Instant) {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        for (key, factor) in taken.keys {
            let rate = self.rate.times(factor);
            if let Some(bucket) = buckets.get(&key) {
                let level = rate.level(Some(bucket), now);
                let back = Bucket {
                    tokens: (level + 1.0).min(rate.burst()),
                    at: now,
                };
                buckets.put(&key, back);
            }
        }
    }

    /// Keeps the tokens of a lookup that found no session.
    pub(crate) fn spend(&self, taken: Taken) {
        drop(taken);
        self.spent.fetch_add(1, Ordering::Relaxed);
    }

    /// What the allowance did and holds.
    pub(crate) fn stats(&self) -> LookupStats {
        let networks = self
            .buckets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        LookupStats {
            refused: self.refused.load(Ordering::Relaxed),
            spent: self.spent.load(Ordering::Relaxed),
            evicted: self.evicted.load(Ordering::Relaxed),
            networks,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    fn v6(s: &str) -> Option<IpAddr> {
        s.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
    }

    fn rate(burst: u32, per: Duration) -> Rate {
        Rate { burst, per }
    }

    #[test]
    fn levels_are_the_sign_in_networks_and_one_for_no_address() {
        assert_eq!(levels(None), [(Key::Local, 1)]);
        let four: Vec<u32> = levels(Some(v4(192, 0, 2, 7))).iter().map(|l| l.1).collect();
        assert_eq!(four, [1, 16]);
        let six: Vec<u32> = levels(v6("2001:db8:1:2::1")).iter().map(|l| l.1).collect();
        assert_eq!(six, [1, 4, 16]);
        assert_eq!(
            levels(v6("::ffff:192.0.2.7")),
            levels(Some(v4(192, 0, 2, 7)))
        );
    }

    #[test]
    fn a_network_gets_its_burst_then_waits_for_the_refill() {
        let lookups = Lookups::new(rate(3, Duration::from_mins(1)), 1000);
        let t0 = Instant::now();
        let client = Some(v4(192, 0, 2, 1));
        for _ in 0..3 {
            let Ok(taken) = lookups.take(client, t0) else {
                panic!("a lookup inside the burst was refused");
            };
            lookups.spend(taken);
        }
        // Exactly at the limit: the fourth is refused, with the time until one token is back.
        assert_eq!(
            lookups.take(client, t0).map(drop),
            Err(Duration::from_secs(20))
        );
        assert_eq!(
            lookups.stats(),
            LookupStats {
                refused: 1,
                spent: 3,
                evicted: 0,
                networks: 2,
            }
        );
        // Another address of the same /24 has its own bucket; another network is untouched.
        assert!(lookups.take(Some(v4(192, 0, 2, 2)), t0).is_ok());
        assert!(lookups.take(Some(v4(198, 51, 100, 1)), t0).is_ok());
        // A refusal took nothing: one token is back after 20 s, not later.
        let later = |s| t0 + Duration::from_secs(s);
        assert!(lookups.take(client, later(19)).is_err());
        assert!(lookups.take(client, later(20)).is_ok());
        assert!(lookups.take(client, later(20)).is_err());
    }

    #[test]
    fn found_sessions_give_their_token_back() {
        let lookups = Lookups::new(rate(1, Duration::from_hours(1)), 1000);
        let t0 = Instant::now();
        let client = v6("2001:db8::1");
        for _ in 0..100 {
            let Ok(taken) = lookups.take(client, t0) else {
                panic!("a live session spent the allowance");
            };
            lookups.give_back(taken, t0);
        }
        let Ok(unknown) = lookups.take(client, t0) else {
            panic!("the allowance was spent");
        };
        // While one lookup is in flight the burst of one is held: no second lookup.
        assert!(lookups.take(client, t0).is_err());
        lookups.spend(unknown);
        assert!(
            lookups.take(client, t0).is_err(),
            "one unknown token spent it"
        );
        // Requests without an address share one bucket of their own.
        let Ok(local) = lookups.take(None, t0) else {
            panic!("no-address lookups were refused at once");
        };
        assert!(lookups.take(None, t0).is_err());
        lookups.give_back(local, t0);
        assert!(lookups.take(None, t0).is_ok());
    }

    #[test]
    fn a_coarse_level_caps_addresses_rotated_inside_one_allocation() {
        let lookups = Lookups::new(rate(1, Duration::from_hours(1)), 100_000);
        let t0 = Instant::now();
        let allowed = |hosts: Vec<Option<IpAddr>>| {
            hosts
                .into_iter()
                .filter_map(|h| lookups.take(h, t0).ok())
                .fold(0, |n, t| {
                    lookups.spend(t);
                    n + 1
                })
        };
        // Sixteen /64s of one /56 hold four times the rate between them.
        assert_eq!(
            allowed((0..16).map(|i| v6(&format!("2001:db8:0:{i}::1"))).collect()),
            4
        );
        // 256 /64s spread over sixteen /56s of one /48: the /48 binds at sixteen.
        assert_eq!(
            allowed(
                (0..256)
                    .map(|i| v6(&format!("2001:db8:1:{:02x}{:02x}::1", i % 16, i / 16)))
                    .collect()
            ),
            16
        );
        // A /24 holds sixteen times the rate of one address.
        assert_eq!(
            allowed((0..=255).map(|d| Some(v4(198, 51, 100, d))).collect()),
            16
        );
    }

    #[test]
    fn a_full_map_evicts_the_least_recently_used_and_counts_it() {
        let lookups = Lookups::new(rate(1, Duration::from_mins(1)), 4);
        let t0 = Instant::now();
        assert!(lookups.take(None, t0).is_ok());
        assert!(lookups.take(Some(v4(192, 0, 2, 1)), t0).is_ok());
        assert_eq!(lookups.stats().networks, 3);
        // A new address: its /32 and /24 need two slots, one of the four is free.
        assert!(lookups.take(Some(v4(198, 51, 100, 1)), t0).is_ok());
        let s = lookups.stats();
        assert_eq!((s.evicted, s.networks), (1, 4));
        // A minute later every bucket is full again and expires as new networks come.
        let later = t0 + Duration::from_mins(1);
        assert!(lookups.take(Some(v4(203, 0, 113, 1)), later).is_ok());
        assert!(lookups.stats().networks <= 4);
        // The newest network's bucket is drained and kept: its next lookup is refused.
        assert!(lookups.take(Some(v4(203, 0, 113, 1)), later).is_err());
        // The smallest map still holds one attempt's levels.
        let tiny = Lookups::new(rate(1, Duration::from_mins(1)), 0);
        assert!(tiny.take(v6("2001:db8::1"), t0).is_ok());
        assert!(tiny.take(v6("2001:db8::1"), t0).is_err());
    }
}
