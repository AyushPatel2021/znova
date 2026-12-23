use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::*;

/// Never due a touch in these tests unless one asks.
const NO_TOUCH: Micros = Micros::MAX;

/// Bounds with no unknown tokens stored, for the tests of principals; [`Bounds`] fields of the
/// principals are set by each test.
const NO_UNKNOWN: Bounds = Bounds {
    ttl: 0,
    capacity: 0,
    bytes: 0,
    tenant_bytes: 0,
    tenant_capacity: 0,
    unknown: MarkBounds::OFF,
    live: MarkBounds::OFF,
};

fn session(user: i64, expires_at: Micros) -> Session {
    Session {
        id: user,
        user,
        created_at: 0,
        last_seen: 0,
        expires_at,
        breached: false,
    }
}

fn plain(tenant: i64, user: i64) -> Principal {
    Principal {
        tenant: TenantId(tenant),
        user,
        roles: vec![],
        company: 1,
        companies: vec![1],
        tz: crate::UTC.to_owned(),
    }
}

fn principal(tenant: i64, user: i64) -> Signed<()> {
    Signed::new(plain(tenant, user), ())
}

/// Every token in these tests has one length, so every plain entry costs the same.
fn one() -> usize {
    entry_bytes::<()>("a", &plain(1, 1))
}

fn bounds(ttl: Micros, capacity: usize) -> Bounds {
    Bounds {
        ttl,
        capacity,
        bytes: usize::MAX,
        tenant_bytes: usize::MAX,
        tenant_capacity: usize::MAX,
        ..NO_UNKNOWN
    }
}

fn cache(ttl: Micros, capacity: usize) -> Cache<()> {
    Cache::new(bounds(ttl, capacity))
}

/// What a lookup serves from memory at `now`, with touches due every `touch_every`.
fn served(
    c: &Cache<()>,
    tenant: i64,
    sha: &str,
    now: Micros,
    touch_every: Micros,
) -> Option<Signed<()>> {
    match c.look(TenantId(tenant), sha, now, touch_every) {
        Look::Hit(s) => Some(s),
        Look::Refresh { .. } | Look::Unknown => None,
    }
}

fn hit(c: &Cache<()>, tenant: i64, sha: &str, now: Micros) -> Option<i64> {
    served(c, tenant, sha, now, NO_TOUCH).map(|s| s.principal.user)
}

/// Stores a plain entry for `user` of `tenant` under `sha` at `now`, with a fresh generation.
fn put(c: &Cache<()>, tenant: i64, sha: &str, user: i64, now: Micros) {
    c.put(
        TenantId(tenant),
        sha,
        (session(user, 1_000_000_000), principal(tenant, user)),
        c.generation(),
        now,
    );
}

#[test]
fn an_entry_lives_until_the_ttl_or_the_session_expiry() {
    let c = cache(10, 8);
    c.put(
        TenantId(1),
        "a",
        (session(7, 1_000), principal(1, 7)),
        c.generation(),
        100,
    );
    assert_eq!(hit(&c, 1, "a", 100), Some(7));
    assert_eq!(hit(&c, 1, "a", 109), Some(7));
    assert_eq!(hit(&c, 1, "a", 110), None, "the ttl ended");
    assert_eq!(
        c.stats().entries,
        0,
        "an expired entry is dropped when found"
    );
    // The session's own expiry comes first.
    c.put(
        TenantId(1),
        "b",
        (session(7, 105), principal(1, 7)),
        c.generation(),
        100,
    );
    assert_eq!(hit(&c, 1, "b", 104), Some(7));
    assert_eq!(hit(&c, 1, "b", 105), None);
    // Another tenant's token is another entry.
    put(&c, 1, "a", 7, 100);
    assert_eq!(hit(&c, 2, "a", 100), None);
}

#[test]
fn a_session_due_a_touch_is_not_served() {
    let c = cache(1_000, 8);
    put(&c, 1, "a", 7, 0);
    let get = |now| served(&c, 1, "a", now, 50).map(|s| s.principal.user);
    assert_eq!(get(49), Some(7));
    assert_eq!(get(50), None, "due a touch: read again");
    assert_eq!(
        c.stats().entries,
        1,
        "the entry waits for the put after the read"
    );
}

#[test]
fn a_zero_ttl_stores_nothing() {
    let c = cache(0, 8);
    put(&c, 1, "a", 7, 100);
    assert_eq!(hit(&c, 1, "a", 100), None);
    assert_eq!(c.stats().entries, 0);
}

#[test]
fn forgetting_drops_by_token_user_or_tenant() {
    let c = cache(10, 8);
    put(&c, 1, "a", 7, 0);
    put(&c, 1, "b", 7, 0);
    put(&c, 1, "c", 8, 0);
    put(&c, 2, "d", 7, 0);
    c.forget_token(TenantId(1), "a", 0);
    assert_eq!((hit(&c, 1, "a", 0), hit(&c, 1, "b", 0)), (None, Some(7)));
    c.forget_user(TenantId(1), 7, 0);
    assert_eq!(
        (hit(&c, 1, "b", 0), hit(&c, 1, "c", 0), hit(&c, 2, "d", 0)),
        (None, Some(8), Some(7))
    );
    c.forget_tenant(TenantId(1), 0);
    assert_eq!((hit(&c, 1, "c", 0), hit(&c, 2, "d", 0)), (None, Some(7)));
    let stats = c.stats();
    assert_eq!((stats.entries, stats.bytes), (1, one()), "{stats:?}");
}

#[test]
fn a_read_racing_a_forget_of_its_tenant_is_not_stored() {
    let c = cache(10, 8);
    let seen = c.generation();
    c.forget_user(TenantId(1), 7, 0);
    let entry = (session(7, 1_000), principal(1, 7));
    c.put(TenantId(1), "a", entry.clone(), seen, 0);
    assert_eq!(hit(&c, 1, "a", 0), None);
    assert_eq!(c.stats().discarded, 1);
    c.put(TenantId(1), "a", entry, c.generation(), 0);
    assert_eq!(hit(&c, 1, "a", 0), Some(7));
}

#[test]
fn a_forget_in_one_tenant_never_discards_another_tenants_put() {
    let c = cache(10, 8);
    // Tenant 2 has a shard already; tenant 3 has none yet (its first sign-in).
    put(&c, 2, "z", 9, 0);
    let seen = c.generation();
    c.forget_tenant(TenantId(1), 0);
    c.forget_user(TenantId(1), 7, 0);
    c.forget_token(TenantId(1), "a", 0);
    for (tenant, sha) in [(2, "b"), (3, "c")] {
        c.put(
            TenantId(tenant),
            sha,
            (session(7, 1_000), principal(tenant, 7)),
            seen,
            0,
        );
        assert_eq!(hit(&c, tenant, sha, 0), Some(7), "tenant {tenant}");
    }
    // The tenant that forgot refuses the racing put, even with no entry before.
    c.put(
        TenantId(1),
        "d",
        (session(7, 1_000), principal(1, 7)),
        seen,
        0,
    );
    assert_eq!(hit(&c, 1, "d", 0), None);
}

