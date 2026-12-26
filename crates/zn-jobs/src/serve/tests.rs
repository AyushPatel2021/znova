use std::collections::HashSet;
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;

use super::{Barren, forget, mark, next_skip, skipped};
use super::{DuePage, DueTenant, Resume, Served, advance, advance_half};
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
    skips.skips.get(&t(1)).map(|s| s.length)
}

#[test]
fn repeated_barren_visits_double_the_skip_up_to_its_limit() {
    let mut skips = Barren::default();
    let mut now = Instant::now();
    let mut seen = Vec::new();
    for _ in 0..9 {
        mark(&mut skips, &due(10), true, now, POLL, MAX);
        let skip = skips.skips.get(&t(1)).copied();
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
        mark(&mut skips, &due(10), true, now, POLL, MAX);
    }
    assert_eq!(length(&skips), Some(Duration::from_secs(4)));
    // Fewer or as many due jobs: still skipped (a job left, or nothing new).
    assert!(skipped(&mut skips, &due(10), now));
    assert!(skipped(&mut skips, &due(9), now));
    // One more (a job enqueued for it since): visited now, the skip gone.
    assert!(!skipped(&mut skips, &due(11), now));
    assert_eq!(length(&skips), None);
    // That visit finds nothing either: one poll again, not eight seconds.
    mark(&mut skips, &due(11), true, now, POLL, MAX);
    assert_eq!(length(&skips), Some(POLL));
    assert_eq!(skips.skips.get(&t(1)).map(|s| s.ready), Some(11));
}

#[test]
fn a_visit_that_finds_work_or_is_starved_is_never_skipped() {
    let mut skips = Barren::default();
    let now = Instant::now();
    for _ in 0..4 {
        mark(&mut skips, &due(10), true, now, POLL, MAX);
    }
    assert_eq!(length(&skips), Some(Duration::from_secs(8)));
    // Not barren (it leased, buried or enqueued, or got fewer effect slots than it wanted): no
    // skip, and the next barren visit starts at one poll.
    mark(&mut skips, &due(10), false, now, POLL, MAX);
    assert!(!skipped(&mut skips, &due(10), now));
    assert_eq!(length(&skips), None);
    mark(&mut skips, &due(10), true, now, POLL, MAX);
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
    mark(&mut skips, &due(10), true, now, POLL, MAX);
    mark(&mut skips, &due(10), true, now, POLL, MAX);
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
    mark(&mut skips, &due(10), true, late, POLL, MAX);
    assert_eq!(length(&skips), Some(Duration::from_secs(4)));
    // Not visited for the longest skip after it ended: forgotten, the next one starts over.
    forget(&mut skips, late + Duration::from_secs(4) + MAX, POLL, MAX);
    assert!(skips.skips.is_empty());
    mark(&mut skips, &due(10), true, late, POLL, MAX);
    assert_eq!(length(&skips), Some(POLL));
}

#[test]
fn the_skip_keeps_the_fewest_due_jobs_seen() {
    let mut skips = Barren::default();
    let now = Instant::now();
    mark(&mut skips, &due(10), true, now, POLL, MAX);
    mark(&mut skips, &due(10), true, now, POLL, MAX);
    // Another worker leased six of them: still skipped, the count kept lowered to four.
    assert!(skipped(&mut skips, &due(4), now));
    assert_eq!(skips.skips.get(&t(1)).map(|s| s.ready), Some(4));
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
        mark(&mut skips, &due(cap), true, now, POLL, MAX);
        assert_eq!(length(&skips), Some(POLL));
    }
    // One below the cap can still show a new job: backed off as any other, doubling from the
    // one-poll skip the cap left (2, 4, 8 s).
    for _ in 0..3 {
        mark(&mut skips, &due(cap - 1), true, now, POLL, MAX);
    }
    assert_eq!(length(&skips), Some(Duration::from_secs(8)));
}

#[test]
fn ended_skips_are_walked_at_most_once_a_poll() {
    let mut skips = Barren::default();
    let now = Instant::now();
    // The first walk runs at once.
    forget(&mut skips, now, POLL, MAX);
    assert_eq!(skips.forgot, Some(now));
    mark(&mut skips, &due(10), true, now, POLL, MAX);
    let gone = now + POLL + MAX;
    // Past its end and the longest skip, but within a poll of the last walk: no walk, kept. (Far
    // more than a poll after `now` here, so set the last walk just before.)
    skips.forgot = gone.checked_sub(Duration::from_millis(1));
    forget(&mut skips, gone, POLL, MAX);
    assert_eq!(length(&skips), Some(POLL));
    // A poll after the last walk: walked, dropped.
    let next = gone + POLL;
    forget(&mut skips, next, POLL, MAX);
    assert!(skips.skips.is_empty());
    assert_eq!(skips.forgot, Some(next));
}
