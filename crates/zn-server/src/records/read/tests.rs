//! `related_limit` bounds, the query string of one record, and the `ZN-H450` answer's suggestions.

use zn_sql::Ident;
use zn_sql::query::{Col, MAX_ANSWER_CELLS, Nested, RefJoin, TableRef, TenantId};

use super::*;

fn id(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn col(alias: &str, column: &str) -> Col {
    Col {
        alias: id(alias),
        column: id(column),
    }
}

fn table(alias: &str) -> TableRef {
    TableRef {
        table: id(&format!("table_{alias}")),
        alias: id(alias),
    }
}

/// A read of `columns` root columns, `limit` rows, filtered by `filter`.
fn read(columns: usize, limit: Option<u32>, filter: Cond) -> Read {
    Read {
        root: Select {
            tenant: TenantId(1),
            from: table("t0"),
            columns: (0..columns).map(|i| col("t0", &format!("c{i}"))).collect(),
            filter,
            order: vec![],
            limit,
            offset: None,
        },
        refs: vec![],
        nested: vec![],
        count: None,
    }
}

/// A `ref_many` as the record API reads it: the target id and its joined record (3 cells a row,
/// `cap + 1` rows, and its array).
fn links(alias: &str, cap: u32) -> Nested {
    Nested {
        from: table(alias),
        columns: vec![col(alias, "target")],
        join: (col(alias, "source"), col("t0", "id")),
        filter: Cond::True,
        refs: vec![RefJoin {
            column: col(alias, "target"),
            from: table(&format!("{alias}r")),
            filter: Cond::True,
            display: Some(id("name")),
            inner: true,
        }],
        order: vec![],
        cap,
    }
}

fn ids(n: i64) -> Cond {
    Cond::And(vec![
        Cond::True,
        id_in(col("t0", "id"), &(1..=n).collect::<Vec<_>>()),
    ])
}

/// The answer of `read` refused at the budget, as the route answers it.
fn refused(read: &Read) -> ApiError {
    too_big(read, read.cells(), MAX_ANSWER_CELLS)
}

fn limits(e: &ApiError) -> Option<&Json> {
    e.extra
        .as_deref()
        .filter(|(key, _)| *key == "limits")
        .map(|(_, v)| v)
}

#[test]
fn related_limit_is_one_to_the_cap_with_a_default() {
    assert_eq!(related_limit(None, 50).ok(), Some(50));
    assert_eq!(related_limit(Some(1), 50).ok(), Some(1));
    assert_eq!(related_limit(Some(RELATED_CAP), 50).ok(), Some(RELATED_CAP));
    for bad in [0, RELATED_CAP + 1, u32::MAX] {
        let e = related_limit(Some(bad), 50).err();
        assert_eq!(
            e.map(|e| (e.code, e.pointer)),
            Some(("ZN-H402", Some("/related_limit".to_owned()))),
            "{bad}"
        );
    }
    assert_eq!(RELATED_LIMIT_MANY, 50);
    assert_eq!(RELATED_LIMIT_ONE, RELATED_CAP);
}

#[test]
fn one_record_takes_related_limit_alone_in_its_query_string() {
    assert_eq!(query_limit(None).ok(), Some(None));
    assert_eq!(query_limit(Some("")).ok(), Some(None));
    assert_eq!(query_limit(Some("related_limit=7")).ok(), Some(Some(7)));
    assert_eq!(query_limit(Some("&related_limit=7&")).ok(), Some(Some(7)));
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
fn the_largest_fitting_number_is_found_by_halving() {
    assert_eq!(largest(0, |_| true), None);
    assert_eq!(largest(10, |_| false), None);
    assert_eq!(largest(10, |_| true), Some(10));
    assert_eq!(largest(1, |n| n <= 1), Some(1));
    for edge in [1, 2, 609, 9_999, 10_000] {
        assert_eq!(largest(10_000, |n| n <= edge), Some(edge), "{edge}");
    }
    assert_eq!(largest(u32::MAX, |n| n < u32::MAX), Some(u32::MAX - 1));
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

#[test]
fn a_refused_search_suggests_a_limit_and_a_related_limit_that_both_fit() {
    // 10,000 records of 6 columns and a links array of up to 201 rows of 3 cells: 6,100,000.
    let mut q = read(6, Some(10_000), Cond::True);
    q.nested.push(links("n1", 200));
    let e = refused(&q);
    assert_eq!(
        (e.status, e.code),
        (StatusCode::UNPROCESSABLE_ENTITY, "ZN-H450")
    );
    assert_eq!(
        e.message,
        "the answer could hold 6,100,000 values; one answer holds at most 250,000"
    );
    assert_eq!(
        e.fix.as_deref(),
        Some("ask for at most 409 records with these fields, or set related_limit to 5 or lower")
    );
    assert_eq!(
        limits(&e),
        Some(&json!({"cells": 250_000, "asked": 6_100_000, "limit": 409, "related_limit": 5}))
    );
    // Following either fits, and one more does not.
    let at = |limit: u32, cap: u32| {
        let mut p = q.clone();
        p.root.limit = Some(limit);
        p.nested[0].cap = cap;
        p.cells()
    };
    assert!(at(409, 200) <= MAX_ANSWER_CELLS && at(410, 200) > MAX_ANSWER_CELLS);
    assert!(at(10_000, 5) <= MAX_ANSWER_CELLS && at(10_000, 6) > MAX_ANSWER_CELLS);
}

#[test]
fn a_refused_read_by_ids_suggests_fewer_ids_or_fewer_related_rows() {
    // 1,000 ids, each with up to 1,001 links read: 3,010 cells a record.
    let mut q = read(6, None, ids(1000));
    q.nested.push(links("n1", RELATED_CAP));
    let e = refused(&q);
    assert_eq!(
        limits(&e),
        Some(&json!({"cells": 250_000, "asked": 3_010_000, "limit": 83, "related_limit": 80}))
    );
    assert_eq!(
        e.fix.as_deref(),
        Some("ask for at most 83 ids with these fields, or set related_limit to 80 or lower")
    );
}

#[test]
fn a_suggestion_that_cannot_fit_is_left_out() {
    // No nested field: only the page can shrink.
    let e = refused(&read(30, Some(10_000), Cond::True));
    assert_eq!(
        e.fix.as_deref(),
        Some("ask for at most 8,333 records with these fields")
    );
    assert_eq!(
        limits(&e),
        Some(&json!({"cells": 250_000, "asked": 300_000, "limit": 8_333}))
    );
    // One record is already too wide with its related rows: only related_limit helps.
    let mut wide = read(6, Some(1), Cond::True);
    for alias in ["n1", "n2", "n3", "n4", "n5", "n6", "n7", "n8", "n9"] {
        let mut n = links(alias, RELATED_CAP);
        n.columns = (0..30).map(|i| col(alias, &format!("c{i}"))).collect();
        wide.nested.push(n);
    }
    let e = refused(&wide);
    assert_eq!(e.fix.as_deref(), Some("set related_limit to 867 or lower"));
    assert_eq!(limits(&e).and_then(|l| l.get("limit")), None);
    // Neither helps: one row of more columns than the budget.
    let e = refused(&read(250_001, Some(1), Cond::True));
    assert_eq!(e.fix.as_deref(), Some("ask for fewer fields"));
    assert_eq!(
        limits(&e),
        Some(&json!({"cells": 250_000, "asked": 250_001}))
    );
}
