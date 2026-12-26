use std::collections::HashSet;
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;

use super::{Barren, emptied, forget, mark, next_skip, passed, skipped, span};
use super::{DuePage, DueTenant, Resume, Served, advance, advance_half};
use super::{Next, Relist, RelistBudget, relist};
// Appended: the back-off to the first burial (#776).
use super::skip_cap;
use crate::worker::Admit;

fn t(id: i64) -> TenantId {
    TenantId(id)
}

fn set(ids: &[i64]) -> HashSet<TenantId> {
    ids.iter().map(|&i| t(i)).collect()
}

fn listed(ids: &[i64]) -> Vec<TenantId> {
    ids.iter().map(|&i| t(i)).collect()
}

#[test]
fn a_half_served_whole_takes_the_listings_marker() {
    let got = advance_half(
        Some(t(3)),
        Some(t(9)),
        &listed(&[5, 7, 1]),
        &set(&[1, 5, 7]),
    );
    assert_eq!(
        got,
        Some(t(9)),
        "past tenants it walked without listing them"
    );
    assert_eq!(advance_half(None, None, &[], &HashSet::new()), None);
}

#[test]
fn a_marker_never_passes_a_tenant_left_unserved() {
    // The walk after 3 went to the end and wrapped round to 2: order 5, 7, then 1, 2.
    let half =
        |served: &[i64]| advance_half(Some(t(3)), Some(t(2)), &listed(&[2, 7, 1, 5]), &set(served));
    assert_eq!(half(&[]), Some(t(3)), "the first was left: stay");
    assert_eq!(half(&[5]), Some(t(5)));
    assert_eq!(half(&[5, 7]), Some(t(7)));
    assert_eq!(half(&[5, 7, 1]), Some(t(1)), "wrapped round");
    assert_eq!(half(&[5, 1, 2]), Some(t(5)), "7 was left: stop before it");
    assert_eq!(half(&[5, 7, 1, 2]), Some(t(2)));
    // Without a marker the walk starts at the first tenant.
    assert_eq!(
        advance_half(None, Some(t(9)), &listed(&[4, 2]), &set(&[2])),
        Some(t(2))
    );
    assert_eq!(
        advance_half(None, Some(t(9)), &listed(&[4, 2]), &set(&[4])),
        None
    );
}

#[test]
fn a_marker_never_passes_its_own_halfs_answer() {
    // The lease walk stopped at 1100; the ready half listed 1200 and 1201, and 1201 was left. The
    // lease marker stays at 1100 (an expired lease at 1150 comes next round), never 1200.
    let listed = listed(&[1200, 1201]);
    let served = set(&[1200]);
    assert_eq!(
        advance_half(None, Some(t(1100)), &listed, &served),
        Some(t(1100)),
        "the lease half"
    );
    assert_eq!(
        advance_half(None, Some(t(1300)), &listed, &served),
        Some(t(1200)),
        "the ready half"
    );
    // A half that found no tenant keeps its answer, whatever the other halves listed.
    assert_eq!(advance_half(Some(t(5)), None, &listed, &served), None);
}

#[test]
fn each_half_moves_by_its_own_tenants() {
    let due = |tenant, ready, schedules| DueTenant {
        tenant: t(tenant),
        admit: Admit::All,
        ready,
        schedules,
    };
    let page = DuePage {
        tenants: vec![due(2, 1, 0), due(4, 0, 1), due(6, 3, 2)],
        resume: Resume {
            ready: Some(t(8)),
            leases: Some(t(7)),
            schedules: Some(t(6)),
        },
    };
    let before = Resume::default();
    // Everything served: every half takes the listing's marker.
    let all = Served {
        jobs: set(&[2, 6]),
        schedules: set(&[4, 6]),
    };
    assert_eq!(advance(before, &page, &all), page.resume);
    // Tenant 6 was at its share: its jobs and its schedules were left; tenant 4's schedules ran.
    let left = Served {
        jobs: set(&[2]),
        schedules: set(&[4]),
    };
    assert_eq!(
        advance(before, &page, &left),
        Resume {
            ready: Some(t(2)),
            leases: Some(t(2)),
            schedules: Some(t(4)),
        }
    );
    // Every slot taken before the first tenant: nothing moves.
    let none = Served::default();
    assert_eq!(advance(before, &page, &none), before);
}

// ── the back-off of a barren tenant's skip (#718) ──

const POLL: Duration = Duration::from_secs(1);
const MAX: Duration = Duration::from_mins(1);

/// Tenant 1 listed with `ready` due jobs and no due schedule.
fn due(ready: u32) -> DueTenant {
    DueTenant {
        tenant: t(1),
        admit: Admit::All,
        ready,
        schedules: 0,
    }
}

/// The length of tenant 1's skip, if any.
fn length(skips: &Barren) -> Option<Duration> {
    skips.skips.get(&1).map(|s| s.length)
}

