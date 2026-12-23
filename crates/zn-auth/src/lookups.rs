//! The allowance of session lookups that find no session, per client network (CLAUDE.md rules 18
//! and 19: an expensive operation is rate limited; docs/decisions.md 7.1 "Unknown tokens").
//!
//! A session token the principal cache does not answer costs one statement. Each client network
//! has a token bucket of `burst` lookups refilled evenly over `per` (`unknown_per_network`,
//! `ZN_AUTH_UNKNOWN_PER_MINUTE`): the request that runs a token's read takes a token first and
//! gives it back when the read finds a live session or fails in the database, so only reads that
//! end in a refusal spend the allowance. A token found live lately skips it altogether (the live
//! marks of `crate::cache`), so an outsider spending a shared address's allowance cannot refuse
//! the sessions of the people behind it. A network with no token left is refused before the read
//! (`429 ZN-A533`), so N random tokens send at most the allowance of statements, however fast they
//! come, and the reads in flight at once hold at most the allowance.
//!
//! The networks are the sign-in limiter's ([`crate::prefix::Net`], also those of the server's
//! allowance for unknown hosts): an IPv4 address and its /24 (16 times the rate), an IPv6 /64, its
//! /56 (4 times) and its /48 (16 times), so rotating addresses inside one allocation does not
//! multiply the allowance. The address is the client's as the server determined it (today the
//! socket's, so every client behind one proxy shares the proxy's buckets); a request without one
//! is refused (`ZN-A511`) like a sign-in, never a shared bucket. A refusal takes no token, so a
//! network hammering while refused does not drain the coarser levels it shares with its
//! neighbours.
//!
//! The map is bounded (`unknown_networks`, `ZN_AUTH_UNKNOWN_NETWORKS`, at least
//! [`crate::limiter::MIN_CAPACITY`]); a new network in a full map evicts the least recently used
//! bucket, and refused networks keep theirs fresh, so a flood of addresses never clears the
//! buckets of an attack in progress.
//!
//! ponytail: per process only, like the sign-in limiter. Tenant-affine routing (docs/decisions.md
//! section 12 "Load balancer") keeps per-tenant state nearly global when the server scales out, but
//! these buckets are per client network, so they stay per instance.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::limiter::{Bucket, Buckets, EXPIRE_PER_CHECK, MIN_CAPACITY, Rate};
use crate::prefix::Net;

/// One client's networks, finest first, with their share factors (no allocation).
type Levels = [Option<(Net, u32)>; 3];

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
/// lookup finds a session ([`Taken::give_back`]) or is dropped unsettled (the request went away
/// mid-read), kept only by [`Taken::spend`].
#[must_use]
pub(crate) struct Taken<'a> {
    lookups: &'a Lookups,
    /// The levels still to give back; emptied once settled.
    levels: Levels,
}

/// The buckets, shared by every request of the process.
pub(crate) struct Lookups {
    rate: Rate,
    buckets: Mutex<Buckets<Net>>,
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
    pub(crate) fn take(&self, client: IpAddr, now: Instant) -> Result<Taken<'_>, Duration> {
        let levels = Net::levels(client);
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        buckets.expire(now, self.rate.per, EXPIRE_PER_CHECK);
        let found = levels.map(|level| {
            level.map(|(net, factor)| {
                let rate = self.rate.times(factor);
                (rate, rate.level(buckets.get(&net), now))
            })
        });
        let wait = found
            .iter()
            .flatten()
            .filter(|(_, level)| *level < 1.0)
            .map(|&(rate, level)| rate.wait(level))
            .max();
        if let Some(wait) = wait {
            // Kept fresh, so a full map evicts the buckets nobody uses before these.
            for (net, _) in levels.iter().flatten() {
                buckets.touch(net);
            }
            drop(buckets);
            self.refused.fetch_add(1, Ordering::Relaxed);
            return Err(wait);
        }
        let mut evicted = 0;
        for ((net, _), (_, level)) in levels.iter().flatten().zip(found.iter().flatten()) {
            let bucket = Bucket {
                tokens: level - 1.0,
                at: now,
            };
            evicted += buckets.put(net, bucket);
        }
        drop(buckets);
        if evicted > 0 {
            self.evicted.fetch_add(
                u64::try_from(evicted).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
        }
        Ok(Taken {
            lookups: self,
            levels,
        })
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

impl Taken<'_> {
    /// Gives the tokens back: the lookup found a session.
    pub(crate) fn give_back(mut self, now: Instant) {
        self.restore(now);
    }

    /// Keeps the tokens: the lookup found no session.
    pub(crate) fn spend(mut self) {
        self.levels = [None; 3];
        self.lookups.spent.fetch_add(1, Ordering::Relaxed);
    }

    /// Gives back what is still held (a bucket evicted meanwhile is full), once.
    fn restore(&mut self, now: Instant) {
        let levels = std::mem::take(&mut self.levels);
        if levels.iter().all(Option::is_none) {
            return;
        }
        let lookups = self.lookups;
        let mut buckets = lookups
            .buckets
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (net, factor) in levels.into_iter().flatten() {
            let rate = lookups.rate.times(factor);
            if let Some(bucket) = buckets.get(&net) {
                let level = rate.level(Some(bucket), now);
                let back = Bucket {
                    tokens: (level + 1.0).min(rate.burst()),
                    at: now,
                };
                buckets.put(&net, back);
            }
        }
    }
}

impl Drop for Taken<'_> {
    /// An unsettled lookup (its request dropped mid-read) found nothing out: its tokens go back.
    fn drop(&mut self) {
        self.restore(Instant::now());
    }
}

