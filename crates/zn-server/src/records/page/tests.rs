//! Pages cut to the answer budget: rows first, then related rows, and the one refusal left.

use zn_sql::Ident;
use zn_sql::query::{Col, Cond, MAX_ANSWER_CELLS, Nested, RefJoin, Select, TableRef, TenantId};

use super::*;

const MAX: u64 = MAX_ANSWER_CELLS;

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

/// A read of `columns` root columns and `limit` rows.
fn read(columns: usize, limit: u32) -> Read {
    Read {
        root: Select {
            tenant: TenantId(1),
            from: table("t0"),
            columns: (0..columns).map(|i| col("t0", &format!("c{i}"))).collect(),
            filter: Cond::True,
            order: vec![],
            limit: Some(limit),
            offset: None,
        },
        refs: vec![],
        files: Vec::new(),
        nested: vec![],
        count: None,
        names: zn_sql::query::Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks: Vec::new(),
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
        files: Vec::new(),
        order: vec![],
        cap,
        masks: Vec::new(),
    }
}

fn shape(q: &Read) -> (Option<u32>, Vec<u32>) {
    (q.root.limit, q.nested.iter().map(|n| n.cap).collect())
}

#[test]
fn a_read_that_fits_is_left_alone() {
    let mut q = read(6, 80);
    q.nested.push(links("n1", 50));
    let before = q.clone();
    assert!(fit(&mut q, MAX, 0).is_ok());
    assert_eq!(q, before);
}

#[test]
fn rows_are_cut_first_to_the_largest_page_that_fits() {
    // 10,000 records of 6 columns and a links array of up to 201 rows of 3 cells: 610 a record.
    let mut q = read(6, 10_000);
    q.nested.push(links("n1", 200));
    assert!(fit(&mut q, MAX, 0).is_ok());
    assert_eq!(shape(&q), (Some(409), vec![200]));
    assert!(q.cells() <= MAX);
    q.root.limit = Some(410);
    assert!(q.cells() > MAX, "409 is the largest page");
    // Exactly at the bound and one row too many.
    let mut at = read(25, 10_000);
    assert!(fit(&mut at, MAX, 0).is_ok());
    assert_eq!(at.root.limit, Some(10_000), "250,000 values fit");
    let mut above = read(26, 10_000);
    assert!(fit(&mut above, MAX, 0).is_ok());
    assert_eq!(above.root.limit, Some(9_615));
}

#[test]
fn related_rows_are_cut_when_one_record_does_not_fit() {
    // Eight lists of 30 columns and a ref, each up to 1,001 rows, and one of 11: one record alone
    // is 256,623 values.
    let mut wide = read(6, 80);
    for alias in ["n1", "n2", "n3", "n4", "n5", "n6", "n7", "n8", "n9"] {
        let mut n = links(alias, 1000);
        n.columns = (0..30).map(|i| col(alias, &format!("c{i}"))).collect();
        wide.nested.push(n);
    }
    wide.nested[8].cap = 10;
    assert!(fit(&mut wide, MAX, 0).is_ok());
    let (rows, caps) = shape(&wide);
    assert_eq!(rows, Some(1));
    assert_eq!(caps, vec![974, 974, 974, 974, 974, 974, 974, 974, 10]);
    assert!(wide.cells() <= MAX);
    let mut more = wide.clone();
    for n in &mut more.nested[..8] {
        n.cap = 975;
    }
    assert!(more.cells() > MAX, "974 is the largest cap");
}

#[test]
fn a_record_too_wide_even_without_related_rows_is_refused() {
    let mut q = read(250_001, 1);
    let e = fit(&mut q, MAX, 0).err();
    assert_eq!(
        e.as_ref().map(|e| (e.status, e.code)),
        Some((StatusCode::UNPROCESSABLE_ENTITY, "ZN-H450"))
    );
    assert_eq!(
        e.as_ref().map(|e| e.message.as_str()),
        Some(
            "one record with these fields could hold 250,001 values; one answer holds at most 250,000"
        )
    );
    assert_eq!(
        e.as_ref()
            .and_then(|e| e.extra.as_deref())
            .map(|(k, v)| (*k, v.clone())),
        Some(("limits", json!({"cells": 250_000, "asked": 250_001})))
    );
    // A page of one related list keeps at least one row: with one row too wide it is refused.
    let mut list = read(1, 1);
    let mut n = links("n1", 80);
    n.columns = (0..200_000).map(|i| col("n1", &format!("c{i}"))).collect();
    list.nested.push(n);
    assert_eq!(
        fit(&mut list, MAX, 1).err().map(|e| e.code),
        Some("ZN-H450")
    );
    // At 0 rows a list costs its array and one row read to learn there are more.
    list.nested[0].columns.truncate(150_000);
    assert!(fit(&mut list, MAX, 0).is_ok());
    assert_eq!(shape(&list), (Some(1), vec![0]));
}

#[test]
fn an_empty_page_fits_whatever_its_width() {
    let mut q = read(300_000, 0);
    assert!(fit(&mut q, MAX, 0).is_ok());
    assert_eq!(q.root.limit, Some(0));
}

