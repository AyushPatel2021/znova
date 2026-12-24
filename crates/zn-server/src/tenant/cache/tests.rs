use std::sync::atomic::AtomicUsize;

use super::*;

fn runtime() -> tokio::runtime::Runtime {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    else {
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
    assert_eq!(cache.len(), 1, "an expired unknown host found is dropped");
    let expired = t0 + Duration::from_secs(30);
    assert_eq!(cache.get("a", expired), None);
    assert_eq!(cache.peek("a", expired), Peek::Stale);
    assert_eq!(cache.len(), 1, "an expired known host stays, stale");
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
    let cache = TenantCache::bounded(Duration::from_secs(30), 3, 4, 1, DEFAULT_NETWORKS);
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
    let cache = TenantCache::bounded(Duration::from_secs(30), 2, 2, 1, DEFAULT_NETWORKS);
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
    let cache = TenantCache::bounded(Duration::from_secs(30), 640, 64, SHARDS, DEFAULT_NETWORKS);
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

/// A cache whose entries are stale a millisecond after they are put.
fn stale_soon() -> TenantCache {
    let cache = TenantCache::new(Duration::from_millis(1));
    // One a day: nothing refills while the test runs.
    cache.set_unknown_hosts(HostRate::new(1, Duration::from_hours(24)));
    cache
}

/// Waits until everything put before is past a millisecond's TTL (a lower bound only).
fn let_expire() {
    std::thread::sleep(Duration::from_millis(5));
}

#[test]
fn a_known_host_past_its_ttl_is_refreshed_without_a_token() {
    let rt = runtime();
    let cache = stale_soon();
    let client = Some(IpAddr::from([192, 0, 2, 9]));
    let calls = AtomicUsize::new(0);
    let known = async || -> Result<Option<TenantId>, ()> {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(TenantId(4)))
    };
    let unknown = async || -> Result<Option<TenantId>, ()> { Ok(None) };
    let acme = || rt.block_on(cache.resolve("acme.example", client, known));
    assert_eq!(acme(), Ok(Some(TenantId(4))));
    // The network spends its one lookup of an unknown host; the next host never seen is refused.
    assert_eq!(
        rt.block_on(cache.resolve("nobody.example", client, unknown)),
        Ok(None)
    );
    assert!(matches!(
        rt.block_on(cache.resolve("nobody-else.example", client, unknown)),
        Err(Refused::Limited(_))
    ));
    // The known host, now stale, is still looked up and served, again and again.
    for round in 0..3 {
        let_expire();
        assert_eq!(cache.peek("acme.example", Instant::now()), Peek::Stale);
        assert_eq!(acme(), Ok(Some(TenantId(4))), "round {round}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    let stats = cache.stats();
    assert_eq!((stats.found, stats.refreshed, stats.limited), (4, 3, 1));
}

#[test]
fn a_failed_refresh_answers_the_error_and_keeps_the_host_stale() {
    let rt = runtime();
    let cache = stale_soon();
    let client = Some(IpAddr::from([192, 0, 2, 10]));
    let known = async || -> Result<Option<TenantId>, ()> { Ok(Some(TenantId(4))) };
    let failing = async || -> Result<Option<TenantId>, ()> { Err(()) };
    let gone = async || -> Result<Option<TenantId>, ()> { Ok(None) };
    let unknown = async || -> Result<Option<TenantId>, ()> { Ok(None) };
    assert_eq!(
        rt.block_on(cache.resolve("acme.example", client, known)),
        Ok(Some(TenantId(4)))
    );
    // Drain the network so any lookup that took a token would be refused.
    assert_eq!(
        rt.block_on(cache.resolve("nobody.example", client, unknown)),
        Ok(None)
    );
    let_expire();
    // Not served past its TTL: the failure is the answer, and the host stays stale.
    assert_eq!(
        rt.block_on(cache.resolve("acme.example", client, failing)),
        Err(Refused::Lookup(()))
    );
    assert_eq!(cache.peek("acme.example", Instant::now()), Peek::Stale);
    // A host no longer served moves to the unknown hosts, and then needs a token like any other.
    assert_eq!(
        rt.block_on(cache.resolve("acme.example", client, gone)),
        Ok(None)
    );
    let_expire();
    assert_eq!(cache.peek("acme.example", Instant::now()), Peek::Absent);
    assert!(matches!(
        rt.block_on(cache.resolve("acme.example", client, known)),
        Err(Refused::Limited(_))
    ));
    let stats = cache.stats();
    assert_eq!(
        (stats.found, stats.missing, stats.failed, stats.refreshed),
        (1, 2, 1, 2)
    );
}

#[test]
fn a_leader_refused_for_its_network_lets_a_waiter_from_another_look_up() {
    let rt = runtime();
    let cache = TenantCache::new(Duration::from_secs(30));
    cache.set_unknown_hosts(HostRate::new(1, Duration::from_hours(24)));
    let drained = Some(IpAddr::from([192, 0, 2, 11]));
    let other = Some(IpAddr::from([198, 51, 100, 11]));
    let holder = Some(IpAddr::from([203, 0, 113, 11]));
    let unknown = async || -> Result<Option<TenantId>, ()> { Ok(None) };
    assert_eq!(
        rt.block_on(cache.resolve("spent.example", drained, unknown)),
        Ok(None)
    );
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let calls = AtomicUsize::new(0);
    // Holds the host's lock until it is cancelled, leaving no answer, so the waiters look again.
    let held = async || -> Result<Option<TenantId>, ()> { std::future::pending().await };
    let found = async || -> Result<Option<TenantId>, ()> {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(TenantId(6)))
    };
    let host = "shared.example";
    let (first, refused, served, ()) = rt.block_on(async {
        tokio::join!(
            async {
                tokio::select! {
                    answer = cache.resolve(host, holder, held) => Some(answer),
                    _ = released => None,
                }
            },
            // Queued behind the holder in this order (the lock is fair).
            cache.resolve(host, drained, found),
            cache.resolve(host, other, found),
            async {
                tokio::task::yield_now().await;
                let _ = release.send(());
            },
        )
    });
    assert_eq!(first, None, "cancelled");
    assert!(matches!(refused, Err(Refused::Limited(_))), "{refused:?}");
    assert_eq!(served, Ok(Some(TenantId(6))));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "only the other network looked up"
    );
    assert!(cache.pending.lock().is_ok_and(|p| p.is_empty()));
    let stats = cache.stats();
    assert_eq!((stats.found, stats.failed, stats.limited), (1, 0, 1));
}

#[test]
fn the_operator_bounds_hold_at_their_limit() {
    let cache = TenantCache::new(Duration::from_secs(30));
    let t0 = Instant::now();
    for i in 0..2_000 {
        cache.put(&format!("k{i}.example"), Some(TenantId(i)), t0);
        cache.put(&format!("m{i}.example"), None, t0);
    }
    assert_eq!((cache.stats().known, cache.stats().unknown), (2_000, 2_000));
    // The smallest bounds: 1,000 hosts of each kind over 64 shards, 16 per shard (rounded up).
    cache.set_bounds(HostBounds {
        known: MIN_KNOWN,
        unknown: MIN_UNKNOWN,
        networks: 1_024,
    });
    let per_shard = MIN_KNOWN.div_ceil(SHARDS);
    let most = u64::try_from(per_shard * SHARDS).unwrap_or(u64::MAX);
    let held = |cache: &TenantCache| {
        let s = cache.stats();
        (s.known, s.unknown)
    };
    let (known, unknown) = held(&cache);
    assert!(known <= most && unknown <= most, "{known} {unknown}");
    for i in 2_000..20_000 {
        cache.put(&format!("k{i}.example"), Some(TenantId(i)), t0);
        cache.put(&format!("m{i}.example"), None, t0);
    }
    for shard in &cache.shards {
        let shard = shard.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(
            (shard.hits.len(), shard.misses.len()),
            (per_shard, per_shard)
        );
    }
    // Only the first bounds count.
    cache.set_bounds(HostBounds::DEFAULT);
    cache.put("late.example", Some(TenantId(1)), t0);
    assert_eq!(held(&cache), (most, most));
}

/// `n` hosts of active tenants, sorted as the control table pages them.
fn served(n: i64) -> Vec<(String, TenantId)> {
    let mut hosts: Vec<_> = (0..n)
        .map(|i| (format!("h{i:06}.example"), TenantId(i)))
        .collect();
    hosts.sort_by(|a, b| a.0.cmp(&b.0));
    hosts
}

#[test]
fn warming_reads_the_served_hosts_page_by_page_up_to_the_room() {
    let rt = runtime();
    let hosts = served(2_500);
    let reads = AtomicUsize::new(0);
    let page = async |after: &str, limit: u32| -> Result<Vec<(String, TenantId)>, ()> {
        reads.fetch_add(1, Ordering::SeqCst);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(hosts
            .iter()
            .filter(|(h, _)| h.as_str() > after)
            .take(limit)
            .cloned()
            .collect())
    };
    // Room for every host: three pages of a thousand, the last one short.
    let cache = TenantCache::new(Duration::from_secs(30));
    assert_eq!(
        rt.block_on(cache.warm(Duration::from_secs(60), page)),
        Warmed {
            hosts: 2_500,
            pages: 3,
            end: WarmEnd::Done,
            skipped: 0,
        }
    );
    assert_eq!(reads.swap(0, Ordering::SeqCst), 3);
    assert_eq!(cache.stats().known, 2_500);
    assert_eq!(
        cache.get("h002499.example", Instant::now()),
        Some(Some(TenantId(2_499)))
    );
    // A full last page costs one more read to see that nothing follows.
    let exact = served(2_000);
    let exact_page = async |after: &str, limit: u32| -> Result<Vec<(String, TenantId)>, ()> {
        reads.fetch_add(1, Ordering::SeqCst);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(exact
            .iter()
            .filter(|(h, _)| h.as_str() > after)
            .take(limit)
            .cloned()
            .collect())
    };
    let cache = TenantCache::new(Duration::from_secs(30));
    assert_eq!(
        rt.block_on(cache.warm(Duration::from_secs(60), exact_page)),
        Warmed {
            hosts: 2_000,
            pages: 3,
            end: WarmEnd::Done,
            skipped: 0,
        }
    );
    assert_eq!(reads.swap(0, Ordering::SeqCst), 3);
    // The room for known hosts bounds the reading: the smallest room, exactly, in one page (one
    // shard, so the room is not split).
    let cache = TenantCache::bounded(
        Duration::from_secs(30),
        DEFAULT_KNOWN,
        DEFAULT_UNKNOWN,
        1,
        DEFAULT_NETWORKS,
    );
    cache.set_bounds(HostBounds {
        known: MIN_KNOWN,
        ..HostBounds::DEFAULT
    });
    assert_eq!(
        rt.block_on(cache.warm(Duration::from_secs(60), page)),
        Warmed {
            hosts: MIN_KNOWN,
            pages: 1,
            end: WarmEnd::Done,
            skipped: 0,
        }
    );
    assert_eq!(reads.swap(0, Ordering::SeqCst), 1);
    // A zero TTL keeps nothing, so nothing is read.
    let off = TenantCache::new(Duration::ZERO);
    assert_eq!(
        rt.block_on(off.warm(Duration::from_secs(60), page)),
        Warmed {
            hosts: 0,
            pages: 0,
            end: WarmEnd::Off,
            skipped: 0,
        }
    );
    // So does a zero warm-up time (`ZN_TENANT_CACHE_WARM_MS=0`).
    let cache = TenantCache::new(Duration::from_secs(30));
    assert_eq!(
        rt.block_on(cache.warm(Duration::ZERO, page)),
        Warmed {
            hosts: 0,
            pages: 0,
            end: WarmEnd::Off,
            skipped: 0,
        }
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[test]
fn a_failed_page_keeps_the_hosts_before_it() {
    let rt = runtime();
    let hosts = served(1_500);
    let page = async |after: &str, limit: u32| -> Result<Vec<(String, TenantId)>, &'static str> {
        if !after.is_empty() {
            return Err("connection lost");
        }
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(hosts.iter().take(limit).cloned().collect())
    };
    let cache = TenantCache::new(Duration::from_secs(30));
    let added = usize::try_from(WARM_PAGE).unwrap_or(usize::MAX);
    assert_eq!(
        rt.block_on(cache.warm(Duration::from_secs(60), page)),
        Warmed {
            hosts: added,
            pages: 1,
            end: WarmEnd::Failed("connection lost"),
            skipped: 0,
        }
    );
    assert_eq!(cache.stats().known, u64::from(WARM_PAGE));
}

#[test]
fn warming_stops_at_its_deadline_and_keeps_the_pages_read() {
    let rt = runtime();
    let hosts = served(1_500);
    // The second page never answers: only the deadline ends the warm-up.
    let page = async |after: &str, limit: u32| -> Result<Vec<(String, TenantId)>, ()> {
        if !after.is_empty() {
            return std::future::pending().await;
        }
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(hosts.iter().take(limit).cloned().collect())
    };
    let cache = TenantCache::new(Duration::from_secs(30));
    let added = usize::try_from(WARM_PAGE).unwrap_or(usize::MAX);
    assert_eq!(
        rt.block_on(cache.warm(Duration::from_millis(1), page)),
        Warmed {
            hosts: added,
            pages: 1,
            end: WarmEnd::Deadline,
            skipped: 0,
        }
    );
    assert_eq!(cache.stats().known, u64::from(WARM_PAGE));
}

#[test]
fn warming_counts_only_the_hosts_it_adds() {
    let rt = runtime();
    // 64 shards of 16 (the room of 1,000 split, rounded up, so 1,024 in all) and 5,000 hosts
    // served: shards fill unevenly, so hosts of a full shard are skipped well before the room is.
    let cache = TenantCache::bounded(
        Duration::from_secs(30),
        MIN_KNOWN,
        MIN_UNKNOWN,
        SHARDS,
        DEFAULT_NETWORKS,
    );
    cache.set_bounds(HostBounds {
        known: MIN_KNOWN,
        ..HostBounds::DEFAULT
    });
    let hosts = served(5_000);
    // What warming must do, worked out from the cache's own shard choice: a host is added while
    // its shard has room and the room is not full, else skipped.
    let per_shard = MIN_KNOWN.div_ceil(SHARDS);
    let mut held = [0_usize; SHARDS];
    let (mut added, mut skipped) = (0, 0);
    for (host, _) in &hosts {
        if added == MIN_KNOWN {
            break;
        }
        let shard =
            usize::try_from(cache.hasher.hash_one(host.as_str()) % cache.shard_count).unwrap_or(0);
        if held[shard] < per_shard {
            held[shard] += 1;
            added += 1;
        } else {
            skipped += 1;
        }
    }
    assert!(skipped > 0, "the input reaches a full shard");
    let page = async |after: &str, limit: u32| -> Result<Vec<(String, TenantId)>, ()> {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(hosts
            .iter()
            .filter(|(h, _)| h.as_str() > after)
            .take(limit)
            .cloned()
            .collect())
    };
    let warmed = rt.block_on(cache.warm(Duration::from_secs(60), page));
    assert_eq!(
        (warmed.hosts, warmed.skipped, warmed.end),
        (added, skipped, WarmEnd::Done)
    );
    assert!(warmed.skipped > 0, "the full-shard skip ran");
    assert!(warmed.hosts <= MIN_KNOWN);
    let stats = cache.stats();
    assert_eq!(u64::try_from(warmed.hosts).ok(), Some(stats.known));
    assert_eq!(stats.evicted_known, 0, "warming never evicts");
}

/// N requests for `host` at once from `client`, each with its own copy of `lookup`.
fn at_once<F>(
    rt: &tokio::runtime::Runtime,
    cache: &TenantCache,
    host: &str,
    lookup: F,
) -> [Result<Option<TenantId>, Refused<&'static str>>; 5]
where
    F: AsyncFnOnce() -> Result<Option<TenantId>, &'static str> + Copy,
{
    let client = Some(IpAddr::from([192, 0, 2, 12]));
    rt.block_on(async {
        let (one, two, three, four, five) = tokio::join!(
            cache.resolve(host, client, lookup),
            cache.resolve(host, client, lookup),
            cache.resolve(host, client, lookup),
            cache.resolve(host, client, lookup),
            cache.resolve(host, client, lookup),
        );
        [one, two, three, four, five]
    })
}

#[test]
fn requests_queued_behind_a_refresh_take_its_answer_success_or_failure() {
    let rt = runtime();
    let cache = TenantCache::new(Duration::from_secs(3600));
    cache.set_unknown_hosts(HostRate::new(1, Duration::from_hours(24)));
    cache.put("acme.example", Some(TenantId(4)), Instant::now());
    assert!(cache.expire("acme.example"));
    let calls = AtomicUsize::new(0);
    // Each lookup yields once, so every other request queues behind it.
    let failing = async || -> Result<Option<TenantId>, &'static str> {
        calls.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        Err("control down")
    };
    let answers = at_once(&rt, &cache, "acme.example", failing);
    assert!(
        answers
            .iter()
            .all(|a| *a == Err(Refused::Lookup("control down"))),
        "{answers:?}"
    );
    assert_eq!(
        calls.swap(0, Ordering::SeqCst),
        1,
        "one statement for five requests"
    );
    assert_eq!(cache.peek("acme.example", Instant::now()), Peek::Stale);
    assert!(cache.pending.lock().is_ok_and(|p| p.is_empty()));
    let found = async || -> Result<Option<TenantId>, &'static str> {
        calls.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        Ok(Some(TenantId(4)))
    };
    let answers = at_once(&rt, &cache, "acme.example", found);
    assert!(
        answers.iter().all(|a| *a == Ok(Some(TenantId(4)))),
        "{answers:?}"
    );
    assert_eq!(calls.swap(0, Ordering::SeqCst), 1);
    // The same for a host never seen, also with a zero TTL that keeps nothing: one token, one
    // lookup for all five.
    let off = TenantCache::new(Duration::ZERO);
    off.set_unknown_hosts(HostRate::new(1, Duration::from_hours(24)));
    let answers = at_once(&rt, &off, "new.example", found);
    assert!(
        answers.iter().all(|a| *a == Ok(Some(TenantId(4)))),
        "{answers:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let stats = cache.stats();
    assert_eq!(
        (stats.found, stats.failed, stats.refreshed, stats.limited),
        (1, 1, 2, 0)
    );
}

#[test]
fn an_answer_goes_only_to_the_requests_queued_before_it() {
    let rt = runtime();
    let calls = AtomicUsize::new(0);
    let failing = async || -> Result<Option<TenantId>, &'static str> {
        calls.fetch_add(1, Ordering::SeqCst);
        Err("control down")
    };
    let found = async || -> Result<Option<TenantId>, &'static str> {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(TenantId(4)))
    };
    // A failure is never cached, whatever the TTL, and with a zero TTL neither is a success: each
    // request that comes after an answer looks up again, even while another request's share keeps
    // the host's slot alive (as overlapping arrivals do).
    let runs: [(Duration, bool); 3] = [
        (Duration::from_secs(3600), false),
        (Duration::ZERO, false),
        (Duration::ZERO, true),
    ];
    for (ttl, succeeds) in runs {
        let cache = TenantCache::new(ttl);
        cache.set_unknown_hosts(HostRate::new(10, Duration::from_hours(24)));
        let share = Slot::take(&cache.pending, "acme.example");
        let answers = [0, 1].map(|_| {
            if succeeds {
                rt.block_on(cache.resolve("acme.example", None, found))
            } else {
                rt.block_on(cache.resolve("acme.example", None, failing))
            }
        });
        let want = if succeeds {
            Ok(Some(TenantId(4)))
        } else {
            Err(Refused::Lookup("control down"))
        };
        assert!(answers.iter().all(|a| *a == want), "{answers:?}");
        assert_eq!(
            calls.swap(0, Ordering::SeqCst),
            2,
            "a later request sends its own lookup ({ttl:?}, {succeeds})"
        );
        drop(share);
        assert!(cache.pending.lock().is_ok_and(|p| p.is_empty()));
    }
}