#[test]
fn repeated_barren_visits_double_the_skip_up_to_its_limit() {
    let mut skips = Barren::default();
    let mut now = Instant::now();
    let mut seen = Vec::new();
    for _ in 0..9 {
        mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
        let skip = skips.skips.get(&1).copied();
        seen.push(skip.map(|s| s.length.as_secs()));
        // Skipped until its end, visited at it (the next barren visit), never lost.
        let Some(skip) = skip else {
            panic!("no skip after a barren visit");
        };
        assert_eq!(skip.until, now + skip.length);
        assert!(skipped(&mut skips, &due(10), now));
        assert!(skipped(
            &mut skips,
            &due(10),
            now + skip.length.saturating_sub(Duration::from_millis(1))
        ));
        assert!(!skipped(&mut skips, &due(10), skip.until));
        now = skip.until;
        forget(&mut skips, now, POLL, MAX);
    }
    let doubled: Vec<Option<u64>> = [1, 2, 4, 8, 16, 32, 60, 60, 60]
        .into_iter()
        .map(Some)
        .collect();
    assert_eq!(seen, doubled);
    // At its limits: the longest skip at its least (1 ms, below the poll) gives one poll each
    // time, the back-off off; at its most (an hour) the doubling reaches it.
    assert_eq!(next_skip(None, POLL, Duration::from_millis(1)), POLL);
    assert_eq!(next_skip(Some(POLL), POLL, Duration::from_millis(1)), POLL);
    let hour = crate::MAX_BARREN_SKIP;
    assert_eq!(next_skip(Some(Duration::from_secs(2048)), POLL, hour), hour);
    assert_eq!(next_skip(Some(hour), POLL, hour), hour);
    assert_eq!(next_skip(Some(Duration::MAX), POLL, hour), hour);
}

#[test]
fn more_due_jobs_listed_end_the_skip_and_start_the_back_off_over() {
    let mut skips = Barren::default();
    let now = Instant::now();
    for _ in 0..3 {
        mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    }
    assert_eq!(length(&skips), Some(Duration::from_secs(4)));
    // Fewer or as many due jobs: still skipped (a job left, or nothing new).
    assert!(skipped(&mut skips, &due(10), now));
    assert!(skipped(&mut skips, &due(9), now));
    // One more (a job enqueued for it since): visited now, the skip gone.
    assert!(!skipped(&mut skips, &due(11), now));
    assert_eq!(length(&skips), None);
    // That visit finds nothing either: one poll again, not eight seconds.
    mark(&mut skips, &due(11), true, now, POLL, (MAX, None));
    assert_eq!(length(&skips), Some(POLL));
    assert_eq!(skips.skips.get(&1).map(|s| s.ready), Some(11));
}

#[test]
fn a_visit_that_finds_work_or_is_starved_is_never_skipped() {
    let mut skips = Barren::default();
    let now = Instant::now();
    for _ in 0..4 {
        mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    }
    assert_eq!(length(&skips), Some(Duration::from_secs(8)));
    // Not barren (it leased, buried or enqueued, or got fewer effect slots than it wanted): no
    // skip, and the next barren visit starts at one poll.
    mark(&mut skips, &due(10), false, now, POLL, (MAX, None));
    assert!(!skipped(&mut skips, &due(10), now));
    assert_eq!(length(&skips), None);
    mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    assert_eq!(length(&skips), Some(POLL));
    // Another tenant's skip is its own.
    assert!(!skipped(
        &mut skips,
        &DueTenant {
            tenant: t(2),
            ..due(10)
        },
        now
    ));
}

#[test]
fn an_ended_skip_is_kept_for_the_longest_skip_then_forgotten() {
    let mut skips = Barren::default();
    let now = Instant::now();
    mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    let until = now + Duration::from_secs(2);
    // Ended, but kept: a late visit still doubles it.
    forget(
        &mut skips,
        until + MAX.saturating_sub(Duration::from_millis(1)),
        POLL,
        MAX,
    );
    assert_eq!(length(&skips), Some(Duration::from_secs(2)));
    let late = until + Duration::from_secs(30);
    assert!(!skipped(&mut skips, &due(10), late));
    mark(&mut skips, &due(10), true, late, POLL, (MAX, None));
    assert_eq!(length(&skips), Some(Duration::from_secs(4)));
    // Not visited for the longest skip after it ended: forgotten, the next one starts over.
    forget(&mut skips, late + Duration::from_secs(4) + MAX, POLL, MAX);
    assert!(skips.skips.is_empty());
    mark(&mut skips, &due(10), true, late, POLL, (MAX, None));
    assert_eq!(length(&skips), Some(POLL));
}

