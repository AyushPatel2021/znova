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