// ── Host changes (decisions 7.1 "Host changes") ──

#[test]
fn expiring_changed_hosts_makes_known_ones_stale_and_forgets_unknown_ones() {
    let cache = TenantCache::new(Duration::from_secs(3600));
    let t0 = Instant::now();
    cache.put("acme.example", Some(TenantId(1)), t0);
    cache.put("beta.example", Some(TenantId(2)), t0);
    cache.put("gone.example", None, t0);
    let named = ["acme.example", "gone.example", "never.example"];
    assert_eq!(cache.expire_hosts(named), 2, "two of them were cached");
    assert_eq!(
        cache.peek("acme.example", t0),
        Peek::Stale,
        "refreshed without a token"
    );
    assert_eq!(
        cache.peek("gone.example", t0),
        Peek::Absent,
        "looked up again"
    );
    assert_eq!(
        cache.get("beta.example", t0),
        Some(Some(TenantId(2))),
        "not named"
    );
    assert!(cache.expire("beta.example"));
    assert!(!cache.expire("never.example"));
    cache.put("gone.example", None, t0);
    assert!(!cache.expire("gone.example"), "one host: known hosts only");
    assert_eq!(cache.peek("gone.example", t0), Peek::Fresh(None));
    // Everything at once, for a read with no mark: every known host stale, every unknown one gone.
    cache.put("acme.example", Some(TenantId(1)), t0);
    cache.put("gone.example", None, t0);
    assert_eq!(cache.expire_all(), 3);
    assert_eq!(cache.peek("acme.example", t0), Peek::Stale);
    assert_eq!(cache.peek("beta.example", t0), Peek::Stale);
    assert_eq!(cache.peek("gone.example", t0), Peek::Absent);
    assert_eq!(cache.stats().known, 2, "the known hosts stay, stale");
    assert_eq!(cache.stats().unknown, 0);
    assert_eq!(cache.ttl(), Duration::from_secs(3600));
}