#[test]
fn a_forget_of_a_tenant_without_entries_still_refuses_its_racing_put() {
    let c = cache(10, 8);
    let seen = c.generation();
    c.forget_tenant(TenantId(4), 0);
    c.put(
        TenantId(4),
        "a",
        (session(7, 1_000), principal(4, 7)),
        seen,
        0,
    );
    assert_eq!(hit(&c, 4, "a", 0), None);
}

#[test]
fn an_empty_shard_is_reclaimed_and_old_puts_stay_refused() {
    let c = Cache::new(Bounds {
        ttl: 10,
        capacity: 1,
        bytes: usize::MAX,
        tenant_bytes: usize::MAX,
        tenant_capacity: usize::MAX,
        ..NO_UNKNOWN
    });
    let seen = c.generation();
    c.forget_tenant(TenantId(1), 0);
    put(&c, 2, "b", 8, 0);
    assert_eq!(c.stats().shards, 2);
    // Full: the put of tenant 3 prunes; tenant 2's entry has expired, tenant 1's shard is old.
    put(&c, 3, "c", 9, RECLAIM_AFTER);
    assert_eq!(hit(&c, 3, "c", RECLAIM_AFTER), Some(9));
    assert_eq!(c.stats().shards, 1, "tenants 1 and 2 reclaimed, 3 made");
    // A put that began before tenant 1's forget is still refused by a new shard.
    c.put(
        TenantId(1),
        "a",
        (session(7, RECLAIM_AFTER * 2), principal(1, 7)),
        seen,
        RECLAIM_AFTER,
    );
    assert_eq!(hit(&c, 1, "a", RECLAIM_AFTER), None);
}

#[test]
fn a_full_cache_prunes_then_evicts_only_within_the_tenant() {
    const P: Micros = PRUNE_EVERY;
    let c = cache(2 * P, 2);
    let entry = |tenant, user| (session(user, 10 * P), principal(tenant, user));
    c.put(TenantId(1), "a", entry(1, 1), c.generation(), 0);
    c.put(TenantId(2), "b", entry(2, 2), c.generation(), 0);
    // Full of live entries: a tenant with none there is refused, never evicting another's.
    c.put(TenantId(3), "c", entry(3, 3), c.generation(), 5);
    assert_eq!(hit(&c, 3, "c", 5), None);
    assert_eq!((hit(&c, 1, "a", 5), hit(&c, 2, "b", 5)), (Some(1), Some(2)));
    // A tenant with an entry makes room by evicting its own.
    c.put(TenantId(1), "d", entry(1, 4), c.generation(), 6);
    assert_eq!((hit(&c, 1, "d", 6), hit(&c, 1, "a", 6)), (Some(4), None));
    assert_eq!(hit(&c, 2, "b", 6), Some(2));
    // An existing key is replaced in place.
    c.put(TenantId(2), "b", entry(2, 2), c.generation(), P);
    assert_eq!(c.stats().entries, 2);
    // Once "d" expired, and a second after the last prune, it makes room for tenant 3.
    c.put(TenantId(3), "c", entry(3, 3), c.generation(), 2 * P + 7);
    assert_eq!(
        (hit(&c, 3, "c", 2 * P + 7), hit(&c, 2, "b", 2 * P + 7)),
        (Some(3), Some(2))
    );
    let stats = c.stats();
    assert_eq!(
        (stats.entries, stats.refused, stats.evicted),
        (2, 1, 1),
        "{stats:?}"
    );
}

#[test]
fn a_full_cache_prunes_at_most_once_a_second() {
    let c = cache(10, 1);
    let entry = |user| (session(user, 10 * PRUNE_EVERY), principal(1, user));
    c.put(TenantId(1), "a", entry(1), c.generation(), 0);
    // Full and live: pruned at 5, nothing to drop, tenant 2 refused.
    c.put(TenantId(2), "b", entry(2), c.generation(), 5);
    assert_eq!(hit(&c, 2, "b", 5), None);
    // "a" has expired by 20, but the last prune was under a second ago: still refused.
    c.put(TenantId(2), "b", entry(2), c.generation(), 20);
    assert_eq!(c.stats().entries, 1);
    assert_eq!(hit(&c, 2, "b", 20), None);
    // A second later the prune runs again and makes room.
    c.put(TenantId(2), "c", entry(3), c.generation(), 5 + PRUNE_EVERY);
    assert_eq!(hit(&c, 2, "c", 5 + PRUNE_EVERY), Some(3));
}

#[test]
fn a_tenant_at_its_byte_budget_evicts_its_own_least_recently_used() {
    let c = Cache::new(Bounds {
        ttl: 1_000,
        capacity: 100,
        bytes: usize::MAX,
        tenant_bytes: 3 * one(),
        tenant_capacity: usize::MAX,
        ..NO_UNKNOWN
    });
    // At the limit: three entries fit.
    for (sha, user) in [("a", 1), ("b", 2), ("c", 3)] {
        put(&c, 1, sha, user, 0);
    }
    assert_eq!(c.stats().entries, 3);
    // "a" is used, so "b" is now the least recently used.
    assert_eq!(hit(&c, 1, "a", 1), Some(1));
    // One above: "b" goes, nothing of tenant 2 is touched.
    put(&c, 2, "x", 9, 1);
    put(&c, 1, "d", 4, 2);
    assert_eq!(
        [
            hit(&c, 1, "a", 3),
            hit(&c, 1, "b", 3),
            hit(&c, 1, "c", 3),
            hit(&c, 1, "d", 3),
            hit(&c, 2, "x", 3)
        ],
        [Some(1), None, Some(3), Some(4), Some(9)]
    );
    let stats = c.stats();
    assert_eq!((stats.entries, stats.bytes), (4, 4 * one()));
    assert_eq!(stats.evicted, 1);
}

#[test]
fn insertion_stops_at_the_global_byte_budget() {
    let c = Cache::new(Bounds {
        ttl: 1_000,
        capacity: 100,
        bytes: 2 * one(),
        tenant_bytes: usize::MAX,
        tenant_capacity: usize::MAX,
        ..NO_UNKNOWN
    });
    // At the limit: two entries of two tenants.
    put(&c, 1, "a", 1, 0);
    put(&c, 2, "b", 2, 0);
    assert_eq!(c.stats().bytes, 2 * one());
    // One above: tenant 3 has nothing to evict and is refused; the others stay.
    put(&c, 3, "c", 3, 0);
    assert_eq!(hit(&c, 3, "c", 0), None);
    assert_eq!((hit(&c, 1, "a", 0), hit(&c, 2, "b", 0)), (Some(1), Some(2)));
    assert_eq!(c.stats().bytes, 2 * one());
}