impl std::fmt::Debug for Taken<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Taken")
            .field("levels", &self.levels)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    fn v6(s: &str) -> IpAddr {
        s.parse::<Ipv6Addr>()
            .map_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED), IpAddr::V6)
    }

    fn rate(burst: u32, per: Duration) -> Rate {
        Rate { burst, per }
    }

    #[test]
    fn a_network_gets_its_burst_then_waits_for_the_refill() {
        let lookups = Lookups::new(rate(3, Duration::from_mins(1)), 1000);
        let t0 = Instant::now();
        let client = v4(192, 0, 2, 1);
        for _ in 0..3 {
            let Ok(taken) = lookups.take(client, t0) else {
                panic!("a lookup inside the burst was refused");
            };
            taken.spend();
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
        assert!(lookups.take(v4(192, 0, 2, 2), t0).map(Taken::spend).is_ok());
        assert!(
            lookups
                .take(v4(198, 51, 100, 1), t0)
                .map(Taken::spend)
                .is_ok()
        );
        // A refusal took nothing: one token is back after 20 s, not later.
        let later = |s| t0 + Duration::from_secs(s);
        assert!(lookups.take(client, later(19)).is_err());
        assert!(lookups.take(client, later(20)).map(Taken::spend).is_ok());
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
            taken.give_back(t0);
        }
        let Ok(unknown) = lookups.take(client, t0) else {
            panic!("the allowance was spent");
        };
        // While one lookup is in flight the burst of one is held: no second lookup.
        assert!(lookups.take(client, t0).is_err());
        unknown.spend();
        assert!(
            lookups.take(client, t0).is_err(),
            "one unknown token spent it"
        );
        // A mapped IPv4 address is that address.
        let Ok(mapped) = lookups.take(v6("::ffff:192.0.2.7"), t0) else {
            panic!("a fresh network was refused");
        };
        mapped.spend();
        assert!(lookups.take(v4(192, 0, 2, 7), t0).is_err());
    }

    #[test]
    fn a_coarse_level_caps_addresses_rotated_inside_one_allocation() {
        let lookups = Lookups::new(rate(1, Duration::from_hours(1)), 100_000);
        let t0 = Instant::now();
        let allowed = |hosts: Vec<IpAddr>| {
            hosts
                .into_iter()
                .filter_map(|h| lookups.take(h, t0).ok())
                .fold(0, |n, t| {
                    t.spend();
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
            allowed((0..=255).map(|d| v4(198, 51, 100, d)).collect()),
            16
        );
    }

    #[test]
    fn a_full_map_evicts_the_least_recently_used_and_counts_it() {
        let lookups = Lookups::new(rate(1, Duration::from_mins(1)), 4);
        let t0 = Instant::now();
        assert!(lookups.take(v4(192, 0, 2, 1), t0).map(Taken::spend).is_ok());
        assert!(
            lookups
                .take(v4(198, 51, 100, 1), t0)
                .map(Taken::spend)
                .is_ok()
        );
        assert_eq!(lookups.stats().networks, 4);
        // A new address: its /32 and /24 evict the two oldest buckets.
        assert!(
            lookups
                .take(v4(203, 0, 113, 1), t0)
                .map(Taken::spend)
                .is_ok()
        );
        let s = lookups.stats();
        assert_eq!((s.evicted, s.networks), (2, 4));
        // A minute later every bucket is full again and expires as new networks come (an IPv6
        // address: its /64, /56 and /48 take three of the four slots).
        let later = t0 + Duration::from_mins(1);
        assert!(
            lookups
                .take(v6("2001:db8:1::1"), later)
                .map(Taken::spend)
                .is_ok()
        );
        assert!(lookups.stats().networks <= 4);
        // The newest network's bucket is drained and kept: its next lookup is refused.
        assert!(lookups.take(v6("2001:db8:1::1"), later).is_err());
        // The smallest map still holds one attempt's levels.
        let tiny = Lookups::new(rate(1, Duration::from_mins(1)), 0);
        assert!(tiny.take(v6("2001:db8::1"), t0).map(Taken::spend).is_ok());
        assert!(tiny.take(v6("2001:db8::1"), t0).is_err());
    }

    #[test]
    fn an_unsettled_lookup_gives_its_tokens_back_once() {
        let lookups = Lookups::new(rate(1, Duration::from_hours(1)), 1000);
        let client = v4(192, 0, 2, 9);
        let t0 = Instant::now();
        let Ok(taken) = lookups.take(client, t0) else {
            panic!("a fresh network was refused");
        };
        assert!(lookups.take(client, t0).is_err(), "held while in flight");
        // Its request went away mid-read: nothing was found out, nothing is spent.
        drop(taken);
        assert_eq!(lookups.stats().spent, 0);
        let Ok(again) = lookups.take(client, t0) else {
            panic!("a dropped lookup kept its token");
        };
        // A settled lookup gives nothing back when it goes.
        again.spend();
        assert!(lookups.take(client, t0).is_err(), "spent stays spent");
        assert_eq!(lookups.stats().spent, 1);
        let shown = format!("{:?}", lookups.take(v4(198, 51, 100, 9), t0));
        assert!(shown.starts_with("Ok(Taken { levels: [Some("), "{shown}");
    }
}
