//! The allowance of host lookups that find no tenant, per client network (CLAUDE.md rules 18 and 19:
//! an expensive operation is rate limited; docs/decisions.md 7.1 "Host lookups").
//!
//! A host the cache does not hold costs one statement on the control connection. Each client
//! network has a token bucket of `burst` lookups refilled evenly over `per`
//! (`ZN_UNKNOWN_HOSTS_PER_MINUTE`): a lookup takes a token first and gives it back when it finds a
//! tenant, so only lookups of unknown hosts spend the allowance, and a proxy refreshing many known
//! hosts is never limited. A network with no token left is refused before the lookup (`429
//! ZN-H428`), so N random hosts send at most the allowance of statements, however fast they come.
//!
//! The networks are those of the sign-in limiter: an IPv4 address and its /24 (16 times the
//! rate), an IPv6 /64, its /56 (4 times) and its /48 (16 times), so rotating addresses inside one
//! allocation does not multiply the allowance. A request without a client address (in-process
//! callers) counts against one network of its own. A refusal takes no token, so a network
//! hammering while refused does not drain the coarser levels it shares with its neighbours.
//!
//! The buckets are bounded (`ZN_UNKNOWN_HOSTS_NETWORKS`, [`DEFAULT_NETWORKS`]); a new network in a
//! full map evicts one bucket by the CLOCK rule: the first the hand finds either full again (nobody
//! took from it for a whole period, so dropping it loses nothing) or not used since the hand last
//! passed it. A bucket in use, an attack in progress among them, is spared once per turn, and a flood
//! of addresses never clears the others. Not strictly a full bucket first: that would scan every
//! bucket per eviction under the lock.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::clock::{Clock, Put};

/// `ZN_UNKNOWN_HOSTS_NETWORKS`: most client networks with a bucket, by default and at most.
pub const DEFAULT_NETWORKS: usize = 65_536;
pub const MIN_NETWORKS: usize = 1_024;
pub const MAX_NETWORKS: usize = 4_194_304;

/// `ZN_UNKNOWN_HOSTS_PER_MINUTE`: its default and its bounds.
pub const DEFAULT_PER_MINUTE: u32 = 60;
pub const MAX_PER_MINUTE: u32 = 60_000;

/// `burst` lookups of unknown hosts at once, refilled evenly over `per`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostRate {
    burst: u32,
    per: Duration,
}

impl HostRate {
    /// The default: [`DEFAULT_PER_MINUTE`] per minute.
    pub const DEFAULT: Self = Self {
        burst: DEFAULT_PER_MINUTE,
        per: Duration::from_secs(60),
    };

    /// `n` per minute (at least 1).
    #[must_use]
    pub fn per_minute(n: u32) -> Self {
        Self::new(n, Duration::from_secs(60))
    }

    /// `burst` at once (at least 1), refilled evenly over `per` (at least a millisecond).
    #[must_use]
    pub fn new(burst: u32, per: Duration) -> Self {
        Self {
            burst: burst.max(1),
            per: per.max(Duration::from_millis(1)),
        }
    }

    #[must_use]
    pub fn burst(self) -> u32 {
        self.burst
    }

    fn times(self, factor: u32) -> Self {
        Self {
            burst: self.burst.saturating_mul(factor),
            per: self.per,
        }
    }

    /// Tokens refilled per second.
    fn refill(self) -> f64 {
        f64::from(self.burst) / self.per.as_secs_f64()
    }

    /// The tokens of `bucket` at `now`; a network with no bucket is full.
    fn level(self, bucket: Option<&Bucket>, now: Instant) -> f64 {
        let full = f64::from(self.burst);
        bucket.map_or(full, |b| {
            let elapsed = now.saturating_duration_since(b.at).as_secs_f64();
            (b.tokens + elapsed * self.refill()).min(full)
        })
    }

    /// How long until a bucket at `level` (below one token) holds one.
    fn wait(self, level: f64) -> Duration {
        Duration::try_from_secs_f64((1.0 - level) / self.refill()).unwrap_or(self.per)
    }
}

/// A client network, already masked, or the one network of requests without an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Net {
    V4 { addr: u32, len: u8 },
    V6 { addr: u128, len: u8 },
    Local,
}