#[test]
fn many_companies_are_counted_and_never_refuse_the_principal() {
    let c = Cache::new(Bounds {
        ttl: 1_000,
        capacity: 100,
        bytes: usize::MAX,
        tenant_bytes: 32 * 1024,
        tenant_capacity: usize::MAX,
        ..NO_UNKNOWN
    });
    let mut big = plain(1, 7);
    big.companies = (1..=5_001).collect();
    let size = entry_bytes::<()>("a", &big);
    let big = Signed::new(big, ());
    assert!(size > 5_001 * 8, "{size}");
    // Above the tenant's budget on its own: not stored, counted as refused, nothing evicted.
    put(&c, 1, "small", 8, 0);
    c.put(
        TenantId(1),
        "a",
        (session(7, 1_000), big.clone()),
        c.generation(),
        0,
    );
    assert_eq!(hit(&c, 1, "a", 0), None);
    assert_eq!(hit(&c, 1, "small", 0), Some(8));
    assert_eq!(c.stats().refused, 1);
    // Within a budget that holds it, it is stored and counted at its size.
    let roomy = Cache::new(bounds(1_000, 100));
    roomy.put(
        TenantId(1),
        "a",
        (session(7, 1_000), big),
        roomy.generation(),
        0,
    );
    assert_eq!(roomy.stats().bytes, size);
    assert_eq!(
        served(&roomy, 1, "a", 0, NO_TOUCH).map(|s| s.principal.companies.len()),
        Some(5_001)
    );
}

#[test]
fn refused_tokens_leave_the_cache_working_for_everyone_else() {
    let c = cache(10, 8);
    let entry = (session(7, 1_000), principal(1, 7));
    c.put(TenantId(1), "a", entry.clone(), c.generation(), 0);
    let before = c.generation();
    for n in 0..10_000 {
        c.drop_token(TenantId(1), &format!("unknown{n}"));
        c.drop_token(TenantId(9), &format!("unknown{n}"));
    }
    assert_eq!(c.generation(), before, "no clock move per refused token");
    assert_eq!(c.stats().shards, 1, "no shard made for a refused token");
    assert_eq!(hit(&c, 1, "a", 0), Some(7));
    // A read that started before the flood still stores.
    c.put(TenantId(1), "b", entry.clone(), before, 0);
    assert_eq!(hit(&c, 1, "b", 0), Some(7));
    // The refused token's own entry goes.
    c.drop_token(TenantId(1), "b");
    assert_eq!((hit(&c, 1, "b", 0), c.stats().entries), (None, 1));
    // Ending a session moves the clock.
    c.forget_token(TenantId(1), "a", 0);
    assert_ne!(c.generation(), before);
    assert_eq!(c.stats().entries, 0);
}

#[test]
fn stats_count_hits_misses_and_puts() {
    let c = cache(10, 8);
    let seen = c.generation();
    put(&c, 1, "a", 7, 0);
    assert_eq!(hit(&c, 1, "a", 0), Some(7));
    assert_eq!(hit(&c, 1, "b", 0), None);
    c.forget_user(TenantId(2), 7, 0);
    c.put(
        TenantId(2),
        "c",
        (session(7, 1_000), principal(2, 7)),
        seen,
        0,
    );
    assert_eq!(
        c.stats(),
        CacheStats {
            entries: 1,
            bytes: one(),
            shards: 2,
            hits: 1,
            misses: 1,
            stored: 1,
            discarded: 1,
            refused: 0,
            evicted: 0,
            refreshes: 0,
            touches: 0,
            shared: 0,
            ..CacheStats::default()
        }
    );
}

/// Only stops a hung test; nothing is bounded by it.
const HUNG: Duration = Duration::from_mins(1);

#[test]
fn a_tenant_whose_shard_lock_is_held_never_holds_up_another_tenant() {
    // Audit2 C1 proven by state, not time: tenant 1's shard lock is held here for the whole test, as
    // a forget, an eviction or a prune holds it, while tenant 2 reads, stores and forgets on another
    // thread. Had any of those taken tenant 1's lock, the thread could not finish while it is held.
    let c = Arc::new(cache(1_000_000_000, 1_000_000));
    put(&c, 1, "a", 1, 0);
    put(&c, 2, "b", 2, 0);
    let Some(shard) = c.shard(TenantId(1)) else {
        panic!("tenant 1's shard");
    };
    let held = lock(&shard);
    let (tx, rx) = std::sync::mpsc::channel();
    let other = {
        let c = Arc::clone(&c);
        std::thread::spawn(move || {
            let read = hit(&c, 2, "b", 0);
            put(&c, 2, "c", 3, 0);
            let stored = hit(&c, 2, "c", 0);
            c.drop_token(TenantId(2), "c");
            c.forget_user(TenantId(2), 2, 0);
            c.forget_token(TenantId(2), "b", 0);
            c.forget_tenant(TenantId(2), 0);
            let left = c.stats().entries;
            // The receiver may have given up on a hung run; nothing to do then.
            let _ = tx.send((read, stored, left));
        })
    };
    let done = rx.recv_timeout(HUNG);
    drop(held);
    assert!(other.join().is_ok());
    assert_eq!(
        done,
        Ok((Some(2), Some(3), 1)),
        "tenant 2 read, stored and forgot while tenant 1's lock was held; tenant 1's entry stays"
    );
    assert_eq!(hit(&c, 1, "a", 0), Some(1));
}

#[test]
fn reads_stay_right_while_another_tenant_forgets_in_a_loop() {
    // The same property under real contention: every read of tenant 2 finds its entry while tenant
    // 1 is stored and forgotten over and over. Counts, not durations, end the loop.
    let c = Arc::new(cache(1_000_000_000, 1_000_000));
    for n in 0..1_000 {
        put(&c, 2, &format!("b{n}"), n, 0);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let rounds = Arc::new(AtomicU64::new(0));
    let churn = {
        let (c, stop, rounds) = (Arc::clone(&c), Arc::clone(&stop), Arc::clone(&rounds));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                for n in 0..1_000 {
                    put(&c, 1, &format!("a{n}"), n, 0);
                }
                c.forget_user(TenantId(1), 7, 0);
                c.forget_tenant(TenantId(1), 0);
                rounds.fetch_add(1, Ordering::Relaxed);
            }
        })
    };
    let mut n = 0_i64;
    while n < 20_000 || rounds.load(Ordering::Relaxed) < 3 {
        assert_eq!(hit(&c, 2, &format!("b{}", n % 1_000), 0), Some(n % 1_000));
        n += 1;
    }
    stop.store(true, Ordering::Relaxed);
    assert!(churn.join().is_ok());
    assert_eq!(
        c.stats().entries,
        1_000,
        "tenant 1 forgotten, tenant 2 whole"
    );
}

