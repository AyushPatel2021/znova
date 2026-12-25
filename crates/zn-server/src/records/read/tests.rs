//! `related_limit` defaults and maximum, the query string of one record, and `after`.

use serde_json::json;

use super::*;
use crate::records::page::{grouped, largest};

#[test]
fn related_limit_takes_a_default_and_never_refuses_a_large_one() {
    assert_eq!(related_limit(None, 50, 1000), 50);
    assert_eq!(related_limit(Some(0), 50, 1000), 0);
    assert_eq!(related_limit(Some(1000), 50, 1000), 1000);
    // Above the operator's maximum: that many, the rest named in `more`.
    assert_eq!(related_limit(Some(1001), 50, 1000), 1000);
    assert_eq!(related_limit(Some(u32::MAX), 50, 1000), 1000);
    assert_eq!(related_limit(None, 50, 20), 20);
    assert_eq!(RELATED_LIMIT_MANY, 50);
}

#[test]
fn one_record_takes_related_limit_alone_in_its_query_string() {
    assert_eq!(query_limit(None).ok(), Some(None));
    assert_eq!(query_limit(Some("")).ok(), Some(None));
    assert_eq!(query_limit(Some("related_limit=7")).ok(), Some(Some(7)));
    assert_eq!(query_limit(Some("&related_limit=7&")).ok(), Some(Some(7)));
    assert_eq!(query_limit(Some("related_limit=0")).ok(), Some(Some(0)));
    assert_eq!(
        query_limit(Some("related_limit=4294967295")).ok(),
        Some(Some(u32::MAX))
    );
    for (query, pointer) in [
        ("fields=a", "/fields"),
        ("related_limit=7&limit=2", "/limit"),
        ("a/b=1", "/a~1b"),
        ("related_limit=7&related_limit=8", "/related_limit"),
        ("related_limit=x", "/related_limit"),
        ("related_limit=-1", "/related_limit"),
        ("related_limit", "/related_limit"),
    ] {
        let e = query_limit(Some(query)).err();
        assert_eq!(
            e.map(|e| (e.code, e.pointer)),
            Some(("ZN-H402", Some(pointer.to_owned()))),
            "{query}"
        );
    }
}

#[test]
fn after_is_a_string_or_absent() {
    let body = |j: serde_json::Value| j.as_object().cloned().unwrap_or_default();
    assert_eq!(opt_after(&body(json!({}))).ok(), Some(None));
    assert_eq!(opt_after(&body(json!({ "after": null }))).ok(), Some(None));
    assert_eq!(
        opt_after(&body(json!({ "after": "abc" }))).ok(),
        Some(Some("abc"))
    );
    let e = opt_after(&body(json!({ "after": 5 }))).err();
    assert_eq!(
        e.map(|e| (e.code, e.pointer)),
        Some(("ZN-H402", Some("/after".to_owned())))
    );
}

#[test]
fn the_largest_fitting_number_is_found_by_halving() {
    assert_eq!(largest(1, 0, |_| true), None);
    assert_eq!(largest(1, 10, |_| false), None);
    assert_eq!(largest(1, 10, |_| true), Some(10));
    assert_eq!(largest(1, 1, |n| n <= 1), Some(1));
    for edge in [1, 2, 609, 9_999, 10_000] {
        assert_eq!(largest(1, 10_000, |n| n <= edge), Some(edge), "{edge}");
    }
    assert_eq!(largest(1, u32::MAX, |n| n < u32::MAX), Some(u32::MAX - 1));
}

#[test]
fn counts_are_grouped_by_thousands() {
    for (n, text) in [
        (0, "0"),
        (999, "999"),
        (1_000, "1,000"),
        (250_000, "250,000"),
        (4_100_000, "4,100,000"),
        (u64::MAX, "18,446,744,073,709,551,615"),
    ] {
        assert_eq!(grouped(n), text);
    }
}

// ── One branch per rule (docs/decisions.md section 5 "Indexes for declared paths", *One branch per rule*) ──

fn arms(n: usize) -> Vec<Cond> {
    (0..n)
        .map(|i| Cond::Cmp {
            col: zn_sql::query::Col {
                alias: zn_sql::Ident::new("t0").unwrap_or_else(|e| panic!("{e}")),
                column: zn_sql::Ident::new("a").unwrap_or_else(|e| panic!("{e}")),
            },
            op: zn_sql::query::CmpOp::Eq,
            value: Value::Int(i64::try_from(i).unwrap_or_default()),
        })
        .collect()
}

#[test]
fn arms_fit_the_branch_budget_or_the_or_is_read_whole() {
    // No arms: the whole budget for the keyset's split.
    assert_eq!(
        branches(Paging::Search, 9, &Cond::True, Vec::new),
        (Vec::new(), 9)
    );
    // At the budget: every arm, each splitting within the budget divided by the arms.
    assert_eq!(
        branches(Paging::Search, 2, &Cond::True, || arms(2)),
        (arms(2), 1)
    );
    assert_eq!(
        branches(Paging::Search, 9, &Cond::True, || arms(2)),
        (arms(2), 4)
    );
    assert_eq!(
        branches(Paging::Search, 9, &Cond::True, || arms(9)),
        (arms(9), 1)
    );
    // One past it: the `or` whole, with the whole budget; a budget of 1 never reads arms.
    assert_eq!(
        branches(Paging::Search, 2, &Cond::True, || arms(3)),
        (Vec::new(), 2)
    );
    assert_eq!(
        branches(Paging::Search, 9, &Cond::True, || arms(10)),
        (Vec::new(), 9)
    );
    assert_eq!(
        branches(Paging::Search, 1, &Cond::True, || arms(2)),
        (Vec::new(), 1)
    );
    // Past the renderer's node bound (arms times filter nodes, #666): the `or` whole with the
    // whole budget; exactly at it, the arms. Two arms of an `AND` of `n` conditions: `n + 1` nodes.
    let sized = |n: usize| Cond::And(vec![Cond::True; n]);
    let at = sized(zn_sql::render::MAX_ARM_NODES / 2 - 1);
    assert_eq!(branches(Paging::Search, 9, &at, || arms(2)), (arms(2), 4));
    let past = sized(zn_sql::render::MAX_ARM_NODES / 2);
    assert_eq!(
        branches(Paging::Search, 9, &past, || arms(2)),
        (Vec::new(), 9)
    );
    // A read of ids or of one record never asks for arms.
    let never = || -> Vec<Cond> { panic!("arms asked for a read that never reads them") };
    assert_eq!(
        branches(Paging::Ids(3), 9, &Cond::True, never),
        (Vec::new(), 9)
    );
    assert_eq!(
        branches(Paging::One, 9, &Cond::True, never),
        (Vec::new(), 9)
    );
}