#[test]
fn the_skip_keeps_the_fewest_due_jobs_seen() {
    let mut skips = Barren::default();
    let now = Instant::now();
    mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    // Another worker leased six of them: still skipped, the count kept lowered to four.
    assert!(skipped(&mut skips, &due(4), now));
    assert_eq!(skips.skips.get(&1).map(|s| s.ready), Some(4));
    // A job enqueued after that shows five, fewer than the ten of the barren visit: visited now.
    assert!(!skipped(&mut skips, &due(5), now));
    assert_eq!(length(&skips), None);
}

#[test]
fn a_tenant_at_the_listings_count_cap_is_never_backed_off() {
    let cap = zn_sql::across::READY_CAP;
    let mut skips = Barren::default();
    let now = Instant::now();
    // Its count cannot rise, so a job enqueued for it must not wait out a long skip: one poll
    // each time.
    for _ in 0..5 {
        mark(&mut skips, &due(cap), true, now, POLL, (MAX, None));
        assert_eq!(length(&skips), Some(POLL));
    }
    // One below the cap can still show a new job: backed off as any other, doubling from the
    // one-poll skip the cap left (2, 4, 8 s).
    for _ in 0..3 {
        mark(&mut skips, &due(cap - 1), true, now, POLL, (MAX, None));
    }
    assert_eq!(length(&skips), Some(Duration::from_secs(8)));
}

#[test]
fn ended_skips_are_walked_at_most_once_a_poll() {
    let mut skips = Barren::default();
    let now = Instant::now();
    // The first walk runs at once.
    assert_eq!(forget(&mut skips, now, POLL, MAX), Some(0));
    assert_eq!(skips.forgot, Some(now));
    mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    let gone = now + POLL + MAX;
    // Past its end and the longest skip, but within a poll of the last walk: no walk, kept. (Far
    // more than a poll after `now` here, so set the last walk just before.)
    skips.forgot = gone.checked_sub(Duration::from_millis(1));
    assert_eq!(
        forget(&mut skips, gone, POLL, MAX),
        None,
        "no walk, no count"
    );
    assert_eq!(length(&skips), Some(POLL));
    // A poll after the last walk: walked, dropped.
    let next = gone + POLL;
    assert_eq!(forget(&mut skips, next, POLL, MAX), Some(0));
    assert!(skips.skips.is_empty());
    assert_eq!(skips.forgot, Some(next));
}

// ── another admission or a due set left empty ends the skip (#732) ──

/// Tenant 1 listed with `ready` due jobs, held or suspended (framework work only).
fn held(ready: u32) -> DueTenant {
    DueTenant {
        admit: Admit::FrameworkOnly,
        ..due(ready)
    }
}

#[test]
fn another_admission_ends_the_skip_and_starts_the_back_off_over() {
    let mut skips = Barren::default();
    let now = Instant::now();
    // Held, its module jobs leased by nobody: backed off to 4 s.
    for _ in 0..3 {
        mark(&mut skips, &held(10), true, now, POLL, (MAX, None));
    }
    assert_eq!(length(&skips), Some(Duration::from_secs(4)));
    assert!(skipped(&mut skips, &held(10), now));
    // Released (or the admission view read again): the same count, visited now, the skip gone.
    assert!(!skipped(&mut skips, &due(10), now));
    assert_eq!(length(&skips), None);
    // The other way round too: skipped while admitted, held since.
    mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    assert!(skipped(&mut skips, &due(10), now));
    assert!(!skipped(&mut skips, &held(10), now));
    assert_eq!(length(&skips), None);
    // A barren visit under another admission than its skip's (a due schedule's visit, which never
    // asks whether it is skipped) starts the back-off over at one poll, and keeps the new one.
    for _ in 0..3 {
        mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    }
    assert_eq!(length(&skips), Some(Duration::from_secs(4)));
    mark(&mut skips, &held(10), true, now, POLL, (MAX, None));
    assert_eq!(length(&skips), Some(POLL));
    assert_eq!(
        skips.skips.get(&1).map(|s| s.admit),
        Some(Admit::FrameworkOnly)
    );
    mark(&mut skips, &held(10), true, now, POLL, (MAX, None));
    assert_eq!(length(&skips), Some(Duration::from_secs(2)));
}

/// `tenants` backed off with ten due jobs each, as of `now`.
fn backed_off(tenants: &[i64], now: Instant) -> Barren {
    let mut skips = Barren::default();
    for &id in tenants {
        let d = DueTenant {
            tenant: t(id),
            ..due(10)
        };
        mark(&mut skips, &d, true, now, POLL, (MAX, None));
        mark(&mut skips, &d, true, now, POLL, (MAX, None));
    }
    skips
}

/// The fewest count each skip keeps, by tenant.
fn counts(skips: &Barren) -> Vec<(i64, u32)> {
    skips.skips.iter().map(|(&id, s)| (id, s.ready)).collect()
}

