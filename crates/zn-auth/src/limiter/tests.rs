use std::net::Ipv4Addr;

use super::*;
use crate::AuthConfig;

const MINUTE: Duration = Duration::from_mins(1);

fn rate(burst: u32) -> Rate {
    Rate { burst, per: MINUTE }
}

fn limiter(per_login: Rate, per_network: Rate, capacity: usize) -> Limiter {
    Limiter::new(per_login, per_network, capacity).unwrap()
}

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap_or_else(|e| panic!("{text}: {e}"))
}

/// Takes one token of `key` at `rate` from `b`, as [`Limiter::check`] does for one map.
fn take(b: &mut Buckets<u32>, key: u32, rate: Rate, now: Instant) -> Result<(), Duration> {
    let counted = [Counted {
        key,
        rate,
        level: rate.level(b.get(&key), now),
    }];
    if let Some(wait) = refused(&counted) {
        b.touch(&key);
        return Err(wait);
    }
    b.put(&key, counted[0].taken(now));
    Ok(())
}

#[test]
fn a_bucket_allows_its_burst_then_refills_evenly() {
    let mut b = Buckets::new(10);
    let r = rate(3);
    let t0 = Instant::now();
    for _ in 0..3 {
        assert_eq!(take(&mut b, 1, r, t0), Ok(()));
    }
    let wait = take(&mut b, 1, r, t0).expect_err("empty");
    assert!((19..=20).contains(&wait.as_secs()), "{wait:?}");
    // One token every 20 s.
    assert!(take(&mut b, 1, r, t0 + Duration::from_secs(19)).is_err());
    assert_eq!(take(&mut b, 1, r, t0 + Duration::from_secs(20)), Ok(()));
    // Other keys are independent.
    assert_eq!(take(&mut b, 2, r, t0), Ok(()));
    // Never more than the burst, however long it waited.
    let later = t0 + Duration::from_hours(1);
    for _ in 0..3 {
        assert_eq!(take(&mut b, 1, r, later), Ok(()));
    }
    assert!(take(&mut b, 1, r, later).is_err());
}

#[test]
fn a_full_map_evicts_the_least_recently_used_bucket_and_never_refuses() {
    let mut b = Buckets::new(2);
    let r = rate(1);
    let t0 = Instant::now();
    assert_eq!(take(&mut b, 1, r, t0), Ok(()));
    assert_eq!(take(&mut b, 2, r, t0), Ok(()));
    // Key 1 is refused, which keeps it fresh: key 2 is now the least recently used.
    assert!(take(&mut b, 1, r, t0).is_err());
    // Full, nothing refilled: a new key still gets its burst, evicting key 2.
    assert_eq!(take(&mut b, 3, r, t0), Ok(()));
    assert_eq!(b.len(), 2);
    assert!(b.get(&2).is_none(), "the least recently used went");
    assert!(
        take(&mut b, 1, r, t0).is_err(),
        "key 1 kept its empty bucket"
    );
    assert_eq!(
        b.order.len(),
        b.map.len(),
        "the order tracks every key once"
    );
    // Touching a key with no bucket stores nothing.
    b.touch(&9);
    assert_eq!(b.len(), 2);
}

#[test]
fn degenerate_rates_and_capacity() {
    let t0 = Instant::now();
    let mut b = Buckets::new(10);
    assert_eq!(take(&mut b, 1, rate(0), t0), Err(MINUTE));
    let instant = Rate {
        burst: 1,
        per: Duration::ZERO,
    };
    assert_eq!(take(&mut b, 2, instant, t0), Ok(()));
    assert_eq!(take(&mut b, 2, instant, t0), Ok(()), "refills immediately");
    // A zero capacity still holds one bucket: a map holding none would limit nothing.
    let mut zero = Buckets::new(0);
    assert_eq!(take(&mut zero, 1, rate(1), t0), Ok(()));
    assert!(take(&mut zero, 1, rate(1), t0).is_err());
    assert_eq!(rate(2).times(3), rate(6));
    assert_eq!(rate(u32::MAX).times(16), rate(u32::MAX), "saturates");
}

#[test]
fn the_limiter_keys_logins_by_network() {
    let l = limiter(rate(2), rate(3), 100);
    assert!(format!("{l:?}").contains("Limiter"));
    let t0 = Instant::now();
    let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    let other_ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));
    let t = TenantId(1);
    assert_eq!(l.check(t, "a", ip, t0), Ok(()));
    assert_eq!(l.check(t, "a", ip, t0), Ok(()));
    // The login's bucket for this network is empty...
    assert!(l.check(t, "a", ip, t0).is_err());
    // ...but the same login from another network still works (the user, not the attacker).
    assert_eq!(l.check(t, "a", other_ip, t0), Ok(()));
    // The same login in another tenant is another bucket.
    assert_eq!(l.check(TenantId(2), "a", other_ip, t0), Ok(()));
    // The refused attempt took nothing: the first network has one attempt left, for any login.
    assert_eq!(l.check(t, "b", ip, t0), Ok(()));
    assert!(l.check(t, "c", ip, t0).is_err(), "its three are spent");
}

