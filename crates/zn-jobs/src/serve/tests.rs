use std::collections::HashSet;

use zn_sql::query::TenantId;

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