/// A page listing `tenants` with `ready` due jobs each, its halves stopped at `resume`.
fn page(tenants: &[(i64, u32)], resume: Resume) -> DuePage {
    DuePage {
        tenants: tenants
            .iter()
            .map(|&(id, ready)| DueTenant {
                tenant: t(id),
                admit: Admit::All,
                ready,
                schedules: 0,
            })
            .collect(),
        resume,
    }
}

#[test]
fn a_tenant_both_job_halves_walked_past_unlisted_keeps_no_due_job() {
    let now = Instant::now();
    let mut skips = backed_off(&[1], now);
    // Its ten due jobs all left the set (another worker leased them): no job row is due anywhere,
    // so neither job half found a tenant. Its count drops to 0 ...
    emptied(
        &mut skips,
        Resume::default(),
        &DuePage::default(),
        Instant::now(),
    );
    assert_eq!(counts(&skips), [(1, 0)]);
    // ... so one job enqueued for it since is one more: visited now, the skip gone.
    assert!(!skipped(&mut skips, &due(1), now));
    assert_eq!(length(&skips), None);
    // Without the drop, one due job is fewer than the ten of its barren visit: still skipped.
    let mut kept = backed_off(&[1], now);
    assert!(skipped(&mut kept, &due(1), now));
}

#[test]
fn a_tenant_listed_or_not_walked_by_both_halves_keeps_its_count() {
    let now = Instant::now();
    let walked_all = Resume {
        ready: Some(t(9)),
        leases: Some(t(9)),
        schedules: None,
    };
    // Listed with due jobs: its count is the listing's to lower ([`skipped`]), never 0.
    let mut skips = backed_off(&[1, 2], now);
    emptied(
        &mut skips,
        Resume::default(),
        &page(&[(1, 4)], walked_all),
        Instant::now(),
    );
    assert_eq!(counts(&skips), [(1, 10), (2, 0)]);
    // Listed for a due schedule only (no due job): walked past, so 0 like an unlisted one.
    let mut skips = backed_off(&[1], now);
    let mut scheduled = page(&[(1, 0)], walked_all);
    scheduled.tenants[0].schedules = 1;
    emptied(&mut skips, Resume::default(), &scheduled, Instant::now());
    assert_eq!(counts(&skips), [(1, 0)]);
    // The ready half walked past it but the lease half stopped before it: an expired lease of its
    // may still count, so it keeps its count; and the other way round.
    for resume in [
        Resume {
            ready: Some(t(9)),
            leases: Some(t(0)),
            schedules: None,
        },
        Resume {
            ready: Some(t(0)),
            leases: Some(t(9)),
            schedules: None,
        },
    ] {
        let mut skips = backed_off(&[1], now);
        emptied(
            &mut skips,
            Resume::default(),
            &page(&[], resume),
            Instant::now(),
        );
        assert_eq!(counts(&skips), [(1, 10)], "{resume:?}");
    }
}

#[test]
fn only_the_skips_inside_the_walked_range_drop_to_zero() {
    let now = Instant::now();
    let tenants = [1, 2, 3, 4, 5, 6, 7];
    // Both halves walked after 3 up to 5: 4 and 5 only.
    let mut skips = backed_off(&tenants, now);
    let before = Resume {
        ready: Some(t(3)),
        leases: Some(t(3)),
        schedules: None,
    };
    let resume = Resume {
        ready: Some(t(5)),
        leases: Some(t(5)),
        schedules: None,
    };
    emptied(&mut skips, before, &page(&[], resume), Instant::now());
    assert_eq!(
        counts(&skips),
        [(1, 10), (2, 10), (3, 10), (4, 0), (5, 0), (6, 10), (7, 10)]
    );
    // After 5, to the end and round to 2: 6, 7, then 1, 2; never 3, 4 or 5 again.
    let mut skips = backed_off(&tenants, now);
    let before = Resume {
        ready: Some(t(5)),
        leases: Some(t(5)),
        schedules: None,
    };
    let resume = Resume {
        ready: Some(t(2)),
        leases: Some(t(2)),
        schedules: None,
    };
    emptied(&mut skips, before, &page(&[], resume), Instant::now());
    assert_eq!(
        counts(&skips),
        [(1, 0), (2, 0), (3, 10), (4, 10), (5, 10), (6, 0), (7, 0)]
    );
    // Round to the marker itself: every tenant.
    let mut skips = backed_off(&tenants, now);
    emptied(&mut skips, before, &page(&[], before), Instant::now());
    assert!(counts(&skips).iter().all(|&(_, n)| n == 0));
    // From the start (no marker) to 3: 1 to 3. The lease half walked after 2 to 6: 3 is in both.
    let mut skips = backed_off(&tenants, now);
    let before = Resume {
        ready: None,
        leases: Some(t(2)),
        schedules: None,
    };
    let resume = Resume {
        ready: Some(t(3)),
        leases: Some(t(6)),
        schedules: None,
    };
    emptied(&mut skips, before, &page(&[], resume), Instant::now());
    assert_eq!(
        counts(&skips),
        [(1, 10), (2, 10), (3, 0), (4, 10), (5, 10), (6, 10), (7, 10)]
    );
}