#[test]
fn a_tenant_at_its_entry_share_evicts_its_own_least_recently_used() {
    let c = Cache::new(Bounds {
        tenant_capacity: 3,
        ..bounds(1_000, 100)
    });
    // At the limit: three entries of tenant 1 fit.
    for (sha, user) in [("a", 1), ("b", 2), ("c", 3)] {
        put(&c, 1, sha, user, 0);
    }
    assert_eq!(c.stats().entries, 3);
    // "a" then "b" are used, so "c" is now the least recently used.
    assert_eq!((hit(&c, 1, "a", 1), hit(&c, 1, "b", 1)), (Some(1), Some(2)));
    // One above: "c" goes; tenant 2 still stores beside the full share of tenant 1.
    put(&c, 1, "d", 4, 2);
    put(&c, 2, "x", 9, 2);
    assert_eq!(
        [
            hit(&c, 1, "a", 3),
            hit(&c, 1, "b", 3),
            hit(&c, 1, "c", 3),
            hit(&c, 1, "d", 3),
            hit(&c, 2, "x", 3)
        ],
        [Some(1), Some(2), None, Some(4), Some(9)]
    );
    // Replacing a held key does not count twice against the share.
    put(&c, 1, "d", 5, 4);
    let stats = c.stats();
    assert_eq!(
        (stats.entries, stats.evicted, stats.bytes),
        (4, 1, 4 * one())
    );
    // The order by use stays one key per entry through takes, evictions and replacements.
    let Some(shard) = c.shard(TenantId(1)) else {
        panic!("tenant 1's shard");
    };
    let s = lock(&shard);
    assert_eq!(s.by_use.len(), s.entries.len());
    assert!(
        s.by_use
            .iter()
            .all(|(t, k)| s.entries.get(k).is_some_and(|e| e.used == *t))
    );
}

#[test]
fn eviction_follows_use_order_across_many_entries() {
    let c = Cache::new(Bounds {
        tenant_capacity: 100,
        ..bounds(1_000, 1_000)
    });
    for n in 0..100 {
        put(&c, 1, &format!("k{n}"), n, 0);
    }
    // Use the even keys: the odd ones become the oldest, in their own order.
    for n in (0..100).step_by(2) {
        assert_eq!(hit(&c, 1, &format!("k{n}"), 1), Some(n));
    }
    for n in 100..110 {
        put(&c, 1, &format!("k{n}"), n, 2);
    }
    // The ten evicted are k1, k3, ..., k19.
    let gone: Vec<i64> = (0..110)
        .filter(|n| hit(&c, 1, &format!("k{n}"), 3).is_none())
        .collect();
    assert_eq!(gone, (1..20).step_by(2).collect::<Vec<i64>>());
    assert_eq!(c.stats().evicted, 10);
}

#[test]
fn a_shard_held_by_a_put_or_forget_survives_a_prune() {
    // A put or forget that found tenant 1's shard before a prune (it holds the shard, as between
    // `shard_or_new` and its lock) keeps the shard in the map: the stamp it reads and the entry it
    // counts stay reachable, so a racing put is discarded and nothing leaks from the global counts.
    let c = Cache::new(Bounds {
        capacity: 1,
        ..bounds(10, 1)
    });
    let before_forget = c.generation();
    c.forget_tenant(TenantId(1), 0);
    let in_flight = c.shard(TenantId(1));
    assert!(in_flight.is_some());
    // Full, a second past the last prune and the forget old enough: the prune would reclaim it.
    put(&c, 2, "b", 2, 0);
    put(&c, 3, "c", 3, RECLAIM_AFTER);
    assert_eq!(c.stats().shards, 2, "tenant 2 reclaimed, tenant 1 held");
    let kept = c.shard(TenantId(1));
    assert!(
        matches!((&kept, &in_flight), (Some(k), Some(f)) if Arc::ptr_eq(k, f)),
        "the same shard"
    );
    drop(kept);
    // The racing put, its generation taken before the forget, finds the stamp and is discarded.
    c.put(
        TenantId(1),
        "a",
        (session(7, RECLAIM_AFTER * 4), principal(1, 7)),
        before_forget,
        RECLAIM_AFTER,
    );
    let stats = c.stats();
    assert_eq!(
        (stats.entries, stats.bytes, stats.discarded),
        (1, one(), 1),
        "only tenant 3's entry is counted: {stats:?}"
    );
    // Once nobody holds it, the next prune reclaims it.
    drop(in_flight);
    put(&c, 4, "d", 4, 3 * RECLAIM_AFTER);
    let stats = c.stats();
    assert_eq!(
        (stats.shards, stats.entries, stats.bytes),
        (1, 1, one()),
        "{stats:?}"
    );
}

// ── One refresh per token, touches that keep the principal (SV-2) ──

/// The flight a miss joins, and the cached session and principal when only a touch is due.
fn refresh(
    c: &Cache<()>,
    tenant: i64,
    sha: &str,
    now: Micros,
    touch_every: Micros,
) -> (Option<(Session, Signed<()>)>, Joined<()>) {
    match c.look(TenantId(tenant), sha, now, touch_every) {
        Look::Refresh { due, flight, .. } => (due, flight),
        Look::Hit(_) | Look::Unknown => panic!("{sha}: served from memory"),
    }
}

fn same(a: &Joined<()>, b: &Joined<()>) -> bool {
    matches!((a.flight(), b.flight()), (Some(x), Some(y)) if Arc::ptr_eq(x, y))
}

/// Flights in tenant `tenant`'s shard.
fn flights(c: &Cache<()>, tenant: i64) -> usize {
    c.shard(TenantId(tenant)).map_or(0, |s| {
        let s = lock(&s);
        s.flights.len() + s.touches.len()
    })
}

#[test]
fn misses_of_one_token_join_one_flight_and_the_last_one_out_removes_it() {
    let c = cache(1_000, 8);
    let (_, a) = refresh(&c, 1, "a", 0, NO_TOUCH);
    let (_, b) = refresh(&c, 1, "a", 0, NO_TOUCH);
    let (_, other) = refresh(&c, 1, "b", 0, NO_TOUCH);
    assert!(same(&a, &b), "one flight per token");
    assert!(!same(&a, &other), "another token flies alone");
    assert_eq!(flights(&c, 1), 2);
    drop(a);
    assert_eq!(flights(&c, 1), 2, "b still waits");
    drop((b, other));
    assert_eq!(flights(&c, 1), 0, "the last one out removed them");
    assert_eq!(c.stats().misses, 3);
}