#[test]
fn ipv6_addresses_of_one_64_share_buckets() {
    let limiter = limiter(rate(1), rate(10), 100);
    let t0 = Instant::now();
    let tenant = TenantId(1);
    assert_eq!(
        limiter.check(tenant, "a", ip("2001:db8:1:2::1"), t0),
        Ok(())
    );
    assert!(
        limiter
            .check(tenant, "a", ip("2001:db8:1:2::ffff"), t0)
            .is_err(),
        "same /64"
    );
    assert_eq!(
        limiter.check(tenant, "a", ip("2001:db8:1:3::1"), t0),
        Ok(()),
        "another /64"
    );
}

#[test]
fn a_56_and_a_48_cap_the_64s_inside_them() {
    // One attempt per /64, four per /56, sixteen per /48.
    let l = limiter(rate(100), rate(1), 1000);
    let t0 = Instant::now();
    let t = TenantId(1);
    let host = |n: u32| ip(&format!("2001:db8:1:{n:x}::1"));
    // 0x00..0x03 share the /56 2001:db8:1::/56.
    for n in 0..4 {
        assert_eq!(l.check(t, "a", host(n), t0), Ok(()), "/64 {n}");
    }
    assert!(l.check(t, "a", host(4), t0).is_err(), "the /56 is spent");
    // Another /56 of the same /48 has its own share, until the /48's sixteen are spent.
    let mut admitted = 4;
    for n in (0x100..0x1000).step_by(0x100) {
        if l.check(t, "a", host(n), t0).is_ok() {
            admitted += 1;
        }
    }
    assert_eq!(admitted, 16, "the /48 allows sixteen");
    assert!(
        l.check(t, "a", host(0xff00), t0).is_err(),
        "the /48 is spent"
    );
    assert_eq!(
        l.check(t, "a", ip("2001:db8:2::1"), t0),
        Ok(()),
        "another /48 of the same /32 is unaffected"
    );
}

#[test]
fn a_24_caps_the_ipv4_addresses_inside_it() {
    let l = limiter(rate(100), rate(1), 1000);
    let t0 = Instant::now();
    let t = TenantId(1);
    for n in 0..16 {
        assert_eq!(l.check(t, "a", ip(&format!("198.51.100.{n}")), t0), Ok(()));
    }
    assert!(l.check(t, "a", ip("198.51.100.200"), t0).is_err());
    assert_eq!(
        l.check(t, "a", ip("198.51.101.1"), t0),
        Ok(()),
        "another /24"
    );
}

#[test]
fn a_refused_64_does_not_drain_its_neighbours_share() {
    let l = limiter(rate(100), rate(1), 1000);
    let t0 = Instant::now();
    let t = TenantId(1);
    let attacker = ip("2001:db8:1:1::1");
    assert_eq!(l.check(t, "a", attacker, t0), Ok(()));
    for _ in 0..1000 {
        assert!(l.check(t, "a", attacker, t0).is_err());
    }
    // Three of the /56's four are left for the other /64s inside it.
    for n in 2..5 {
        assert_eq!(
            l.check(t, "a", ip(&format!("2001:db8:1:{n}::1")), t0),
            Ok(())
        );
    }
}

/// The audit's flood (notes/handoff/audit.md 4.1) at the default settings: 200 000 attempts from one
/// /48, cycling through every one of its 65 536 /64s, never stop another network from signing in.
#[test]
fn a_48_flooding_fresh_64s_never_locks_out_another_network() {
    let config = AuthConfig::default();
    let l = limiter(
        config.per_login,
        config.per_network,
        config.limiter_capacity,
    );
    let t0 = Instant::now();
    let t = TenantId(1);
    let mut admitted = 0_u32;
    for n in 0..200_000_u32 {
        let flood = ip(&format!(
            "2001:db8:aa:{:x}::{:x}",
            n % 65_536,
            n / 65_536 + 1
        ));
        if l.check(t, &format!("user{n}"), flood, t0).is_ok() {
            admitted += 1;
        }
    }
    // The /48's share: sixteen times the per-network burst.
    assert_eq!(admitted, config.per_network.burst * 16);
    let state = l.state.lock().unwrap_or_else(PoisonError::into_inner);
    assert!(
        state.networks.len() <= usize::try_from(admitted).unwrap_or(usize::MAX) * 3,
        "refused attempts make no buckets: {}",
        state.networks.len()
    );
    drop(state);
    assert!(
        l.check(t, "someone", ip("2001:db8:aa:ffff::1"), t0)
            .is_err(),
        "the flooding /48 is limited"
    );
    assert_eq!(l.check(t, "someone", ip("192.0.2.1"), t0), Ok(()), "IPv4");
    assert_eq!(
        l.check(t, "someone", ip("2001:db8:bb::1"), t0),
        Ok(()),
        "another /48 of the same /32"
    );
}