#[test]
fn a_half_walks_past_the_ids_of_its_order() {
    let ids = [i64::MIN + 1, 1, 3, 5, 9, i64::MAX];
    let walked = |before: Option<i64>, answer: Option<i64>| -> Vec<i64> {
        ids.iter()
            .copied()
            .filter(|&id| passed(before.map(t), answer.map(t), id))
            .collect()
    };
    assert_eq!(walked(None, None), ids, "no row of its state: every id");
    assert_eq!(walked(Some(3), None), ids);
    assert_eq!(walked(None, Some(3)), [i64::MIN + 1, 1, 3]);
    assert_eq!(walked(Some(3), Some(9)), [5, 9]);
    assert_eq!(walked(Some(5), Some(1)), [i64::MIN + 1, 1, 9, i64::MAX]);
    assert_eq!(walked(Some(5), Some(5)), ids, "round to its marker");
    assert_eq!(walked(Some(i64::MAX), Some(1)), [i64::MIN + 1, 1]);
    // Its span, the ids it walked past: emptied() reads the narrower half's.
    let all: u128 = 1 << 64;
    let spans = |before: Option<i64>, answer: Option<i64>| span(before.map(t), answer.map(t));
    assert_eq!(spans(None, None), all);
    assert_eq!(spans(Some(3), None), all);
    assert_eq!(spans(Some(5), Some(5)), all, "round to its marker");
    assert_eq!(spans(Some(3), Some(9)), 6);
    assert_eq!(spans(None, Some(i64::MIN)), 1);
    assert_eq!(spans(None, Some(i64::MAX)), all);
    assert_eq!(spans(Some(5), Some(1)), all - 4);
    assert_eq!(spans(Some(i64::MAX), Some(i64::MIN)), 1);
}

#[test]
fn a_whole_ready_half_reads_only_the_lease_halfs_range() {
    let now = Instant::now();
    let tenants = [1, 2, 3, 4, 5, 6, 7];
    // No ready row anywhere (the ready half walked every id); the lease half walked after 3 to 5.
    let mut skips = backed_off(&tenants, now);
    let before = Resume {
        ready: Some(t(6)),
        leases: Some(t(3)),
        schedules: None,
    };
    let resume = Resume {
        ready: None,
        leases: Some(t(5)),
        schedules: None,
    };
    emptied(&mut skips, before, &page(&[], resume), Instant::now());
    assert_eq!(
        counts(&skips),
        [(1, 10), (2, 10), (3, 10), (4, 0), (5, 0), (6, 10), (7, 10)]
    );
}

#[test]
fn the_walk_counts_the_skips_not_yet_ended() {
    let mut skips = Barren::default();
    let now = Instant::now();
    // Tenant 1 skipped from now (one poll), tenant 2 skipped long ago: ended, kept until `MAX`.
    mark(&mut skips, &due(10), true, now, POLL, (MAX, None));
    skips.skips.insert(
        2,
        super::Skip {
            until: now,
            length: POLL,
            ready: 1,
            admit: Admit::All,
            past_max: None,
            capped: false,
        },
    );
    assert_eq!(forget(&mut skips, now, POLL, MAX), Some(1));
    assert_eq!(
        skips.skips.len(),
        2,
        "an ended skip stays until MAX past its end"
    );
}

// ── a page of skipped tenants lists again at once (#733) ──

const PAGE_POLL: Duration = Duration::from_secs(1);

/// A listing of the job halves from `before` to `answer` (the same for both halves).
fn listing(skips_only: bool, full: bool, before: Option<i64>, answer: Option<i64>) -> Relist {
    Relist {
        skips_only,
        full,
        before: [before.map(t); 2],
        answer: [answer.map(t); 2],
    }
}

/// The decisions for listings in a row at `now`, the cap `max`: one chain, the first decision right
/// after the loop's wait.
fn decide(budget: &mut RelistBudget, now: Instant, max: u32, listings: &[Relist]) -> Vec<Next> {
    listings
        .iter()
        .enumerate()
        .map(|(i, r)| relist(budget, Some(r), now, PAGE_POLL, max, i == 0))
        .collect()
}

#[test]
fn a_full_page_of_skips_lists_again_and_nothing_else_does() {
    let now = Instant::now();
    let mut budget = RelistBudget::default();
    assert_eq!(
        decide(
            &mut budget,
            now,
            10,
            &[listing(true, true, None, Some(100))]
        ),
        [Next::Relist]
    );
    // A visit, a tenant at its share, a due schedule or a full break: not all skips. An empty
    // page is never all skips either (`Relist::of`).
    for r in [
        listing(false, true, Some(100), Some(200)),
        listing(true, false, Some(100), Some(150)),
    ] {
        let mut budget = RelistBudget::default();
        assert_eq!(decide(&mut budget, now, 10, &[r]), [Next::Wait], "{r:?}");
    }
    assert_eq!(
        relist(&mut RelistBudget::default(), None, now, PAGE_POLL, 10, true),
        Next::Wait,
        "nothing listed: an error, a timeout or no free slot"
    );
}