#[test]
fn a_landed_flight_is_left_for_a_new_one() {
    let c = cache(1_000, 8);
    let (_, a) = refresh(&c, 1, "a", 0, NO_TOUCH);
    let Some(flight) = a.flight().cloned() else {
        panic!("a flight");
    };
    c.land(TenantId(1), "a", &flight);
    assert_eq!(flights(&c, 1), 0);
    let (_, b) = refresh(&c, 1, "a", 0, NO_TOUCH);
    assert!(!same(&a, &b), "a request after the landing starts its own");
    // Landing the old one again, or dropping its share, leaves the new one in place.
    c.land(TenantId(1), "a", &flight);
    drop(a);
    assert_eq!(flights(&c, 1), 1);
    // Landing in a tenant without a shard is nothing.
    c.land(TenantId(9), "a", &flight);
    drop(b);
    assert_eq!(flights(&c, 1), 0);
}

#[test]
fn a_forget_drops_the_flights_it_covers() {
    let c = cache(1_000, 8);
    let (_, a) = refresh(&c, 1, "a", 0, NO_TOUCH);
    let (_, b) = refresh(&c, 1, "b", 0, NO_TOUCH);
    c.forget_token(TenantId(1), "a", 0);
    assert_eq!(flights(&c, 1), 1, "only the ended token's");
    let (_, a2) = refresh(&c, 1, "a", 0, NO_TOUCH);
    assert!(
        !same(&a, &a2),
        "a request after the logout never joins the read before it"
    );
    c.forget_user(TenantId(1), 7, 0);
    assert_eq!(flights(&c, 1), 0, "every flight of the tenant");
    let (_, b2) = refresh(&c, 1, "b", 0, NO_TOUCH);
    c.forget_tenant(TenantId(1), 0);
    assert_eq!(flights(&c, 1), 0);
    let (_, b3) = refresh(&c, 1, "b", 0, NO_TOUCH);
    assert!(!same(&b, &b2) && !same(&b2, &b3));
    drop((a, b, a2, b2, b3));
    assert_eq!(flights(&c, 1), 0);
}

#[test]
fn a_due_session_comes_with_its_cached_principal_and_touched_keeps_it() {
    let c = cache(1_000, 8);
    let gen0 = c.generation();
    c.put(
        TenantId(1),
        "a",
        (session(7, 500), principal(1, 7)),
        gen0,
        0,
    );
    let (due, joined) = refresh(&c, 1, "a", 60, 50);
    let Some((seen, signed)) = due else {
        panic!("due a touch");
    };
    assert_eq!((seen.user, signed.principal.user), (7, 7));
    drop(joined);
    // The touch moves the session: served again, the same principal, until the earlier end.
    let touched = Session {
        last_seen: 60,
        expires_at: 400,
        ..seen
    };
    c.touched(TenantId(1), "a", touched, c.generation());
    let Some(again) = served(&c, 1, "a", 61, 50) else {
        panic!("served after the touch");
    };
    assert!(Arc::ptr_eq(&signed.principal, &again.principal));
    assert!(served(&c, 1, "a", 399, 1_000).is_some());
    assert!(
        served(&c, 1, "a", 400, 1_000).is_none(),
        "the new expiry ends it"
    );
}

#[test]
fn a_touch_racing_a_forget_or_another_session_changes_nothing() {
    let c = cache(1_000, 8);
    put(&c, 1, "a", 7, 0);
    let generation = c.generation();
    let moved = Session {
        last_seen: 90,
        ..session(7, 1_000_000_000)
    };
    // Another session id under the token: left alone.
    c.touched(TenantId(1), "a", Session { id: 99, ..moved }, generation);
    assert!(served(&c, 1, "a", 60, 50).is_none(), "still due");
    // A forget after the touch began: discarded.
    c.forget_user(TenantId(1), 8, 0);
    c.touched(TenantId(1), "a", moved, generation);
    assert_eq!(c.stats().discarded, 1);
    // A tenant without a shard: nothing.
    c.touched(TenantId(9), "a", moved, generation);
    assert_eq!(c.stats().shards, 1);
}

#[test]
fn a_shard_with_a_flight_survives_a_prune() {
    let c = Cache::new(Bounds {
        capacity: 1,
        ..bounds(10, 1)
    });
    let (_, waiting) = refresh(&c, 1, "a", 0, NO_TOUCH);
    put(&c, 2, "b", 2, 0);
    put(&c, 3, "c", 3, RECLAIM_AFTER);
    assert_eq!(flights(&c, 1), 1, "tenant 1 kept for its flight");
    drop(waiting);
    put(&c, 4, "d", 4, 3 * RECLAIM_AFTER);
    assert_eq!(
        c.shard(TenantId(1)).map(|_| ()),
        None,
        "reclaimed once landed"
    );
}

#[test]
fn misses_are_counted_by_what_they_ran() {
    let c = cache(1_000, 8);
    c.count(Ran::Refresh);
    c.count(Ran::Touch);
    c.count(Ran::Touch);
    c.count(Ran::Shared);
    let s = c.stats();
    assert_eq!((s.refreshes, s.touches, s.shared), (1, 2, 1));
}

#[test]
fn signed_debug_shows_the_principal_and_clones_share_it() {
    let s = principal(1, 7);
    let t = s.clone();
    assert!(Arc::ptr_eq(&s.principal, &t.principal) && Arc::ptr_eq(&s.grants, &t.grants));
    let shown = format!("{s:?}");
    assert!(
        shown.starts_with("Signed { principal: Principal {"),
        "{shown}"
    );
}

#[test]
fn a_request_whose_entry_expired_never_joins_a_touch() {
    let c = cache(100, 8);
    put(&c, 1, "a", 7, 0);
    // Due a touch while still served: the touch's flight, with the cached principal.
    let (due, touch) = refresh(&c, 1, "a", 60, 50);
    assert!(due.is_some());
    // Past the entry's end, the next request reads again, on a flight of its own.
    let (expired, read) = refresh(&c, 1, "a", 100, 50);
    assert!(expired.is_none());
    assert!(
        !same(&touch, &read),
        "a read never takes the touch's answer"
    );
    assert_eq!(flights(&c, 1), 2);
    // Landing one kind leaves the other.
    let Some(flight) = touch.flight().cloned() else {
        panic!("a flight");
    };
    c.land(TenantId(1), "a", &flight);
    assert_eq!(flights(&c, 1), 1);
    drop((touch, read));
    assert_eq!(flights(&c, 1), 0);
}

// ── Unknown tokens (SEC-2) ──

/// A token hash as the server makes them.
fn sha(n: u32) -> String {
    crate::token::sha256_hex(&format!("token {n}"))
}