/// More networks than the map holds (each in its own /24, so no level caps them): the map stays at
/// its capacity and a network it has never seen is still admitted.
#[test]
fn a_full_map_never_refuses_an_unrelated_network() {
    let l = limiter(rate(5), rate(5), 100);
    let t0 = Instant::now();
    let t = TenantId(1);
    for n in 0..1000_u32 {
        let [_, _, a, b] = n.to_be_bytes();
        let addr = IpAddr::V4(Ipv4Addr::new(10, a, b, 1));
        assert_eq!(l.check(t, "a", addr, t0), Ok(()), "network {n}");
    }
    {
        let state = l.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(state.networks.len(), 100);
        assert_eq!(state.logins.len(), 100);
    }
    assert_eq!(l.check(t, "a", ip("203.0.113.9"), t0), Ok(()));
}

#[test]
fn logins_are_kept_as_keyed_fixed_size_digests() {
    let l = limiter(rate(1), rate(100), 100);
    let other = limiter(rate(1), rate(100), 100);
    let state = l.state.lock().unwrap_or_else(PoisonError::into_inner);
    let other_state = other.state.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(state.digest("a"), state.digest("a"), "stable");
    assert_ne!(state.digest("a"), state.digest("b"));
    assert_ne!(
        state.digest("a"),
        other_state.digest("a"),
        "keyed per limiter"
    );
    drop((state, other_state));
    // A huge login costs a bucket of the same size as any other, and still counts per login.
    let t0 = Instant::now();
    let huge = "x".repeat(1 << 20);
    let addr = ip("192.0.2.1");
    assert_eq!(l.check(TenantId(1), &huge, addr, t0), Ok(()));
    assert!(l.check(TenantId(1), &huge, addr, t0).is_err());
    assert_eq!(l.check(TenantId(1), "x", addr, t0), Ok(()));
}

#[test]
fn buckets_full_again_are_dropped_oldest_first() {
    let mut b = Buckets::new(100);
    let r = rate(2);
    let t0 = Instant::now();
    for key in 0..6 {
        assert_eq!(
            take(&mut b, key, r, t0 + Duration::from_secs(u64::from(key))),
            Ok(())
        );
    }
    // At t0 + 61 s, keys 0 and 1 have refilled; key 2 has not, so the sweep stops there.
    b.expire(t0 + Duration::from_secs(61), MINUTE, 10);
    assert_eq!(b.len(), 4);
    assert!(b.get(&0).is_none() && b.get(&1).is_none() && b.get(&2).is_some());
    // At most `max` per call.
    let later = t0 + Duration::from_hours(1);
    b.expire(later, MINUTE, 3);
    assert_eq!(b.len(), 1);
    b.expire(later, MINUTE, 3);
    assert_eq!(b.len(), 0);
    b.expire(later, MINUTE, 3);
    // A bucket refused since (touched, so recently used) but not taken from is full and dropped.
    assert_eq!(take(&mut b, 7, rate(1), t0), Ok(()));
    assert!(take(&mut b, 7, rate(1), t0 + Duration::from_secs(30)).is_err());
    b.expire(t0 + MINUTE, MINUTE, 1);
    assert_eq!(b.len(), 0);
}

#[test]
fn the_limiter_empties_once_the_traffic_ends() {
    let l = limiter(rate(100), rate(100), 1000);
    let t0 = Instant::now();
    let t = TenantId(1);
    for n in 0..50_u8 {
        assert_eq!(
            l.check(t, "a", IpAddr::V4(Ipv4Addr::new(10, n, 0, 1)), t0),
            Ok(())
        );
    }
    let later = t0 + Duration::from_mins(2);
    // 100 network and 50 login buckets are left; each attempt drops up to four of each.
    for _ in 0..30 {
        assert_eq!(l.check(t, "b", ip("203.0.113.9"), later), Ok(()));
    }
    let state = l.state.lock().unwrap_or_else(PoisonError::into_inner);
    // Only the one network still sending (its address and its /24) and its login are left.
    assert_eq!((state.networks.len(), state.logins.len()), (2, 1));
}

#[test]
fn a_map_too_small_for_one_attempt_is_raised_to_the_minimum() {
    // With room for fewer than an attempt's three levels, the /64 would evict its own /56.
    let l = limiter(rate(100), rate(1), 0);
    let t0 = Instant::now();
    let t = TenantId(1);
    for n in 0..4 {
        assert_eq!(
            l.check(t, "a", ip(&format!("2001:db8:1:{n:x}::1")), t0),
            Ok(())
        );
    }
    assert!(
        l.check(t, "a", ip("2001:db8:1:4::1"), t0).is_err(),
        "the /56 still caps"
    );
    let state = l.state.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(state.networks.capacity, MIN_CAPACITY);
}