#[test]
fn a_page_short_of_the_page_size_never_lists_again() {
    let page = DuePage {
        tenants: (1..=99)
            .map(|i| DueTenant {
                tenant: t(i),
                admit: Admit::All,
                ready: 1,
                schedules: 0,
            })
            .collect(),
        resume: Resume::default(),
    };
    let short = Relist::of(Resume::default(), &page, true, 100);
    assert!(!short.full);
    assert!(Relist::of(Resume::default(), &page, true, 99).full);
    // Schedule-only tenants are not job tenants.
    let mut only = page.clone();
    for d in &mut only.tenants {
        d.ready = 0;
        d.schedules = 1;
    }
    assert!(!Relist::of(Resume::default(), &only, true, 99).full);
    let mut budget = RelistBudget::default();
    assert_eq!(
        decide(&mut budget, Instant::now(), 10, &[short]),
        [Next::Wait]
    );
}

#[test]
fn the_series_stops_once_both_halves_walked_round() {
    let now = Instant::now();
    // From the first tenant (`None`): 1..100, 100..200, then a wrap to 50.
    let mut budget = RelistBudget::default();
    let got = decide(
        &mut budget,
        now,
        100,
        &[
            listing(true, true, None, Some(100)),
            listing(true, true, Some(100), Some(200)),
            listing(true, true, Some(200), Some(50)),
        ],
    );
    assert_eq!(got, [Next::Relist, Next::Relist, Next::Wait]);
    // From marker 150: 150..250, then 250..160 passes 150 again.
    let mut budget = RelistBudget::default();
    let got = decide(
        &mut budget,
        now,
        100,
        &[
            listing(true, true, Some(150), Some(250)),
            listing(true, true, Some(250), Some(160)),
        ],
    );
    assert_eq!(got, [Next::Relist, Next::Wait]);
    // A wrap inside one listing (from 150 round to 140), caught by the next one: at most one
    // listing past a full wrap.
    let mut budget = RelistBudget::default();
    let got = decide(
        &mut budget,
        now,
        100,
        &[
            listing(true, true, Some(150), Some(140)),
            listing(true, true, Some(140), Some(240)),
        ],
    );
    assert_eq!(got, [Next::Relist, Next::Wait]);
    // A `None` answer walked every id.
    let mut budget = RelistBudget::default();
    let got = decide(
        &mut budget,
        now,
        100,
        &[
            listing(true, true, Some(10), Some(110)),
            listing(true, true, Some(110), None),
        ],
    );
    assert_eq!(got, [Next::Relist, Next::Wait]);
}

#[test]
fn one_half_not_yet_round_keeps_the_series_going() {
    let now = Instant::now();
    let mut budget = RelistBudget::default();
    // The lease half has no row (`None`, wrapped from the second listing); the ready half walks on.
    let half = |before: i64, answer: i64| Relist {
        skips_only: true,
        full: true,
        before: [Some(t(before)), None],
        answer: [Some(t(answer)), None],
    };
    let got = decide(
        &mut budget,
        now,
        100,
        &[half(0, 100), half(100, 200), half(200, 300), half(300, 5)],
    );
    assert_eq!(got, [Next::Relist, Next::Relist, Next::Relist, Next::Wait]);
}

#[test]
fn the_budget_refills_a_poll_after_its_last_refill_only() {
    let now = Instant::now();
    let mut budget = RelistBudget::default();
    let walk = |i: i64| listing(true, true, Some(i * 100), Some((i + 1) * 100));
    assert_eq!(
        decide(&mut budget, now, 2, &[walk(0), walk(1), walk(2)]),
        [Next::Relist, Next::Relist, Next::Capped]
    );
    // Calls within the poll (job ends, wakes) never refill it.
    let soon = now + Duration::from_millis(999);
    assert_eq!(decide(&mut budget, soon, 2, &[walk(3)]), [Next::Capped]);
    // A poll after the refill: a new budget and a new series.
    let later = now + PAGE_POLL;
    assert_eq!(
        decide(&mut budget, later, 2, &[walk(4), walk(5), walk(6)]),
        [Next::Relist, Next::Relist, Next::Capped]
    );
    assert_eq!(budget.refilled, Some(later));
    assert_eq!(budget.start, [Some(t(400)); 2]);
}

