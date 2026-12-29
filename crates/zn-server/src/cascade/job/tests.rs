use std::sync::atomic::Ordering;
use std::time::Duration;

use zn_jobs::{Failure, Step};
use zn_sql::Ident;
use zn_sql::cascade::{After, Walk, WalkEdge, Walked};

use super::{
    BEHIND_WAIT, Counters, FENCE_FAST, LONGEST_WAIT, behind_wait, fence_poll, left_after,
    longest_wait, walk_from, walk_next, walked_to,
};

fn ident(name: &str) -> Ident {
    match Ident::new(name) {
        Ok(i) => i,
        Err(e) => panic!("{name}: {e}"),
    }
}

fn at(level: i64, edge: u32) -> Walk {
    Walk {
        s0: 3,
        level,
        edge,
        after: None,
        joined: 2,
        found: 5,
    }
}

#[test]
fn a_generation_starts_at_the_roots_with_nothing_counted() {
    assert_eq!(
        walk_from(4),
        Walk {
            s0: 4,
            level: 0,
            edge: 0,
            after: None,
            joined: 0,
            found: 0,
        }
    );
}

#[test]
fn the_next_place_is_the_next_edge_then_the_next_level() {
    let (item, note, tag) = (ident("zt_item"), ident("zt_note"), ident("item"));
    let edges = [
        WalkEdge {
            from: &item,
            table: &note,
            column: &tag,
        },
        WalkEdge {
            from: &note,
            table: &note,
            column: &tag,
        },
    ];
    let mut inside = at(1, 0);
    inside.after = Some(After { src: 4, child: 9 });
    let Ok((edge, next)) = walk_next(&edges, &inside) else {
        panic!("edge 0 exists");
    };
    assert_eq!(edge.from.as_str(), "zt_item");
    assert_eq!(
        next,
        Walk {
            edge: 1,
            after: None,
            ..inside
        }
    );
    let Ok((edge, next)) = walk_next(&edges, &at(1, 1)) else {
        panic!("edge 1 exists");
    };
    assert_eq!(edge.from.as_str(), "zt_note");
    assert_eq!(
        next,
        Walk {
            level: 2,
            edge: 0,
            ..at(1, 1)
        }
    );
    assert!(matches!(
        walk_next(&edges, &at(1, 2)),
        Err(Failure::Never(m)) if m.contains("walk edge 2 of 2")
    ));
}

fn walked(ended: bool, keyset: Option<After>) -> Walked {
    Walked {
        hits: 7,
        stamped: 6,
        joined: 1,
        ended,
        at: keyset,
        written: true,
        sources: 3,
    }
}

#[test]
fn a_walk_goes_on_from_its_keyset_or_moves_to_the_next_place() {
    let keyset = After { src: 8, child: 12 };
    let goes_on = walked_to(at(1, 0), at(1, 1), &walked(false, Some(keyset)));
    assert_eq!(
        goes_on,
        Walk {
            after: Some(keyset),
            joined: 3,
            found: 11,
            ..at(1, 0)
        }
    );
    let next = Walk {
        level: 2,
        edge: 0,
        ..at(1, 0)
    };
    assert_eq!(
        walked_to(at(1, 0), next, &walked(true, None)),
        Walk {
            joined: 3,
            found: 11,
            ..next
        }
    );
}

#[test]
fn a_fence_polls_at_the_pause_then_waits_as_long_as_it_has_waited() {
    assert_eq!(fence_poll(Duration::ZERO), Step::More);
    assert_eq!(fence_poll(Duration::from_millis(999)), Step::More);
    for (idle, cap) in [
        (FENCE_FAST, FENCE_FAST),
        (Duration::from_secs(8), Duration::from_secs(8)),
        (Duration::from_hours(2), LONGEST_WAIT),
    ] {
        let Step::Wait(wait) = fence_poll(idle) else {
            panic!("{idle:?} waits");
        };
        assert!(wait >= cap / 2 && wait <= cap, "{idle:?}: {wait:?}");
    }
}

#[test]
fn the_waits_are_jittered_inside_their_bounds() {
    for _ in 0..64 {
        let long = longest_wait();
        assert!(long >= LONGEST_WAIT * 3 / 4 && long <= LONGEST_WAIT * 5 / 4);
        let behind = behind_wait();
        assert!(behind >= BEHIND_WAIT && behind <= BEHIND_WAIT * 2);
    }
}

#[test]
fn the_counts_read_back_as_stats() {
    let c = Counters::default();
    c.walk.fetch_add(3, Ordering::Relaxed);
    c.fence_wait_micros.fetch_add(1_500_000, Ordering::Relaxed);
    c.ahead_waits.fetch_add(2, Ordering::Relaxed);
    c.refused_cleared.fetch_add(1, Ordering::Relaxed);
    let s = c.cascade_jobs();
    assert_eq!(
        (s.walk, s.ahead_waits, s.refused_cleared, s.escape),
        (3, 2, 1, 0)
    );
    assert!((s.fence_wait - 1.5).abs() < 1e-9);
}

#[test]
fn a_statement_that_did_not_end_its_edge_ends_the_page() {
    // It read `left` children...
    let full_children = Walked {
        hits: 4,
        sources: 2,
        ..walked(false, Some(After { src: 2, child: 9 }))
    };
    assert_eq!(left_after(4, &full_children), 0);
    // ...or `left` sources, of which only some had children.
    let full_sources = Walked {
        hits: 1,
        sources: 4,
        ..walked(
            false,
            Some(After {
                src: 4,
                child: i64::MAX,
            }),
        )
    };
    assert_eq!(left_after(4, &full_sources), 0);
    // One that ended its edge leaves the page what the larger of both left.
    let ended = Walked {
        hits: 1,
        sources: 3,
        ..walked(true, None)
    };
    assert_eq!(left_after(10, &ended), 7);
    let ended = Walked {
        hits: 5,
        sources: 2,
        ..walked(true, None)
    };
    assert_eq!(left_after(10, &ended), 5);
}