#[test]
fn a_lookup_sent_before_an_expiry_and_stored_after_it_keeps_no_fresh_answer() {
    let rt = runtime();
    let cache = TenantCache::new(Duration::from_secs(3600));
    cache.set_unknown_hosts(HostRate::new(10, Duration::from_hours(24)));
    // The lookup read the tenant before a suspend committed; the refresh expired the host while
    // the answer was on its way: it is served to this request, but kept stale, never fresh.
    let read_before = async || -> Result<Option<TenantId>, ()> {
        cache.expire_hosts(["acme.example"]);
        Ok(Some(TenantId(4)))
    };
    let answer = rt.block_on(cache.resolve("acme.example", None, read_before));
    assert_eq!(answer, Ok(Some(TenantId(4))));
    assert_eq!(cache.peek("acme.example", Instant::now()), Peek::Stale);
    // An unknown host answered across an expiry is not kept at all (a tenant made active again).
    let missing_before = async || -> Result<Option<TenantId>, ()> {
        cache.expire_hosts(["other.example"]);
        Ok(None)
    };
    let answer = rt.block_on(cache.resolve("new.example", None, missing_before));
    assert_eq!(answer, Ok(None));
    assert_eq!(cache.peek("new.example", Instant::now()), Peek::Absent);
    // Without an expiry in between, answers are kept fresh as before.
    let found = async || -> Result<Option<TenantId>, ()> { Ok(Some(TenantId(5))) };
    let missing = async || -> Result<Option<TenantId>, ()> { Ok(None) };
    assert_eq!(
        rt.block_on(cache.resolve("acme.example", None, found)),
        Ok(Some(TenantId(5)))
    );
    assert_eq!(
        cache.peek("acme.example", Instant::now()),
        Peek::Fresh(Some(TenantId(5)))
    );
    assert_eq!(
        rt.block_on(cache.resolve("new.example", None, missing)),
        Ok(None)
    );
    assert_eq!(cache.peek("new.example", Instant::now()), Peek::Fresh(None));
}

#[test]
fn the_host_is_cached_before_the_turn_is_released() {
    let cache = TenantCache::new(Duration::from_secs(30));
    let (asked, waiting) = std::sync::mpsc::channel();
    let (answer, answered) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let cache = &cache;
        let resolving = scope.spawn(move || {
            runtime().block_on(cache.resolve("a", None, async move || {
                let _ = asked.send(());
                let _ = answered.recv();
                Ok::<_, ()>(Some(TenantId(1)))
            }))
        });
        assert!(waiting.recv().is_ok());
        let turn = {
            let pending = cache.pending.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(turn) = pending.get("a") else {
                panic!("no turn");
            };
            Arc::clone(turn)
        };
        // Holds the host's shard, so storing the answer waits.
        let shard = cache.shard("a");
        assert!(answer.send(()).is_ok());
        // Time for the lookup to reach the store; a correct cache holds the turn however long.
        std::thread::sleep(Duration::from_millis(200));
        assert!(turn.answer.try_lock().is_err(), "released before the store");
        drop(shard);
        assert!(matches!(resolving.join(), Ok(Ok(Some(TenantId(1))))));
    });
}