#[test]
fn the_cap_is_checked_at_zero_one_and_ten() {
    let now = Instant::now();
    let walk = |i: i64| listing(true, true, Some(i * 100), Some((i + 1) * 100));
    let run = |max: u32| {
        let mut budget = RelistBudget::default();
        let all: Vec<Relist> = (0..12).map(walk).collect();
        decide(&mut budget, now, max, &all)
    };
    assert!(
        run(0).iter().all(|&n| n == Next::Wait),
        "0: off, never capped"
    );
    let one = run(1);
    assert_eq!(one[..2], [Next::Relist, Next::Capped]);
    let ten = run(10);
    assert!(ten[..10].iter().all(|&n| n == Next::Relist), "{ten:?}");
    assert_eq!(ten[10..], [Next::Capped, Next::Capped]);
}

#[test]
fn a_page_with_a_visit_starts_the_series_over() {
    let now = Instant::now();
    let mut budget = RelistBudget::default();
    // From the first tenant round past the end: the walk passed its start (`None`).
    let got = decide(
        &mut budget,
        now,
        100,
        &[
            listing(true, true, None, Some(100)),
            listing(true, true, Some(100), Some(20)),
        ],
    );
    assert_eq!(got, [Next::Relist, Next::Wait]);
    // A page with a visit ends that series; the skipped pages after it start a new one from 50.
    let got = decide(
        &mut budget,
        now,
        100,
        &[
            listing(false, true, Some(20), Some(50)),
            listing(true, true, Some(50), Some(150)),
            listing(true, true, Some(150), Some(40)),
            listing(true, true, Some(40), Some(60)),
        ],
    );
    assert_eq!(got, [Next::Wait, Next::Relist, Next::Relist, Next::Wait]);
    assert_eq!(budget.start, [Some(t(50)); 2]);
    assert_eq!(budget.used, 3, "one budget for the poll across both series");
}

#[test]
fn a_chain_never_crosses_a_refill() {
    let now = Instant::now();
    let mut budget = RelistBudget::default();
    let walk = |i: i64| listing(true, true, Some(i * 100), Some((i + 1) * 100));
    assert_eq!(
        relist(&mut budget, Some(&walk(0)), now, PAGE_POLL, 2, true),
        Next::Relist
    );
    // Its listings took longer than the poll: the chain goes on with the budget it had, and is
    // capped instead of refilled (#772).
    let late = now + PAGE_POLL * 2;
    assert_eq!(
        relist(&mut budget, Some(&walk(1)), late, PAGE_POLL, 2, false),
        Next::Relist
    );
    assert_eq!(
        relist(&mut budget, Some(&walk(2)), late, PAGE_POLL, 2, false),
        Next::Capped
    );
    assert_eq!(budget.refilled, Some(now));
    // The first decision after the next wait refills it.
    assert_eq!(
        relist(&mut budget, Some(&walk(3)), late, PAGE_POLL, 2, true),
        Next::Relist
    );
    assert_eq!(budget.refilled, Some(late));
}

// ── a tenant whose due jobs are all of kinds no worker here runs (#776) ──

#[test]
fn the_skip_cap_is_the_longest_skip_or_the_first_burial_whichever_is_later() {
    let burial = Duration::from_secs(3500);
    assert_eq!(skip_cap(MAX, None), MAX);
    assert_eq!(skip_cap(MAX, Some(burial)), burial);
    // A burial sooner than the longest skip never shortens it.
    assert_eq!(skip_cap(MAX, Some(Duration::ZERO)), MAX);
    assert_eq!(skip_cap(MAX, Some(MAX)), MAX);
}

#[test]
fn a_tenant_with_only_unrun_kinds_backs_off_to_its_first_burial_and_starts_over_on_more() {
    let burial = Duration::from_secs(3500);
    let mut skips = Barren::default();
    let mut now = Instant::now();
    let mut seen = Vec::new();
    for _ in 0..14 {
        mark(&mut skips, &due(10), true, now, POLL, (MAX, Some(burial)));
        let Some(skip) = skips.skips.get(&1).copied() else {
            panic!("no skip after a barren visit");
        };
        seen.push(skip.length.as_secs());
        assert!(skipped(&mut skips, &due(10), now));
        now = skip.until;
        forget(&mut skips, now, POLL, MAX);
    }
    // Past the longest skip of a minute, up to the burial, never past it.
    assert_eq!(
        seen,
        [
            1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 3500, 3500
        ]
    );
    // A job enqueued since (one more due job): visited at once, and the back-off starts over.
    assert!(!skipped(&mut skips, &due(11), now));
    assert_eq!(length(&skips), None);
    mark(&mut skips, &due(11), true, now, POLL, (MAX, Some(burial)));
    assert_eq!(length(&skips), Some(POLL));
    // Another admission ends it too.
    assert!(!skipped(&mut skips, &held(11), now));
    assert_eq!(length(&skips), None);
    // A visit that saw a due job of the worker's own kinds (no burial time) is held to the minute
    // again, even after a long skip.
    for _ in 0..12 {
        mark(&mut skips, &due(11), true, now, POLL, (MAX, Some(burial)));
    }
    assert_eq!(length(&skips), Some(Duration::from_secs(2048)));
    mark(&mut skips, &due(11), true, now, POLL, (MAX, None));
    assert_eq!(length(&skips), Some(MAX));
}