/// Bounds that keep unknown tokens for `ttl`, at most `capacity` in all and `tenant` per tenant.
fn unknown_bounds(ttl: Micros, capacity: usize, tenant: usize) -> Bounds {
    Bounds {
        unknown: MarkBounds {
            ttl,
            capacity,
            tenant_capacity: tenant,
        },
        ..bounds(1_000, 100)
    }
}

/// Whether a lookup at `now` is refused from memory.
fn refused(c: &Cache<()>, tenant: i64, sha: &str, now: Micros) -> bool {
    matches!(c.look(TenantId(tenant), sha, now, NO_TOUCH), Look::Unknown)
}

fn unknown(c: &Cache<()>, tenant: i64, sha: &str, now: Micros) {
    c.put_unknown(TenantId(tenant), sha, c.generation(), now);
}

#[test]
fn an_unknown_token_is_refused_from_memory_until_its_ttl() {
    let c = Cache::new(unknown_bounds(10, 100, 100));
    let a = sha(1);
    assert!(!refused(&c, 1, &a, 0), "nothing known yet: a refresh");
    unknown(&c, 1, &a, 100);
    assert!(refused(&c, 1, &a, 100));
    assert!(refused(&c, 1, &a, 109));
    assert!(c.marked(Kind::Unknown, TenantId(1), &a, 109));
    // Another tenant's token of the same hash is another key.
    assert!(!refused(&c, 2, &a, 100));
    assert!(!c.marked(Kind::Unknown, TenantId(2), &a, 100));
    assert_eq!(c.stats().unknown.entries, 1);
    // At the ttl the entry goes when found, and the lookup reads again.
    assert!(!c.marked(Kind::Unknown, TenantId(1), &a, 110));
    assert!(!refused(&c, 1, &a, 110));
    let s = c.stats();
    assert_eq!(
        (
            s.unknown.entries,
            s.unknown.bytes,
            s.unknown.hits,
            s.unknown.stored
        ),
        (0, 0, 2, 1)
    );
    // A second put of a held token replaces it, never counts it twice.
    unknown(&c, 1, &a, 200);
    unknown(&c, 1, &a, 205);
    assert!(refused(&c, 1, &a, 214), "the later put's ttl");
    let s = c.stats();
    assert_eq!(
        (s.unknown.entries, s.unknown.bytes),
        (1, UNKNOWN_ENTRY_BYTES)
    );
}

#[test]
fn unknown_tokens_off_or_not_a_digest_store_nothing() {
    let off = Cache::new(unknown_bounds(0, 100, 100));
    unknown(&off, 1, &sha(1), 0);
    assert!(!refused(&off, 1, &sha(1), 0));
    let none = Cache::new(unknown_bounds(10, 100, 0));
    unknown(&none, 1, &sha(1), 0);
    let c = Cache::new(unknown_bounds(10, 100, 100));
    for odd in ["a", &"g".repeat(64), &"a".repeat(63)] {
        unknown(&c, 1, odd, 0);
        assert!(!refused(&c, 1, odd, 0) && !c.marked(Kind::Unknown, TenantId(1), odd, 0));
    }
    for c in [off, none, c] {
        assert_eq!(c.stats().unknown.stored, 0);
    }
}

#[test]
fn a_principal_and_an_unknown_entry_of_one_token_replace_each_other() {
    let c = Cache::new(unknown_bounds(10, 100, 100));
    let a = sha(1);
    unknown(&c, 1, &a, 0);
    // A read that found the session (another process revived nothing; a forget let it through).
    put(&c, 1, &a, 7, 0);
    assert_eq!(hit(&c, 1, &a, 0), Some(7));
    assert_eq!(c.stats().unknown.entries, 0);
    // The database refused it later: the principal goes with the new unknown entry.
    unknown(&c, 1, &a, 1);
    assert!(refused(&c, 1, &a, 1));
    let s = c.stats();
    assert_eq!((s.entries, s.unknown.entries), (0, 1));
}

#[test]
fn a_token_just_issued_is_never_shadowed() {
    let c = Cache::new(unknown_bounds(1_000, 100, 100));
    let a = sha(1);
    // A refusal read before the session was committed lands after the sign-in: not stored.
    let before = c.generation();
    c.issued(TenantId(1), &a, 7, 0);
    c.put_unknown(TenantId(1), &a, before, 0);
    assert!(
        !refused(&c, 1, &a, 0),
        "the issued token reads the database"
    );
    assert_eq!(c.stats().unknown.discarded, 1);
    // A refusal stored before the sign-in goes at it.
    let b = sha(2);
    unknown(&c, 1, &b, 0);
    c.issued(TenantId(1), &b, 7, 0);
    assert!(!refused(&c, 1, &b, 0));
    // A read begun after the sign-in stores again (it saw the commit), and other tenants never
    // saw the stamp.
    unknown(&c, 1, &sha(3), 0);
    c.put_unknown(TenantId(2), &sha(3), before, 0);
    assert!(refused(&c, 1, &sha(3), 0) && refused(&c, 2, &sha(3), 0));
    // The stamp moves no principal put: principals compare only forgets.
    c.put(
        TenantId(1),
        &a,
        (session(7, 1_000), principal(1, 7)),
        before,
        0,
    );
    assert_eq!(hit(&c, 1, &a, 0), Some(7));
}

#[test]
fn forgets_drop_unknown_tokens_as_they_drop_principals() {
    let c = Cache::new(unknown_bounds(1_000, 100, 100));
    for n in 0..3 {
        unknown(&c, 1, &sha(n), 0);
    }
    unknown(&c, 2, &sha(0), 0);
    // A user forget keeps them: no user's change revives a token nobody holds.
    c.forget_user(TenantId(1), 7, 0);
    assert!(refused(&c, 1, &sha(0), 0));
    // A logout's forget drops its own token's entry.
    c.forget_token(TenantId(1), &sha(1), 0);
    assert!(!refused(&c, 1, &sha(1), 0));
    // A tenant forget (a user reactivated) drops all of the tenant's, never another's.
    let before = c.generation();
    c.forget_tenant(TenantId(1), 0);
    assert!(!refused(&c, 1, &sha(0), 0) && !refused(&c, 1, &sha(2), 0));
    assert!(refused(&c, 2, &sha(0), 0));
    assert_eq!(c.stats().unknown.entries, 1);
    // A refusal read before the forget (the user still inactive) is not stored after it.
    c.put_unknown(TenantId(1), &sha(5), before, 0);
    assert!(!refused(&c, 1, &sha(5), 0));
    assert_eq!(c.stats().unknown.discarded, 1);
}

