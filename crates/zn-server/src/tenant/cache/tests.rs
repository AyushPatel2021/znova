use std::sync::atomic::AtomicUsize;

use super::*;

fn runtime() -> tokio::runtime::Runtime {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() else {
        panic!("runtime");
    };
    rt
}

#[test]
fn the_cache_expires_hits_and_misses_separately() {
    let cache = TenantCache::new(Duration::from_secs(30));
    let t0 = Instant::now();
    assert!(cache.is_empty());
    cache.put("a", Some(TenantId(1)), t0);
    cache.put("b", None, t0);
    assert_eq!(cache.get("a", t0), Some(Some(TenantId(1))));
    assert_eq!(cache.get("b", t0), Some(None));
    assert_eq!(cache.get("c", t0), None);
    let later = t0 + Duration::from_secs(6);
    assert_eq!(cache.get("a", later), Some(Some(TenantId(1))));
    assert_eq!(cache.get("b", later), None, "misses live five seconds");
    assert_eq!(cache.len(), 1, "an expired entry found is dropped");
    assert_eq!(cache.get("a", t0 + Duration::from_secs(30)), None);
    assert!(cache.is_empty());
    let off = TenantCache::new(Duration::ZERO);
    off.put("a", Some(TenantId(1)), t0);
    assert_eq!(off.get("a", t0), None, "a zero TTL turns the cache off");
    assert!(off.is_empty());
    // A TTL below five seconds bounds the misses too.
    let short = TenantCache::new(Duration::from_secs(2));
    short.put("b", None, t0);
    assert_eq!(short.get("b", t0 + Duration::from_secs(2)), None);
}

#[test]
fn a_full_cache_evicts_one_entry_of_its_own_kind() {
    // One shard, so the bounds are exact: three known hosts and four unknown ones.
    let cache = TenantCache::bounded(Duration::from_secs(30), 3, 4, 1, MAX_NETWORKS);
    let t0 = Instant::now();
    for i in 0..3 {
        cache.put(&format!("k{i}"), Some(TenantId(i)), t0);
    }
    for i in 0..4 {
        cache.put(&format!("m{i}"), None, t0);
    }
    assert_eq!(cache.len(), 7);
    // A flood of unknown hosts evicts unknown hosts only, one at a time.
    for i in 4..40 {
        cache.put(&format!("m{i}"), None, t0);
        assert_eq!(cache.len(), 7);
    }
    for i in 0..3 {
        assert_eq!(cache.get(&format!("k{i}"), t0), Some(Some(TenantId(i))));
    }
    assert_eq!(cache.get("m39", t0), Some(None), "the newest miss is kept");
    let stats = cache.stats();
    assert_eq!(
        (stats.known, stats.unknown, stats.evicted_unknown),
        (3, 4, 36)
    );
    // Every known host was used since the hand passed: a full turn, then the first one goes.
    cache.put("k3", Some(TenantId(3)), t0);
    assert_eq!(cache.get("k0", t0), None);
    // A host used between new ones stays while the others make room.
    for i in 4..30 {
        assert_eq!(cache.get("k1", t0), Some(Some(TenantId(1))), "round {i}");
        cache.put(&format!("k{i}"), Some(TenantId(i)), t0);
    }
    assert_eq!(cache.get("k1", t0), Some(Some(TenantId(1))));
    assert_eq!(cache.stats().known, 3);
    assert_eq!(cache.stats().evicted_known, 27);
    // A refresh never evicts.
    cache.put("k1", Some(TenantId(1)), t0);
    assert_eq!(cache.stats().evicted_known, 27);
    // A host that becomes known (or unknown) is kept in one place only.
    cache.put("m39", Some(TenantId(8)), t0);
    assert_eq!(cache.get("m39", t0), Some(Some(TenantId(8))));
    assert_eq!(cache.stats().unknown, 3);
    cache.put("m39", None, t0);
    assert_eq!(cache.get("m39", t0), Some(None));
    assert_eq!((cache.stats().known, cache.stats().unknown), (2, 4));
}

#[test]
fn expired_entries_make_room_first() {
    let cache = TenantCache::bounded(Duration::from_secs(30), 2, 2, 1, MAX_NETWORKS);
    let t0 = Instant::now();
    let later = t0 + Duration::from_secs(20);
    cache.put("new", Some(TenantId(2)), later);
    cache.put("old", Some(TenantId(1)), t0);
    // Both were used since the hand passed and the hand is at `new`; `old` expired, so it goes.
    let after = t0 + Duration::from_secs(31);
    cache.put("next", Some(TenantId(3)), after);
    assert_eq!(cache.get("new", after), Some(Some(TenantId(2))));
    assert_eq!(cache.get("next", after), Some(Some(TenantId(3))));
    cache.put("m0", None, t0);
    cache.put("m1", None, after);
    cache.put("m2", None, after);
    assert_eq!(cache.get("m1", after), Some(None));
    assert_eq!(cache.get("m2", after), Some(None));
}