// ── a drop of the due count cuts a skip past the longest one (review of #790) ──

/// Tenant 1 skipped to the burial (`burial` away), its skip as of `now`.
fn to_the_burial(skips: &mut Barren, now: Instant, burial: Duration) -> super::Skip {
    for _ in 0..13 {
        mark(skips, &due(10), true, now, POLL, (MAX, Some(burial)));
    }
    let Some(skip) = skips.skips.get(&1).copied() else {
        panic!("no skip after a barren visit");
    };
    assert_eq!(skip.length, burial);
    assert_eq!(skip.past_max, Some(MAX));
    skip
}

#[test]
fn fewer_due_jobs_listed_cut_a_skip_past_the_longest_one_and_hold_the_next_to_it() {
    let burial = Duration::from_secs(3500);
    let mut skips = Barren::default();
    let now = Instant::now();
    to_the_burial(&mut skips, now, burial);
    // Another worker leased one of its ten due jobs: the listing shows nine. Still skipped, but
    // the skip now ends at most the longest skip from then.
    let later = now + Duration::from_secs(10);
    assert!(skipped(&mut skips, &due(9), later));
    let Some(skip) = skips.skips.get(&1).copied() else {
        panic!("the skip was dropped");
    };
    assert_eq!(skip.until, later + MAX);
    assert!(skip.capped);
    assert_eq!(skip.past_max, None);
    // A job enqueued as another is leased (one in, one out): the listing still shows nine, so the
    // skip goes on, and ends within the longest skip of the drop, never at the burial.
    assert!(skipped(
        &mut skips,
        &due(9),
        later + MAX.saturating_sub(POLL)
    ));
    assert!(!skipped(&mut skips, &due(9), later + MAX));
    // A second drop cuts nothing more.
    assert!(!skipped(&mut skips, &due(8), later + MAX));
    assert_eq!(skips.skips.get(&1).map(|s| s.until), Some(later + MAX));
    // The next barren visit is held to the longest skip once, then doubles to the burial again.
    mark(
        &mut skips,
        &due(8),
        true,
        later + MAX,
        POLL,
        (MAX, Some(burial)),
    );
    assert_eq!(length(&skips), Some(MAX));
    assert_eq!(skips.skips.get(&1).map(|s| s.capped), Some(false));
    mark(
        &mut skips,
        &due(8),
        true,
        later + MAX,
        POLL,
        (MAX, Some(burial)),
    );
    assert_eq!(length(&skips), Some(2 * MAX));
}

#[test]
fn a_walk_that_lowers_the_count_to_zero_cuts_a_skip_past_the_longest_one() {
    let burial = Duration::from_secs(3500);
    let mut skips = Barren::default();
    let now = Instant::now();
    let skip = to_the_burial(&mut skips, now, burial);
    assert_eq!(skip.until, now + burial);
    // Both halves walked past it unlisted (its due jobs all leased elsewhere): count 0, cut.
    let later = now + Duration::from_secs(5);
    emptied(&mut skips, Resume::default(), &DuePage::default(), later);
    assert_eq!(counts(&skips), [(1, 0)]);
    assert_eq!(skips.skips.get(&1).map(|s| s.until), Some(later + MAX));
    // A skip within the longest one is never cut, only lowered.
    let mut short = backed_off(&[1], now);
    let until = short.skips.get(&1).map(|s| s.until);
    emptied(&mut short, Resume::default(), &DuePage::default(), later);
    assert_eq!(short.skips.get(&1).map(|s| s.until), until);
    assert_eq!(short.skips.get(&1).map(|s| s.capped), Some(false));
}

#[test]
fn a_cut_never_lengthens_a_skip_ending_sooner() {
    let mut skip = super::Skip {
        until: Instant::now(),
        length: Duration::from_secs(3500),
        ready: 3,
        admit: Admit::All,
        past_max: Some(MAX),
        capped: false,
    };
    let until = skip.until;
    super::cut(&mut skip, until);
    assert_eq!(skip.until, until);
    assert!(skip.capped);
}

#[test]
fn the_backed_off_gauge_never_reads_above_the_tenants_kept() {
    let now = Instant::now();
    let mut skips = backed_off(&[1, 2], now);
    // The walk counts both skips as backed off.
    skips.backed_off = forget(&mut skips, now, POLL, MAX).unwrap_or_default();
    assert_eq!(super::gauges(&skips), (2, 2));
    // A visit of tenant 1 finds work: its skip goes; both gauges read 1 before the next walk.
    mark(&mut skips, &due(10), false, now, POLL, (MAX, None));
    assert_eq!(skips.backed_off, 2);
    assert_eq!(super::gauges(&skips), (1, 1));
}