#[test]
fn a_tenant_at_its_unknown_share_evicts_its_own_oldest() {
    let c = Cache::new(unknown_bounds(1_000, 100, 3));
    // At the limit: three of tenant 1.
    for n in 0..3 {
        unknown(&c, 1, &sha(n), 0);
    }
    assert_eq!(c.stats().unknown.entries, 3);
    // One above: the oldest goes, the rest stay; tenant 2 stores beside the full share.
    unknown(&c, 1, &sha(3), 1);
    unknown(&c, 2, &sha(9), 1);
    assert!(!refused(&c, 1, &sha(0), 1));
    for n in 1..4 {
        assert!(refused(&c, 1, &sha(n), 1), "{n}");
    }
    assert!(refused(&c, 2, &sha(9), 1));
    let s = c.stats();
    assert_eq!(
        (s.unknown.entries, s.unknown.evicted, s.unknown.stored),
        (4, 1, 5)
    );
}

#[test]
fn a_full_cache_evicts_within_the_tenant_or_stores_nothing() {
    let c = Cache::new(unknown_bounds(1_000, 2, 100));
    // At the limit: two of two tenants.
    unknown(&c, 1, &sha(1), 0);
    unknown(&c, 2, &sha(2), 0);
    // Tenant 3 holds none to evict: nothing stored, nobody else's entry touched.
    unknown(&c, 3, &sha(3), 0);
    assert!(!refused(&c, 3, &sha(3), 0));
    assert!(refused(&c, 1, &sha(1), 0) && refused(&c, 2, &sha(2), 0));
    // Tenant 1 evicts its own for a new one.
    unknown(&c, 1, &sha(4), 0);
    assert!(refused(&c, 1, &sha(4), 0) && !refused(&c, 1, &sha(1), 0));
    let s = c.stats();
    assert_eq!(
        (s.unknown.entries, s.unknown.refused, s.unknown.evicted),
        (2, 1, 1)
    );
    // Once they expired a prune (at most one per second) frees room for tenant 3: the full cache
    // prunes before its put.
    unknown(&c, 3, &sha(3), PRUNE_EVERY);
    assert!(refused(&c, 3, &sha(3), PRUNE_EVERY));
    assert_eq!(c.stats().unknown.entries, 1);
}

#[test]
fn a_put_drops_its_tenants_expired_unknown_tokens_and_a_prune_reclaims_their_shard() {
    let c = Cache::new(Bounds {
        capacity: 1,
        ..unknown_bounds(10, 100, 100)
    });
    for n in 0..5 {
        unknown(&c, 1, &sha(n), 0);
    }
    unknown(&c, 1, &sha(9), 10);
    assert_eq!(c.stats().unknown.entries, 1, "the five expired went");
    // A shard holding a live unknown token is kept by a prune; once it expired it is reclaimed.
    put(&c, 2, "b", 2, RECLAIM_AFTER);
    put(&c, 3, "c", 3, 2 * RECLAIM_AFTER);
    let s = c.stats();
    assert_eq!((s.unknown.entries, s.shards), (0, 1), "{s:?}");
    // A put begun before the issue stamp of a reclaimed shard is still refused.
    let stamped = Cache::new(Bounds {
        capacity: 1,
        ..unknown_bounds(10, 100, 100)
    });
    let before = stamped.generation();
    stamped.issued(TenantId(1), &sha(1), 7, 0);
    put(&stamped, 2, "b", 2, RECLAIM_AFTER);
    put(&stamped, 3, "c", 3, 2 * RECLAIM_AFTER);
    assert!(stamped.shard(TenantId(1)).is_none(), "reclaimed");
    stamped.put_unknown(TenantId(1), &sha(1), before, 2 * RECLAIM_AFTER);
    assert!(!refused(&stamped, 1, &sha(1), 2 * RECLAIM_AFTER));
    assert_eq!(stamped.stats().unknown.discarded, 1);
}

#[test]
fn an_unknown_token_is_refused_only_from_the_instant_it_was_read() {
    let c = Cache::new(unknown_bounds(10, 100, 100));
    let a = sha(1);
    // Found unknown at 100 (a session past its expiry, read then): live before, as far as anyone
    // knows, so an earlier lookup reads again and the entry stays for its own span.
    unknown(&c, 1, &a, 100);
    assert!(!refused(&c, 1, &a, 99));
    assert!(!c.marked(Kind::Unknown, TenantId(1), &a, 99));
    assert!(refused(&c, 1, &a, 100));
    assert_eq!(c.stats().unknown.entries, 1);
}

#[test]
fn a_refusal_not_remembered_still_leaves_the_principal_to_its_caller() {
    // Off: put_unknown stores nothing and touches nothing; the service drops the principal itself.
    let off = Cache::new(unknown_bounds(0, 100, 100));
    put(&off, 1, &sha(1), 7, 0);
    unknown(&off, 1, &sha(1), 0);
    assert_eq!(hit(&off, 1, &sha(1), 0), Some(7));
    off.drop_token(TenantId(1), &sha(1));
    assert_eq!(hit(&off, 1, &sha(1), 0), None);
}

// ── Live tokens: their lookups skip the allowance (SEC-2 review) ──

/// Bounds that mark live tokens for `ttl`, at most `capacity` in all and `tenant` per tenant, and
/// unknown tokens for 1,000.
fn live_bounds(ttl: Micros, capacity: usize, tenant: usize) -> Bounds {
    Bounds {
        live: MarkBounds {
            ttl,
            capacity,
            tenant_capacity: tenant,
        },
        ..unknown_bounds(1_000, 100, 100)
    }
}

/// Whether a lookup at `now` that is not served from memory says the token was found live.
fn live(c: &Cache<()>, tenant: i64, sha: &str, now: Micros) -> bool {
    matches!(
        c.look(TenantId(tenant), sha, now, NO_TOUCH),
        Look::Refresh { live: true, .. }
    )
}

fn found(c: &Cache<()>, tenant: i64, sha: &str, user: i64, now: Micros) {
    c.put_live(TenantId(tenant), sha, user, c.generation(), now);
}

#[test]
fn a_live_token_is_marked_for_its_span_and_counted() {
    let c = Cache::new(live_bounds(10, 100, 100));
    let a = sha(1);
    assert!(!live(&c, 1, &a, 0));
    found(&c, 1, &a, 7, 100);
    assert!(!live(&c, 1, &a, 99), "not before the read");
    assert!(live(&c, 1, &a, 100) && live(&c, 1, &a, 109));
    assert!(c.marked(Kind::Live, TenantId(1), &a, 109));
    assert!(!live(&c, 2, &a, 100), "another tenant's key");
    assert!(!live(&c, 1, &a, 110), "the ttl ended");
    // A hit is counted by the caller, only where the lookup would have spent the allowance.
    assert_eq!(c.stats().live.hits, 0);
    c.live_skipped();
    let s = c.stats().live;
    assert_eq!(
        (s.entries, s.bytes, s.hits, s.stored),
        (1, UNKNOWN_ENTRY_BYTES, 1, 1)
    );
    // Off: nothing marked.
    let off = Cache::new(live_bounds(0, 100, 100));
    found(&off, 1, &a, 7, 0);
    assert!(!live(&off, 1, &a, 0));
    assert_eq!(off.stats().live.stored, 0);
}

