use super::*;

const T: TenantId = TenantId(1);
const V: TenantId = TenantId(2);
const U: Actor = Actor::User(7);

fn settings(per_minute: u32) -> AllowanceSettings {
    AllowanceSettings {
        per_minute,
        job_per_minute: per_minute * 5,
        principals: 1_000,
        tenant_staff: 100,
        tenant_portal: 100,
    }
}

fn allowance(per_minute: u32) -> Allowance {
    Allowance::new(settings(per_minute))
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[test]
fn an_actor_gets_the_burst_then_waits_for_the_refill() {
    let a = allowance(60);
    let now = Instant::now();
    for _ in 0..60 {
        assert_eq!(a.take(T, U, Lane::Interactive, 1, now), Ok(()));
    }
    // One past the burst: a token a second, so a second's wait.
    let wait = a.take(T, U, Lane::Interactive, 1, now);
    assert!(
        wait.is_err_and(|w| w > Duration::from_millis(999) && w <= secs(1)),
        "{wait:?}"
    );
    // The refusal took nothing: after the wait one token is there, and only one.
    assert_eq!(a.take(T, U, Lane::Interactive, 1, now + secs(1)), Ok(()));
    assert!(a.take(T, U, Lane::Interactive, 1, now + secs(1)).is_err());
    assert_eq!(a.refused(), 2);
    // A whole period refills the burst, never more.
    let later = now + secs(600);
    assert!((a.tokens(T, U, Lane::Interactive, later) - 60.0).abs() < 1e-9);
}

#[test]
fn a_take_needs_its_whole_cost_and_a_refusal_makes_no_bucket() {
    let a = allowance(60);
    let now = Instant::now();
    // The job lane's burst is 300: a page's reserve of 301 waits a second for its last token.
    let wait = a.take(T, U, Lane::Job, 301, now);
    assert!(wait.is_err_and(|w| w > Duration::from_millis(199) && w <= Duration::from_millis(200)));
    assert_eq!(a.entries(), 0, "a refused new actor holds no bucket");
    assert_eq!(a.take(T, U, Lane::Job, 300, now), Ok(()));
    assert!(a.tokens(T, U, Lane::Job, now).abs() < 1e-9);
    // A zero cost still needs one whole token.
    assert!(a.take(T, U, Lane::Job, 0, now).is_err());
}

#[test]
fn a_charge_goes_into_debt_down_to_one_burst_and_answers_the_rest_unbilled() {
    let a = allowance(60);
    let now = Instant::now();
    assert_eq!(a.take(T, U, Lane::Interactive, 1, now), Ok(()));
    // 59 left: a charge of 100 goes to -41, no refusal.
    assert!(a.settle(T, U, Lane::Interactive, 100, now).abs() < 1e-9);
    assert!((a.tokens(T, U, Lane::Interactive, now) + 41.0).abs() < 1e-9);
    // 30 more reaches the floor of -60 and 11 lie past it.
    let unbilled = a.settle(T, U, Lane::Interactive, 30, now);
    assert!((unbilled - 11.0).abs() < 1e-9, "{unbilled}");
    assert!((a.tokens(T, U, Lane::Interactive, now) + 60.0).abs() < 1e-9);
    // In debt the next take waits until a whole token is back: 61 seconds.
    let wait = a.take(T, U, Lane::Interactive, 1, now);
    assert!(
        wait.is_err_and(|w| w > secs(60) && w <= secs(61)),
        "{wait:?}"
    );
    // Giving back never goes above the burst.
    assert!(a.settle(T, U, Lane::Interactive, -1_000, now).abs() < 1e-9);
    assert!((a.tokens(T, U, Lane::Interactive, now) - 60.0).abs() < 1e-9);
    assert!(a.settle(T, U, Lane::Interactive, 0, now).abs() < 1e-9);
}

#[test]
fn lanes_classes_actors_and_tenants_have_buckets_of_their_own() {
    let a = allowance(1);
    let now = Instant::now();
    assert_eq!(a.take(T, U, Lane::Interactive, 1, now), Ok(()));
    assert!(a.take(T, U, Lane::Interactive, 1, now).is_err());
    assert_eq!(a.take(T, U, Lane::Job, 1, now), Ok(()), "the job lane");
    assert_eq!(a.take(T, Actor::User(8), Lane::Interactive, 1, now), Ok(()));
    assert_eq!(
        a.take(T, Actor::Portal(7), Lane::Interactive, 1, now),
        Ok(()),
        "a portal account"
    );
    assert_eq!(
        a.take(V, U, Lane::Interactive, 1, now),
        Ok(()),
        "another tenant"
    );
    let key = Actor::Key {
        id: [7; 12],
        per_minute: 3,
    };
    for _ in 0..3 {
        assert_eq!(
            a.take(T, key, Lane::Interactive, 1, now),
            Ok(()),
            "a key at its own rate"
        );
    }
    assert!(a.take(T, key, Lane::Interactive, 1, now).is_err());
    let stats = a.stats();
    assert_eq!((stats.staff, stats.portal, stats.ledgers), (5, 1, 0));
}

#[test]
fn a_class_at_its_cap_evicts_its_own_least_recently_used_bucket() {
    let a = Allowance::new(AllowanceSettings {
        tenant_staff: 4,
        tenant_portal: 4,
        ..settings(10)
    });
    let now = Instant::now();
    for user in 1..=4 {
        assert_eq!(
            a.take(T, Actor::User(user), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    // User 1 refused-free but used last: user 2 is the oldest now.
    assert_eq!(a.take(T, Actor::User(1), Lane::Interactive, 1, now), Ok(()));
    assert_eq!(a.take(T, Actor::User(5), Lane::Interactive, 1, now), Ok(()));
    assert_eq!(a.entries_of(T), 4);
    assert!((a.tokens(T, Actor::User(1), Lane::Interactive, now) - 8.0).abs() < 1e-9);
    // User 2 was evicted with tokens left (no debt): it starts full again.
    assert!((a.tokens(T, Actor::User(2), Lane::Interactive, now) - 10.0).abs() < 1e-9);
    let stats = a.stats();
    assert_eq!(
        (stats.staff_evicted_clear, stats.staff_evicted_debt),
        (1, 0)
    );
    // The portal class is untouched by staff evictions and holds its own four.
    for account in 1..=4 {
        assert_eq!(
            a.take(T, Actor::Portal(account), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    assert_eq!(a.entries_of(T), 8);
}

#[test]
fn a_debt_survives_eviction_in_the_ledger_and_the_ledger_goes_once_refilled() {
    let a = Allowance::new(AllowanceSettings {
        tenant_staff: 4,
        ..settings(60)
    });
    let now = Instant::now();
    assert_eq!(a.take(T, U, Lane::Interactive, 1, now), Ok(()));
    a.settle(T, U, Lane::Interactive, 89, now);
    // -30: half a burst of debt.
    assert!((a.tokens(T, U, Lane::Interactive, now) + 30.0).abs() < 1e-9);
    for user in 100..104 {
        assert_eq!(
            a.take(T, Actor::User(user), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    let stats = a.stats();
    assert_eq!((stats.staff_evicted_debt, stats.ledgers), (1, 1));
    // Four buckets and the ledger.
    assert_eq!(a.entries_of(T), 5);
    // Back after eviction, the actor starts at the burst less its slot's debt: 30, not 60.
    assert!((a.tokens(T, U, Lane::Interactive, now) - 30.0).abs() < 1e-9);
    // The slot refills like a bucket: after half a period it holds no debt.
    assert!((a.tokens(T, U, Lane::Interactive, now + secs(30)) - 60.0).abs() < 1e-9);
    // Once every slot refilled, the next call to that class drops the ledger.
    let later = now + secs(31);
    assert_eq!(
        a.take(T, Actor::User(100), Lane::Interactive, 1, later),
        Ok(())
    );
    assert_eq!(a.stats().ledgers, 0);
}

#[test]
fn new_principals_cannot_shed_a_debt_by_churning() {
    let a = Allowance::new(AllowanceSettings {
        tenant_staff: 4,
        ..settings(60)
    });
    let now = Instant::now();
    // Every new user is driven to the floor, so every eviction moves a whole burst of debt.
    for user in 0..64 {
        let actor = Actor::User(user);
        if a.take(T, actor, Lane::Interactive, 1, now).is_ok() {
            a.settle(T, actor, Lane::Interactive, 1_000, now);
        }
    }
    // Every slot that took an evicted bucket is at the floor; a user hashed to such a slot starts
    // with nothing, and more churn never lifts it.
    let starts: Vec<f64> = (1_000..1_064)
        .map(|user| a.tokens(T, Actor::User(user), Lane::Interactive, now))
        .collect();
    assert!(starts.iter().any(|s| s.abs() < 1e-9), "{starts:?}");
    assert!(starts.iter().all(|s| *s <= 60.0));
    assert!(a.entries_of(T) <= 5);
}

#[test]
fn churn_in_another_tenant_leaves_a_tenant_below_its_share_alone() {
    let a = Allowance::new(AllowanceSettings {
        principals: 20,
        tenant_staff: 20,
        tenant_portal: 20,
        ..settings(60)
    });
    let now = Instant::now();
    // V holds three users, one of them in debt.
    for user in 1..=3 {
        assert_eq!(
            a.take(V, Actor::User(user), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    a.settle(V, Actor::User(1), Lane::Interactive, 100, now);
    let before: Vec<f64> = (1..=3)
        .map(|u| a.tokens(V, Actor::User(u), Lane::Interactive, now))
        .collect();
    // T churns thousands of principals, staff and portal.
    for n in 0..5_000 {
        let actor = if n % 2 == 0 {
            Actor::User(n)
        } else {
            Actor::Portal(n)
        };
        assert_eq!(a.take(T, actor, Lane::Interactive, 1, now), Ok(()));
        assert!(a.entries() <= 20);
    }
    let after: Vec<f64> = (1..=3)
        .map(|u| a.tokens(V, Actor::User(u), Lane::Interactive, now))
        .collect();
    assert_eq!(before, after, "V is at or below its share of 10: untouched");
    assert_eq!(a.entries_of(V), 3);
    // A new principal of V is admitted at once: room comes from T, the largest holder.
    assert_eq!(a.take(V, Actor::User(9), Lane::Interactive, 1, now), Ok(()));
    assert_eq!(a.entries_of(V), 4);
    assert!(a.entries() <= 20);
}

#[test]
fn a_portal_flood_never_evicts_staff() {
    let a = Allowance::new(AllowanceSettings {
        principals: 1_000,
        tenant_staff: 10,
        tenant_portal: 10,
        ..settings(60)
    });
    let now = Instant::now();
    for user in 1..=5 {
        assert_eq!(
            a.take(T, Actor::User(user), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    for account in 0..10_000 {
        assert_eq!(
            a.take(T, Actor::Portal(account), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    let stats = a.stats();
    assert_eq!(stats.staff, 5);
    assert_eq!(
        (stats.staff_evicted_clear, stats.staff_evicted_debt),
        (0, 0)
    );
    assert_eq!(stats.portal, 10);
    for user in 1..=5 {
        assert!((a.tokens(T, Actor::User(user), Lane::Interactive, now) - 59.0).abs() < 1e-9);
    }
}

#[test]
fn the_fair_share_is_the_bound_over_the_holders_within_the_caps() {
    let a = Allowance::new(AllowanceSettings {
        principals: 12,
        tenant_staff: 8,
        tenant_portal: 8,
        ..settings(60)
    });
    let now = Instant::now();
    // Alone, T may fill the bound (its share is 12, its caps 16).
    for user in 0..12 {
        assert_eq!(
            a.take(T, Actor::User(user), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    assert_eq!(a.entries_of(T), 8, "the staff cap of 8");
    for account in 0..12 {
        assert_eq!(
            a.take(T, Actor::Portal(account), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    assert_eq!(a.entries(), 12);
    // V arrives: the share is 6 each, and V takes from T until it holds 6.
    for user in 0..10 {
        assert_eq!(
            a.take(V, Actor::User(user), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    assert_eq!(a.entries(), 12);
    assert_eq!(a.entries_of(V), 6);
    assert_eq!(a.entries_of(T), 6);
}

#[test]
fn the_bound_holds_at_ten_times_its_capacity() {
    let a = Allowance::new(AllowanceSettings {
        principals: 100,
        tenant_staff: 30,
        tenant_portal: 30,
        ..settings(60)
    });
    let now = Instant::now();
    for n in 0..1_000_i64 {
        let tenant = TenantId(n % 7);
        let actor = match n % 3 {
            0 => Actor::User(n),
            1 => Actor::Portal(n),
            _ => Actor::Key {
                id: [u8::try_from(n % 256).unwrap_or(0); 12],
                per_minute: 10,
            },
        };
        // A new principal hashed to a ledger slot in debt may be refused: that is the debt's own.
        let taken = a.take(tenant, actor, Lane::Interactive, 1, now).is_ok();
        // Every third one in debt, so ledgers come and go too.
        if taken && n % 3 == 0 {
            a.settle(tenant, actor, Lane::Interactive, 500, now);
        }
        assert!(a.entries() <= 100, "{} at {n}", a.entries());
        let s = a.stats();
        assert_eq!(
            usize::try_from(s.staff + s.portal + s.ledgers).unwrap_or(usize::MAX),
            a.entries()
        );
    }
    // Every tenant keeps a share: seven tenants of a hundred entries.
    for t in 0..7 {
        assert!(a.entries_of(TenantId(t)) >= 1);
    }
}

#[test]
fn refilled_buckets_go_a_few_per_call() {
    let a = allowance(60);
    let now = Instant::now();
    for user in 0..8 {
        assert_eq!(
            a.take(T, Actor::User(user), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    assert_eq!(a.entries(), 8);
    let later = now + secs(2);
    assert_eq!(
        a.take(T, Actor::User(100), Lane::Interactive, 1, later),
        Ok(())
    );
    // Four refilled buckets dropped, one added.
    assert_eq!(a.entries(), 5);
    assert_eq!(
        a.take(T, Actor::User(100), Lane::Interactive, 1, later),
        Ok(())
    );
    assert_eq!(a.entries(), 1);
}

#[test]
fn settings_are_bounded_and_the_default_is_documented() {
    let a = Allowance::new(AllowanceSettings {
        per_minute: 0,
        job_per_minute: 0,
        principals: 1,
        tenant_staff: 1_000,
        tenant_portal: 0,
    });
    assert_eq!(
        a.settings(),
        AllowanceSettings {
            per_minute: 1,
            job_per_minute: 1,
            principals: MIN_ENTRIES,
            tenant_staff: MIN_ENTRIES,
            tenant_portal: MIN_ENTRIES,
        }
    );
    let d = AllowanceSettings::default();
    assert_eq!(
        (
            d.per_minute,
            d.job_per_minute,
            d.principals,
            d.tenant_staff,
            d.tenant_portal
        ),
        (1_200, 6_000, 100_000, 10_000, 10_000)
    );
    assert_eq!(format!("{a:?}"), "Allowance { .. }");
}

#[test]
fn a_poisoned_lock_still_counts() {
    let a = std::sync::Arc::new(allowance(2));
    let b = a.clone();
    let _ = std::thread::spawn(move || {
        let _held = b.state.lock();
        panic!("poisons the lock");
    })
    .join();
    let now = Instant::now();
    assert_eq!(a.take(T, U, Lane::Interactive, 1, now), Ok(()));
    assert!(a.settle(T, U, Lane::Interactive, 1, now).abs() < 1e-9);
    assert!(a.take(T, U, Lane::Interactive, 1, now).is_err());
}

#[test]
fn with_only_ledgers_left_the_largest_holders_ledger_makes_room() {
    let a = Allowance::new(AllowanceSettings {
        principals: 4,
        tenant_staff: 4,
        tenant_portal: 4,
        ..settings(60)
    });
    let now = Instant::now();
    {
        let mut s = a.lock();
        for t in [T, V] {
            s.change(t, |t| {
                t.staff.ledger = Some(Box::new(Ledger::new(now)));
                t.portal.ledger = Some(Box::new(Ledger::new(now)));
            });
        }
        assert_eq!((s.entries, s.stats.ledgers), (4, 4));
    }
    // A third tenant's first principal: no bucket anywhere to evict, so a ledger goes.
    assert_eq!(a.take(TenantId(3), U, Lane::Interactive, 1, now), Ok(()));
    let s = a.stats();
    assert_eq!((a.entries(), s.ledgers, s.staff), (4, 3, 1));
}

#[test]
fn with_the_bound_full_a_portal_flood_never_evicts_its_own_tenants_staff() {
    let a = Allowance::new(AllowanceSettings {
        principals: 12,
        tenant_staff: 10,
        tenant_portal: 10,
        ..settings(60)
    });
    let now = Instant::now();
    for user in 1..=4 {
        assert_eq!(
            a.take(V, Actor::User(user), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    for user in 1..=5 {
        assert_eq!(
            a.take(T, Actor::User(user), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    // Three portal accounts fill the bound with T above its share (8 of 6) and more staff than
    // portal buckets; every account after them evicts one of T's portal buckets, never its staff.
    for account in 0..1_000 {
        assert_eq!(
            a.take(T, Actor::Portal(account), Lane::Interactive, 1, now),
            Ok(())
        );
    }
    let stats = a.stats();
    assert_eq!((stats.staff, stats.portal), (9, 3));
    assert_eq!(
        (stats.staff_evicted_clear, stats.staff_evicted_debt),
        (0, 0)
    );
    assert_eq!(a.entries(), 12);
    for (tenant, users) in [(T, 5), (V, 4)] {
        for user in 1..=users {
            let left = a.tokens(tenant, Actor::User(user), Lane::Interactive, now);
            assert!((left - 59.0).abs() < 1e-9, "{left}");
        }
    }
}

#[test]
fn a_time_read_before_a_later_one_never_moves_a_bucket_back() {
    let a = Allowance::new(settings(60));
    let early = Instant::now();
    let late = early + Duration::from_secs(10);
    assert_eq!(a.take(T, U, Lane::Interactive, 1, late), Ok(()));
    // A settle whose time was read before the take's: charged, with no refill counted twice.
    assert!(a.settle(T, U, Lane::Interactive, 5, early).abs() < 1e-9);
    let left = a.tokens(T, U, Lane::Interactive, late);
    assert!((left - 54.0).abs() < 1e-9, "{left}");
}

#[test]
fn a_tenant_holding_only_its_debt_ledger_makes_room_from_another_holders_bucket() {
    let a = Allowance::new(AllowanceSettings {
        principals: 4,
        tenant_staff: 4,
        tenant_portal: 4,
        ..settings(60)
    });
    let now = Instant::now();
    // The largest tenant id, so it is the largest holder when every holder is at the share.
    let asking = TenantId(9);
    // User 1 deep in debt (one burst below zero), then user 2: user 1 is the least recently used.
    assert_eq!(
        a.take(asking, Actor::User(1), Lane::Interactive, 1, now),
        Ok(())
    );
    let _ = a.settle(asking, Actor::User(1), Lane::Interactive, 200, now);
    assert_eq!(
        a.take(asking, Actor::User(2), Lane::Interactive, 1, now),
        Ok(())
    );
    for other in [1, 2, 3] {
        assert_eq!(
            a.take(TenantId(other), U, Lane::Interactive, 1, now),
            Ok(())
        );
    }
    // The third other tenant pushed both of the asking tenant's buckets out: its debt is in its
    // ledger, and every holder is at the share of one.
    let held = a.stats();
    assert_eq!((a.entries(), held.ledgers, held.staff), (4, 1, 3));
    assert!(
        a.tokens(asking, Actor::User(1), Lane::Interactive, now)
            .abs()
            < 1e-9
    );
    // A portal account of the asking tenant: no bucket of its own to evict, so another holder's
    // bucket goes and its debt ledger stays.
    assert_eq!(
        a.take(asking, Actor::Portal(1), Lane::Interactive, 1, now),
        Ok(())
    );
    let after = a.stats();
    assert_eq!(
        (a.entries(), after.ledgers, after.staff, after.portal),
        (4, 1, 2, 1)
    );
    assert!(
        a.tokens(asking, Actor::User(1), Lane::Interactive, now)
            .abs()
            < 1e-9,
        "the debt was not shed"
    );
}