/// The levels of an IPv4 client, finest first, each with how many times the rate it allows.
const V4_LEVELS: [(u8, u32); 2] = [(32, 1), (24, 16)];
/// The levels of an IPv6 client: its /64 (one host), /56 (a usual customer) and /48 (a site).
const V6_LEVELS: [(u8, u32); 3] = [(64, 1), (56, 4), (48, 16)];

/// The networks one client is counted in, finest first, each with its share factor: at most three,
/// held inline, so a lookup allocates nothing for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Levels {
    nets: [(Net, u32); 3],
    /// How many of `nets` count, 1 to 3; the rest are filler.
    len: usize,
}

impl Levels {
    fn as_slice(&self) -> &[(Net, u32)] {
        self.nets.get(..self.len).unwrap_or(&self.nets)
    }
}

/// The networks `client` is counted in.
fn levels(client: Option<IpAddr>) -> Levels {
    let mut out = Levels {
        nets: [(Net::Local, 1); 3],
        len: 1,
    };
    match client.map(|ip| ip.to_canonical()) {
        None => {}
        Some(IpAddr::V4(v4)) => {
            let addr = u32::from(v4);
            for (slot, &(len, factor)) in out.nets.iter_mut().zip(&V4_LEVELS) {
                let mask = u32::MAX.checked_shl(32 - u32::from(len)).unwrap_or(0);
                let addr = addr & mask;
                *slot = (Net::V4 { addr, len }, factor);
            }
            out.len = V4_LEVELS.len();
        }
        Some(IpAddr::V6(v6)) => {
            let addr = u128::from(v6);
            for (slot, &(len, factor)) in out.nets.iter_mut().zip(&V6_LEVELS) {
                let mask = u128::MAX.checked_shl(128 - u32::from(len)).unwrap_or(0);
                let addr = addr & mask;
                *slot = (Net::V6 { addr, len }, factor);
            }
            out.len = V6_LEVELS.len();
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

/// A token taken from every level of one client's networks, for one lookup: given back when the
/// lookup finds a tenant ([`Lookups::give_back`]), kept otherwise.
#[derive(Debug)]
#[must_use]
pub(crate) struct Taken {
    nets: Levels,
}

impl Taken {
    /// Consumed: a token is given back once.
    fn into_levels(self) -> Levels {
        self.nets
    }
}

/// The buckets, shared by every request of the process.
pub(crate) struct Lookups {
    rate: OnceLock<HostRate>,
    buckets: Mutex<Clock<Net, Bucket>>,
    refused: AtomicU64,
    evicted: AtomicU64,
}

impl Lookups {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            rate: OnceLock::new(),
            buckets: Mutex::new(Clock::new(max)),
            refused: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
        }
    }

    /// Sets the rate; only the first call counts, before the first lookup (which fixes the default).
    pub(crate) fn set_rate(&self, rate: HostRate) -> bool {
        self.rate.set(rate).is_ok()
    }

    pub(crate) fn rate(&self) -> HostRate {
        *self.rate.get_or_init(|| HostRate::DEFAULT)
    }

    /// Takes a token from every network of `client` at `now`, or from none of them.
    ///
    /// # Errors
    /// The `Retry-After` delay (the longest of the empty levels) when any level has no token.
    pub(crate) fn take(&self, client: Option<IpAddr>, now: Instant) -> Result<Taken, Duration> {
        let rate = self.rate();
        let nets = levels(client);
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let mut wait = None;
        let mut found = [0.0; 3];
        for (&(net, factor), found) in nets.as_slice().iter().zip(&mut found) {
            let rate = rate.times(factor);
            // Marks the bucket used, so a full map evicts the buckets of an attack in progress last.
            let level = rate.level(buckets.get_mut(&net).map(|b| &*b), now);
            if level < 1.0 {
                wait = wait.max(Some(rate.wait(level)));
            }
            *found = level;
        }
        if let Some(wait) = wait {
            drop(buckets);
            self.refused.fetch_add(1, Ordering::Relaxed);
            return Err(wait);
        }
        let per = rate.per;
        for (&(net, _), level) in nets.as_slice().iter().zip(found) {
            let bucket = Bucket {
                tokens: level - 1.0,
                at: now,
            };
            // A bucket nobody took from for a whole period is full again: dropping it loses nothing.
            let full = |b: &Bucket| now.saturating_duration_since(b.at) >= per;
            if buckets.put(&net, bucket, |&n| n, full) == Put::Evicted {
                self.evicted.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(Taken { nets })
    }

    /// Gives back the tokens of a lookup that found a tenant (a bucket evicted meanwhile is full).
    pub(crate) fn give_back(&self, taken: Taken, now: Instant) {
        let nets = taken.into_levels();
        let rate = self.rate();
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        for &(net, factor) in nets.as_slice() {
            let rate = rate.times(factor);
            if let Some(bucket) = buckets.get_mut(&net) {
                let level = rate.level(Some(bucket), now);
                *bucket = Bucket {
                    tokens: (level + 1.0).min(f64::from(rate.burst)),
                    at: now,
                };
            }
        }
    }

    /// Holds at most `max` buckets from now on (`ZN_UNKNOWN_HOSTS_NETWORKS`).
    pub(crate) fn set_max(&self, max: usize) {
        self.buckets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_max(max);
    }

    /// Lookups refused since start, buckets evicted since start, networks with a bucket now.
    pub(crate) fn counts(&self) -> (u64, u64, usize) {
        let networks = self
            .buckets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        (
            self.refused.load(Ordering::Relaxed),
            self.evicted.load(Ordering::Relaxed),
            networks,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    fn v6(s: &str) -> Option<IpAddr> {
        s.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
    }

    #[test]
    fn networks_are_masked_per_level_and_mapped_addresses_count_as_ipv4() {
        let nets = levels(Some(v4(192, 0, 2, 77)));
        assert_eq!(
            nets.as_slice(),
            [
                (
                    Net::V4 {
                        addr: 0xC000_024D,
                        len: 32
                    },
                    1
                ),
                (
                    Net::V4 {
                        addr: 0xC000_0200,
                        len: 24
                    },
                    16
                ),
            ]
        );
        assert_eq!(levels(v6("::ffff:192.0.2.77")), nets);
        let six = levels(v6("2001:db8:1:2:3:4:5:6"));
        let six = six.as_slice();
        let expect = |s: &str, len| Net::V6 {
            addr: s.parse::<Ipv6Addr>().map_or_default(u128::from),
            len,
        };
        assert_eq!(
            six,
            [
                (expect("2001:db8:1:2::", 64), 1),
                (expect("2001:db8:1::", 56), 4),
                (expect("2001:db8:1::", 48), 16),
            ]
        );
        assert_eq!(levels(None).as_slice(), [(Net::Local, 1)]);
    }

    #[test]
    fn a_network_gets_its_burst_then_waits_for_the_refill() {
        let lookups = Lookups::new(DEFAULT_NETWORKS);
        assert!(lookups.set_rate(HostRate::new(3, Duration::from_secs(60))));
        assert!(!lookups.set_rate(HostRate::DEFAULT), "the first rate stays");
        let t0 = Instant::now();
        let client = Some(v4(192, 0, 2, 1));
        for _ in 0..3 {
            assert!(lookups.take(client, t0).is_ok());
        }
        // Exactly at the limit: the fourth is refused, with the time until one token is back.
        let Err(wait) = lookups.take(client, t0) else {
            panic!("the fourth lookup was allowed");
        };
        assert_eq!(wait, Duration::from_secs(20));
        assert_eq!(lookups.counts(), (1, 0, 2));
        // Another address of the same /24 has its own /32 bucket; another network is untouched.
        assert!(lookups.take(Some(v4(192, 0, 2, 2)), t0).is_ok());
        assert!(lookups.take(Some(v4(198, 51, 100, 1)), t0).is_ok());
        // A refusal took nothing: one token is back after 20 s, not later.
        assert!(lookups.take(client, t0 + Duration::from_secs(19)).is_err());
        assert!(lookups.take(client, t0 + Duration::from_secs(20)).is_ok());
        assert!(lookups.take(client, t0 + Duration::from_secs(20)).is_err());
    }

    #[test]
    fn found_tenants_give_their_token_back() {
        let lookups = Lookups::new(DEFAULT_NETWORKS);
        lookups.set_rate(HostRate::new(1, Duration::from_secs(3600)));
        let t0 = Instant::now();
        let client = v6("2001:db8::1");
        for _ in 0..100 {
            let Ok(taken) = lookups.take(client, t0) else {
                panic!("a known host spent the allowance");
            };
            lookups.give_back(taken, t0);
        }
        let unknown = lookups.take(client, t0);
        assert!(unknown.is_ok());
        assert!(
            lookups.take(client, t0).is_err(),
            "one unknown host spent it"
        );
        // Concurrent lookups each hold a token: no more are in flight than the burst.
        let other = Some(v4(203, 0, 113, 9));
        let first = lookups.take(other, t0);
        assert!(first.is_ok() && lookups.take(other, t0).is_err());
        if let Ok(first) = first {
            lookups.give_back(first, t0);
        }
        assert!(lookups.take(other, t0).is_ok());
    }

    #[test]
    fn a_coarse_level_caps_addresses_rotated_inside_one_allocation() {
        let lookups = Lookups::new(DEFAULT_NETWORKS);
        lookups.set_rate(HostRate::new(1, Duration::from_secs(3600)));
        let t0 = Instant::now();
        // Sixteen /64s of one /56 hold four times the rate between them, a /48 sixteen times.
        let allowed = (0..16)
            .filter(|i| lookups.take(v6(&format!("2001:db8:0:{i}::1")), t0).is_ok())
            .count();
        assert_eq!(allowed, 4);
        // 256 /64s spread over sixteen /56s of one /48: the /48 binds.
        let allowed = (0..256)
            .filter(|i| {
                let host = format!("2001:db8:1:{:02x}{:02x}::1", i % 16, i / 16);
                lookups.take(v6(&host), t0).is_ok()
            })
            .count();
        assert_eq!(allowed, 16);
        // A /24 holds sixteen times the rate of one address.
        let allowed = (0..=255)
            .filter(|&d| lookups.take(Some(v4(198, 51, 100, d)), t0).is_ok())
            .count();
        assert_eq!(allowed, 16);
    }

    #[test]
    fn a_full_map_evicts_one_bucket_unused_or_refilled() {
        let lookups = Lookups::new(4);
        lookups.set_rate(HostRate::new(1, Duration::from_secs(60)));
        let t0 = Instant::now();
        // Requests without an address count as one network (one bucket).
        assert!(lookups.take(None, t0).is_ok());
        assert!(lookups.take(None, t0).is_err());
        assert!(lookups.take(Some(v4(192, 0, 2, 1)), t0).is_ok());
        assert_eq!(lookups.counts().2, 3);
        // A minute later the old buckets are full again: new networks replace them one at a time.
        let later = t0 + Duration::from_secs(60);
        assert!(lookups.take(Some(v4(198, 51, 100, 1)), later).is_ok());
        assert_eq!(lookups.counts().2, 4);
        assert!(lookups.take(Some(v4(203, 0, 113, 1)), later).is_ok());
        let (_, evicted, networks) = lookups.counts();
        assert_eq!((evicted, networks), (3, 4));
        // The new network's bucket is drained and kept: its next lookup is refused.
        assert!(lookups.take(Some(v4(203, 0, 113, 1)), later).is_err());
    }

    #[test]
    fn a_token_given_back_after_its_bucket_was_evicted_changes_nothing() {
        let lookups = Lookups::new(2);
        lookups.set_rate(HostRate::new(1, Duration::from_secs(3600)));
        let t0 = Instant::now();
        let first = Some(v4(192, 0, 2, 1));
        let Ok(taken) = lookups.take(first, t0) else {
            panic!("the first lookup was refused");
        };
        // Another network takes both places: the first one's /32 and /24 buckets are gone.
        let second = Some(v4(198, 51, 100, 1));
        assert!(lookups.take(second, t0).is_ok());
        assert_eq!(lookups.counts(), (0, 2, 2));
        // Giving the token back finds no bucket to fill and creates none.
        lookups.give_back(taken, t0);
        assert_eq!(lookups.counts(), (0, 2, 2));
        // The other network's drained buckets were not touched; the first is full again.
        assert!(lookups.take(second, t0).is_err());
        assert!(lookups.take(first, t0).is_ok());
    }

    #[test]
    fn a_smaller_map_keeps_at_most_its_bound() {
        let lookups = Lookups::new(DEFAULT_NETWORKS);
        let t0 = Instant::now();
        for d in 0..=255 {
            assert!(lookups.take(Some(v4(10, 0, d, 1)), t0).is_ok());
        }
        assert_eq!(lookups.counts().2, 512);
        lookups.set_max(100);
        assert_eq!(lookups.counts().2, 100);
        assert!(lookups.take(Some(v4(10, 1, 0, 1)), t0).is_ok());
        assert_eq!(lookups.counts().2, 100);
    }
}