#[test]
fn largest_halves_to_the_edge() {
    assert_eq!(largest(1, 10_000, |n| n <= 409), Some(409));
    assert_eq!(largest(0, 5, |n| n == 0), Some(0));
    assert_eq!(largest(3, 2, |_| true), None);
    assert_eq!(largest(1, 9, |_| false), None);
    assert_eq!(grouped(4_100_000), "4,100,000");
    assert_eq!(grouped(999), "999");
    assert_eq!(Reads::default().page_max, 10_000);
}

#[test]
fn a_views_default_grouping_holds_what_the_group_route_takes() {
    // docs/decisions.md 4.2 part 11.3: a view's default of at most 8 terms is read whole by the group
    // route at its default `ZN_GROUP_TERMS`.
    assert_eq!(zn_engine::manifest::MAX_GROUP_DEFAULT_TERMS, GROUP_TERMS);
}

// ── The grouped records read (docs/decisions.md 4.2 part 3, #602) ──

/// A grouped read of `groups` groups by one key with a count, each listing `cap` records of
/// `columns` columns: a group is 1 + 1 + 1 + (cap + 1) x columns values.
fn grouped_read(groups: u32, cap: u32, columns: usize) -> GroupedRead {
    use zn_sql::query::{Agg, Aggregate, GroupRecords};
    GroupedRead {
        groups: Aggregate {
            tenant: TenantId(1),
            from: table("t0"),
            group_by: vec![col("t0", "k")],
            measures: vec![(Agg::Count, None)],
            filter: Cond::True,
            limit: Some(groups),
            masks: Vec::new(),
        },
        key_refs: vec![],
        records: GroupRecords {
            from: table("g1"),
            columns: (0..columns).map(|i| col("g1", &format!("c{i}"))).collect(),
            keys: vec![(col("g1", "k"), false)],
            filter: Cond::True,
            refs: vec![],
            files: vec![],
            order: vec![],
            cap,
            names: vec![],
            path: zn_sql::query::KeyPath::Index,
            masks: Vec::new(),
        },
    }
}

fn group_shape(q: &GroupedRead) -> (Option<u32>, u32) {
    (q.groups.limit, q.records.cap)
}

#[test]
fn a_grouped_read_at_the_bound_is_left_alone() {
    // 20 groups of 3 + 21 x 10 = 213 values: 4,260.
    let mut q = grouped_read(20, 20, 10);
    assert_eq!(q.cells(), 4_260);
    let before = q.clone();
    assert!(fit_grouped(&mut q, 4_260).is_ok());
    assert_eq!(q, before);
}

#[test]
fn a_grouped_read_cuts_every_groups_records_alike_first() {
    // One value below: every group lists 19 records (each so cut says so with its next).
    let mut q = grouped_read(20, 20, 10);
    assert!(fit_grouped(&mut q, 4_259).is_ok());
    assert_eq!(group_shape(&q), (Some(20), 19));
    assert_eq!(q.cells(), 20 * (3 + 20 * 10));
    // Down to one record a group at the whole page: 20 x 23 = 460.
    let mut q = grouped_read(20, 20, 10);
    assert!(fit_grouped(&mut q, 460).is_ok());
    assert_eq!(group_shape(&q), (Some(20), 1));
}

#[test]
fn a_grouped_read_then_cuts_the_groups() {
    // Below one record each for the page: one record a group, as many groups as fit (the page then
    // carries next).
    let mut q = grouped_read(20, 20, 10);
    assert!(fit_grouped(&mut q, 459).is_ok());
    assert_eq!(group_shape(&q), (Some(19), 1));
    let mut q = grouped_read(20, 20, 10);
    assert!(fit_grouped(&mut q, 23).is_ok());
    assert_eq!(group_shape(&q), (Some(1), 1));
    // Without a grouping the page is one group, whatever its limit.
    let mut whole = grouped_read(80, 20, 10);
    whole.groups.group_by.clear();
    whole.records.keys.clear();
    assert_eq!(whole.cells(), 2 + 21 * 10);
    assert!(fit_grouped(&mut whole, 2 + 2 * 10).is_ok());
    assert_eq!(whole.records.cap, 1);
}

#[test]
fn one_group_with_one_record_too_wide_is_refused() {
    let mut q = grouped_read(20, 20, 10);
    let e = fit_grouped(&mut q, 22).err();
    assert_eq!(
        e.as_ref().map(|e| (e.status, e.code)),
        Some((StatusCode::UNPROCESSABLE_ENTITY, "ZN-H450"))
    );
    // Its limits name the one group with one record it priced.
    let limits = e.and_then(|e| e.extra).map(|x| x.1.clone());
    assert_eq!(limits, Some(serde_json::json!({"cells": 22, "asked": 23})));
    // An empty page fits whatever its width.
    let mut empty = grouped_read(0, 20, 300_000);
    assert!(fit_grouped(&mut empty, 1).is_ok());
    assert_eq!(group_shape(&empty), (Some(0), 20));
}
