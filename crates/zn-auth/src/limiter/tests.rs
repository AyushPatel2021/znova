use std::net::Ipv4Addr;

use super::*;

const MINUTE: Duration = Duration::from_mins(1);

fn rate(burst: u32) -> Rate {
    Rate { burst, per: MINUTE }
}

#[test]
fn a_bucket_allows_its_burst_then_refills_evenly() {
    let mut b = Buckets::new(rate(3), 10);
    let t0 = Instant::now();
    for _ in 0..3 {
        assert_eq!(b.take(&1, t0), Ok(()));
    }
    let wait = b.take(&1, t0).expect_err("empty");
    assert!((19..=20).contains(&wait.as_secs()), "{wait:?}");
    // One token every 20 s.
    assert!(b.take(&1, t0 + Duration::from_secs(19)).is_err());
    assert_eq!(b.take(&1, t0 + Duration::from_secs(20)), Ok(()));
    // Other keys are independent.
    assert_eq!(b.take(&2, t0), Ok(()));
    // Never more than the burst, however long it waited.
    let later = t0 + Duration::from_hours(1);
    for _ in 0..3 {
        assert_eq!(b.take(&1, later), Ok(()));
    }
    assert!(b.take(&1, later).is_err());
}

#[test]
fn a_full_map_drops_refilled_buckets_then_fails_closed() {
    let mut b = Buckets::new(rate(2), 2);
    let t0 = Instant::now();
    assert_eq!(b.take(&1, t0), Ok(()));
    assert_eq!(b.take(&2, t0), Ok(()));
    // Full, nothing refilled yet: a new key is refused, known keys still work.
    assert!(b.take(&3, t0).is_err());
    assert_eq!(b.take(&1, t0), Ok(()));
    // After a full refill period the old buckets are dropped and the new key fits.
    let later = t0 + MINUTE;
    assert_eq!(b.take(&3, later), Ok(()));
    assert_eq!(b.map.len(), 1);
}

#[test]
fn a_full_map_is_pruned_at_most_once_a_second() {
    let mut b = Buckets::new(rate(1), 1);
    let t0 = Instant::now();
    assert_eq!(b.take(&1, t0), Ok(()));
    // Pruned (nothing to drop) and refused.
    assert!(b.take(&2, t0).is_err());
    assert_eq!(b.last_prune, Some(t0));
    // Key 1 has refilled after a minute, but the next prune waits for the second to pass.
    let refilled = t0 + MINUTE;
    b.last_prune = Some(t0 + Duration::from_millis(59_500));
    assert!(b.take(&2, refilled).is_err(), "no prune within the second");
    assert_eq!(b.map.len(), 1);
    assert_eq!(b.take(&2, refilled + Duration::from_millis(600)), Ok(()));
    assert_eq!(b.map.len(), 1);
}

#[test]
fn degenerate_rates() {
    let t0 = Instant::now();
    let mut none = Buckets::new(rate(0), 10);
    assert_eq!(none.take(&1, t0), Err(MINUTE));
    let mut instant = Buckets::new(
        Rate {
            burst: 1,
            per: Duration::ZERO,
        },
        10,
    );
    assert_eq!(instant.take(&1, t0), Ok(()));
    assert_eq!(instant.take(&1, t0), Ok(()), "refills immediately");
    let mut zero_capacity = Buckets::new(rate(1), 0);
    assert!(zero_capacity.take(&1, t0).is_err());
}

#[test]
fn the_limiter_keys_logins_by_network() {
    let l = Limiter::new(rate(2), rate(3), 100);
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
    // The first network used its three attempts (the refused one counted): any login is refused.
    assert!(l.check(t, "b", ip, t0).is_err());
}

#[test]
fn ipv6_addresses_of_one_64_share_buckets() {
    let limiter = Limiter::new(rate(1), rate(10), 100);
    let t0 = Instant::now();
    let host: IpAddr = "2001:db8:1:2::1".parse().expect("valid");
    let neighbour: IpAddr = "2001:db8:1:2::ffff".parse().expect("valid");
    let elsewhere: IpAddr = "2001:db8:1:3::1".parse().expect("valid");
    let tenant = TenantId(1);
    assert_eq!(limiter.check(tenant, "a", host, t0), Ok(()));
    assert!(
        limiter.check(tenant, "a", neighbour, t0).is_err(),
        "same /64"
    );
    assert_eq!(
        limiter.check(tenant, "a", elsewhere, t0),
        Ok(()),
        "another /64"
    );
}