#[test]
fn hosts_spread_over_every_shard_and_each_keeps_its_share() {
    let cache = TenantCache::bounded(Duration::from_secs(30), 640, 64, SHARDS, MAX_NETWORKS);
    let t0 = Instant::now();
    for i in 0..10_000 {
        cache.put(&format!("h{i}.example"), Some(TenantId(i)), t0);
    }
    let per_shard: Vec<usize> = cache
        .shards
        .iter()
        .map(|s| s.lock().map_or(0, |s| s.hits.len()))
        .collect();
    assert!(per_shard.iter().all(|&n| n == 10), "{per_shard:?}");
    assert_eq!(cache.stats().known, 640);
}

#[test]
fn concurrent_requests_for_one_host_share_the_lookup() {
    let rt = runtime();
    let cache = TenantCache::new(Duration::from_secs(30));
    let calls = AtomicUsize::new(0);
    let lookup = async || -> Result<Option<TenantId>, ()> {
        calls.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        Ok(Some(TenantId(5)))
    };
    let (a, b, c) = rt.block_on(async {
        tokio::join!(
            cache.resolve("acme.example", None, lookup),
            cache.resolve("acme.example", None, lookup),
            cache.resolve("acme.example", None, lookup),
        )
    });
    assert_eq!(
        (a, b, c),
        (
            Ok(Some(TenantId(5))),
            Ok(Some(TenantId(5))),
            Ok(Some(TenantId(5)))
        )
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(cache.pending.lock().is_ok_and(|p| p.is_empty()));
    // A request cancelled mid-lookup still leaves the host's slot behind for nobody.
    let never = async || -> Result<Option<TenantId>, ()> { std::future::pending().await };
    rt.block_on(async {
        tokio::select! {
            biased;
            _ = cache.resolve("gamma.example", None, never) => {}
            () = tokio::task::yield_now() => {}
        }
    });
    assert!(cache.pending.lock().is_ok_and(|p| p.is_empty()));
    // Failures are not cached: the next request looks again.
    let failing = async || -> Result<Option<TenantId>, ()> { Err(()) };
    assert_eq!(
        rt.block_on(cache.resolve("beta.example", None, failing)),
        Err(Refused::Lookup(()))
    );
    assert_eq!(cache.get("beta.example", Instant::now()), None);
    assert!(cache.pending.lock().is_ok_and(|p| p.is_empty()));
    let stats = cache.stats();
    assert_eq!(
        (stats.found, stats.missing, stats.failed, stats.limited),
        (1, 0, 1, 0)
    );
}

#[test]
fn random_hosts_from_one_network_send_at_most_its_allowance() {
    let rt = runtime();
    let cache = TenantCache::new(Duration::from_secs(30));
    // Five a day: nothing refills while the test runs.
    cache.set_unknown_hosts(HostRate::new(5, Duration::from_hours(24)));
    let calls = AtomicUsize::new(0);
    let unknown = async || -> Result<Option<TenantId>, ()> {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    };
    let client = Some(IpAddr::from([192, 0, 2, 7]));
    let answers: Vec<_> = (0..100)
        .map(|i| rt.block_on(cache.resolve(&format!("r{i}.example"), client, unknown)))
        .collect();
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    assert!(answers.iter().take(5).all(|a| *a == Ok(None)));
    assert!(
        answers
            .iter()
            .skip(5)
            .all(|a| matches!(a, Err(Refused::Limited(w)) if *w > Duration::ZERO))
    );
    // A repeat of a cached unknown host costs nothing and is answered, even while limited.
    assert_eq!(
        rt.block_on(cache.resolve("r4.example", client, unknown)),
        Ok(None)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    // Known hosts give their token back: an unlimited number of them is looked up.
    let known = async || -> Result<Option<TenantId>, ()> { Ok(Some(TenantId(3))) };
    let other = Some(IpAddr::from([198, 51, 100, 7]));
    for i in 0..50 {
        let host = format!("k{i}.example");
        assert_eq!(
            rt.block_on(cache.resolve(&host, other, known)),
            Ok(Some(TenantId(3)))
        );
    }
    // The limited network does not hold up another one.
    assert_eq!(
        rt.block_on(cache.resolve("fresh.example", other, unknown)),
        Ok(None)
    );
    let stats = cache.stats();
    assert_eq!(
        (stats.found, stats.missing, stats.limited, stats.networks),
        (50, 6, 95, 4)
    );
}

#[test]
fn a_zero_ttl_keeps_nothing_but_still_limits() {
    let rt = runtime();
    let cache = TenantCache::new(Duration::ZERO);
    cache.set_unknown_hosts(HostRate::new(2, Duration::from_hours(24)));
    let unknown = async || -> Result<Option<TenantId>, ()> { Ok(None) };
    let answers: Vec<_> = (0..3)
        .map(|_| rt.block_on(cache.resolve("same.example", None, unknown)))
        .collect();
    assert_eq!(answers[..2], [Ok(None), Ok(None)]);
    assert!(matches!(answers[2], Err(Refused::Limited(_))));
    assert!(cache.is_empty());
}