#[test]
fn a_live_mark_goes_with_a_refusal_a_logout_and_every_forget() {
    let c = Cache::new(live_bounds(1_000, 100, 100));
    let (k1, k2, k3, k4) = (sha(1), sha(2), sha(3), sha(4));
    for (key, user) in [(&k1, 7), (&k2, 7), (&k3, 8), (&k4, 9)] {
        found(&c, 1, key, user, 0);
    }
    found(&c, 2, &k1, 7, 0);
    // A refusal (the database no longer knows it) drops it, also when nothing is remembered.
    c.drop_token(TenantId(1), &k4);
    assert!(!live(&c, 1, &k4, 0));
    unknown(&c, 1, &k3, 0);
    assert!(refused(&c, 1, &k3, 0) && !c.marked(Kind::Live, TenantId(1), &k3, 0));
    // A logout drops its own; a user forget drops that user's, in that tenant only.
    c.forget_token(TenantId(1), &k1, 0);
    assert!(!c.marked(Kind::Live, TenantId(1), &k1, 0));
    found(&c, 1, &k1, 7, 0);
    c.forget_user(TenantId(1), 7, 0);
    assert!(
        !c.marked(Kind::Live, TenantId(1), &k1, 0) && !c.marked(Kind::Live, TenantId(1), &k2, 0)
    );
    assert!(c.marked(Kind::Live, TenantId(2), &k1, 0));
    // A tenant forget drops them all; a read begun before it marks nothing after it.
    found(&c, 1, &k2, 8, 0);
    let before = c.generation();
    c.forget_tenant(TenantId(1), 0);
    assert!(!c.marked(Kind::Live, TenantId(1), &k2, 0));
    c.put_live(TenantId(1), &k2, 8, before, 0);
    assert!(!c.marked(Kind::Live, TenantId(1), &k2, 0));
    let s = c.stats().live;
    assert_eq!((s.entries, s.discarded), (1, 1));
    // A live read replaces an unknown mark of its token.
    unknown(&c, 1, &k4, 0);
    found(&c, 1, &k4, 9, 0);
    assert!(!refused(&c, 1, &k4, 0) && c.marked(Kind::Live, TenantId(1), &k4, 0));
}

#[test]
fn a_sign_in_marks_its_token_live_and_its_stamp_spares_live_reads() {
    let c: Cache<()> = Cache::new(live_bounds(1_000, 100, 100));
    let before = c.generation();
    c.issued(TenantId(1), &sha(1), 7, 5);
    assert!(c.marked(Kind::Live, TenantId(1), &sha(1), 5));
    // The issue stamp refuses only refusals read before it, never a live read.
    c.put_live(TenantId(1), &sha(2), 8, before, 5);
    assert!(c.marked(Kind::Live, TenantId(1), &sha(2), 5));
}

#[test]
fn live_marks_are_bounded_per_tenant_and_in_all() {
    let c = Cache::new(live_bounds(1_000, 3, 2));
    // At the tenant's limit: two; one above evicts its own oldest.
    for n in 0..3 {
        found(&c, 1, &sha(n), 7, 0);
    }
    assert!(!c.marked(Kind::Live, TenantId(1), &sha(0), 0));
    assert!(c.marked(Kind::Live, TenantId(1), &sha(2), 0));
    // Full in all (3): tenant 2 stores one; tenant 3, below its fair share of one, takes the
    // oldest mark of tenant 1, the one holder above it.
    found(&c, 2, &sha(5), 7, 0);
    found(&c, 3, &sha(6), 7, 0);
    assert!(c.marked(Kind::Live, TenantId(3), &sha(6), 0));
    assert!(!c.marked(Kind::Live, TenantId(1), &sha(1), 0));
    assert!(c.marked(Kind::Live, TenantId(1), &sha(2), 0));
    // Everyone at the share of one: a fourth tenant takes from nobody and stores nothing.
    found(&c, 4, &sha(7), 7, 0);
    assert!(!c.marked(Kind::Live, TenantId(4), &sha(7), 0));
    let s = c.stats().live;
    assert_eq!((s.entries, s.evicted, s.refused), (3, 2, 1));
}

/// One tenant filling the global bound of a kind of mark cannot starve another (review MUST 2):
/// a newcomer still stores, taking only marks above the first tenant's fair share (the global
/// bound over the tenants holding marks, at most the per-tenant cap), never one at or below it.
#[test]
fn a_tenant_filling_the_global_bound_yields_only_what_is_above_its_share() {
    type Put = fn(&Cache<()>, i64, &str, Micros);
    let kinds: [(Kind, Bounds, Put); 2] = [
        (Kind::Live, live_bounds(1_000, 8, 8), |c, t, k, now| {
            found(c, t, k, 7, now);
        }),
        (Kind::Unknown, unknown_bounds(1_000, 8, 8), unknown),
    ];
    for (kind, bounds, put) in kinds {
        let c = Cache::new(bounds);
        let marked = |t: i64, n: u32| c.marked(kind, TenantId(t), &sha(n), 0);
        // Tenant 1 fills the whole bound of 8 (its own cap is 8 too).
        for n in 0..8 {
            put(&c, 1, &sha(n), 0);
        }
        // Tenant 2 stores its share of 4 (8 over two tenants), each taking tenant 1's oldest.
        for n in 100..104 {
            put(&c, 2, &sha(n), 0);
        }
        assert!((100..104).all(|n| marked(2, n)), "{kind:?}");
        assert!((0..4).all(|n| !marked(1, n)) && (4..8).all(|n| marked(1, n)));
        // At its share, tenant 2 evicts its own oldest; tenant 1 keeps its share of 4.
        put(&c, 2, &sha(104), 0);
        assert!(marked(2, 104) && !marked(2, 100), "{kind:?}");
        assert!((4..8).all(|n| marked(1, n)), "{kind:?}");
        // Tenant 1, at its share, evicts its own too, never tenant 2's.
        put(&c, 1, &sha(8), 0);
        assert!(marked(1, 8) && !marked(1, 4), "{kind:?}");
        assert!((101..105).all(|n| marked(2, n)), "{kind:?}");
        let (tally, _) = c.kind(kind);
        let s = tally.stats();
        assert_eq!((s.entries, s.stored, s.evicted, s.refused), (8, 14, 6, 0));
        // Forgets keep the counts per tenant true: tenant 1 gone, tenant 2 alone may grow to 8.
        c.forget_tenant(TenantId(1), 0);
        assert_eq!(tally.share(2, bounds_of(&c, kind)), 8);
    }
}

fn bounds_of(c: &Cache<()>, kind: Kind) -> MarkBounds {
    c.kind(kind).1
}
