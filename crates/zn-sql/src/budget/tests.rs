//! `Read::cells` per shape and the `ZN-S332` bound, at it and one above.

use super::check;
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{
    CmpOp, Col, Cond, MAX_ANSWER_CELLS, Nested, Read, RefJoin, Select, TableRef, TenantId, Value,
};

fn id(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn col(alias: &str, column: &str) -> Col {
    Col {
        alias: id(alias),
        column: id(column),
    }
}

fn cols(alias: &str, n: usize) -> Vec<Col> {
    (0..n).map(|i| col(alias, &format!("c{i}"))).collect()
}

fn table(alias: &str) -> TableRef {
    TableRef {
        table: id(&format!("table_{alias}")),
        alias: id(alias),
    }
}

fn join(parent: &str, alias: &str) -> RefJoin {
    RefJoin {
        column: col(parent, "c0"),
        from: table(alias),
        filter: Cond::True,
        display: Some(id("name")),
        inner: false,
    }
}

/// A range read of `columns` root columns and `refs` root refs, `limit` rows.
fn read(columns: usize, refs: usize, limit: Option<u32>) -> Read {
    Read {
        root: Select {
            tenant: TenantId(1),
            from: table("t0"),
            columns: cols("t0", columns),
            filter: Cond::True,
            order: vec![],
            limit,
            offset: None,
        },
        refs: (0..refs).map(|i| join("t0", &format!("r{i}"))).collect(),
        files: Vec::new(),
        nested: vec![],
        count: None,
        names: crate::query::Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks: Vec::new(),
    }
}

/// A nested field of `columns` columns and `refs` refs, `cap` rows per root row.
fn nested(alias: &str, columns: usize, refs: usize, cap: u32) -> Nested {
    Nested {
        from: table(alias),
        columns: cols(alias, columns),
        join: (col(alias, "parent"), col("t0", "id")),
        filter: Cond::True,
        refs: (0..refs)
            .map(|i| join(alias, &format!("{alias}r{i}")))
            .collect(),
        files: Vec::new(),
        order: vec![],
        cap,
        masks: Vec::new(),
    }
}

fn ids(n: i64) -> Cond {
    Cond::In {
        col: col("t0", "id"),
        values: (1..=n).map(Value::Int).collect(),
        negated: false,
    }
}

#[test]
fn a_flat_read_is_its_columns_times_its_page() {
    assert_eq!(read(6, 0, Some(80)).cells(), 480);
    assert_eq!(read(6, 0, Some(0)).cells(), 0);
    // With a count every row also carries the count and the page marker, and an empty page still
    // sends one row of them (and nulls).
    let mut counted = read(6, 0, Some(0));
    counted.count = Some(10_000);
    assert_eq!(
        counted.cells(),
        8,
        "an empty page with a count sends one row"
    );
    counted.root.limit = Some(80);
    assert_eq!(counted.cells(), 80 * 8);
}

#[test]
fn each_ref_adds_its_id_and_display() {
    assert_eq!(read(9, 3, Some(50)).cells(), 50 * (9 + 6));
}

#[test]
fn nested_fields_add_their_array_and_cap_plus_one_rows() {
    let mut q = read(7, 1, Some(10));
    q.nested = vec![nested("n1", 1, 1, 50), nested("n2", 4, 2, 1000)];
    // Each array is one value, and one row more than the cap is read to learn whether it was cut.
    assert_eq!(q.cells(), 10 * (7 + 2 + (1 + 51 * 3) + (1 + 1001 * 8)));
}

#[test]
fn a_point_read_pages_by_its_ids() {
    let mut q = read(6, 0, None);
    q.root.filter = Cond::And(vec![Cond::True, ids(1000)]);
    assert_eq!(q.cells(), 6000, "1,000 ids, no limit");
    q.root.limit = Some(1);
    assert_eq!(q.cells(), 6, "the limit is smaller");
    q.root.limit = Some(5000);
    assert_eq!(q.cells(), 6000, "the ids are fewer");
    q.root.filter = Cond::Cmp {
        col: col("t0", "id"),
        op: CmpOp::Eq,
        value: Value::Int(4),
    };
    q.root.limit = None;
    assert_eq!(q.cells(), 6, "one id");
    q.root.filter = Cond::And(vec![Cond::And(vec![ids(3)]), ids(20)]);
    assert_eq!(q.cells(), 18, "the smallest list bounds the page");
}

#[test]
fn ids_elsewhere_do_not_bound_the_page() {
    let mut q = read(2, 0, None);
    for filter in [
        Cond::In {
            col: col("t0", "id"),
            values: vec![Value::Int(1)],
            negated: true,
        },
        Cond::In {
            col: col("t1", "id"),
            values: vec![Value::Int(1)],
            negated: false,
        },
        Cond::Or(vec![ids(1)]),
        Cond::Not(Box::new(ids(1))),
        Cond::Cmp {
            col: col("t0", "id"),
            op: CmpOp::Ne,
            value: Value::Int(1),
        },
    ] {
        q.root.filter = filter;
        assert_eq!(q.cells(), u64::MAX, "{:?}", q.root.filter);
    }
}

#[test]
fn cells_saturate_instead_of_overflowing() {
    let mut q = read(6, 0, Some(10_000));
    q.nested = vec![nested("n1", 1, 0, u32::MAX); 8];
    let q2 = q.clone();
    q.nested.extend(q2.nested);
    assert_eq!(q.cells(), 10_000 * (6 + 16 * (u64::from(u32::MAX) + 2)));
    let mut unbounded = read(6, 0, None);
    unbounded.count = Some(1);
    assert_eq!(unbounded.cells(), u64::MAX);
}

/// Exactly `MAX_ANSWER_CELLS` with `columns` = 9,999: one row of that many columns, and one nested
/// field (its array, and 10,000 rows of 24 columns).
fn at_the_bound(columns: usize) -> Read {
    let mut q = read(columns, 0, Some(1));
    q.nested = vec![nested("n1", 24, 0, 9_999)];
    q
}

#[test]
fn the_budget_holds_at_the_bound_and_refuses_one_above() {
    let at = at_the_bound(9_999);
    assert_eq!(at.cells(), MAX_ANSWER_CELLS);
    assert_eq!(check(&at, MAX_ANSWER_CELLS), Ok(()));
    let above = at_the_bound(10_000);
    assert_eq!(above.cells(), MAX_ANSWER_CELLS + 1);
    let e = check(&above, MAX_ANSWER_CELLS).err();
    assert_eq!(
        e,
        Some(DbError::AnswerCells {
            asked: MAX_ANSWER_CELLS + 1,
            max: MAX_ANSWER_CELLS
        })
    );
    assert_eq!(e.as_ref().map(DbError::code), Some("ZN-S332"));
    assert_eq!(
        e.map(|e| e.to_string()),
        Some(
            "ZN-S332: the answer could hold 250001 values; one answer holds at most 250000".into()
        )
    );
}

// ── A row membership bounds the page by its rows | build step 1 ──

fn row_in(alias: &str, column: &str, n: i64) -> Cond {
    Cond::RowIn {
        cols: vec![col(alias, column), col("t0", "version")],
        rows: (1..=n)
            .map(|i| vec![Value::Int(i), Value::Int(1)])
            .collect(),
    }
}

#[test]
fn a_row_membership_over_the_root_id_pages_by_its_rows() {
    let mut q = read(6, 0, None);
    q.root.filter = row_in("t0", "id", 1000);
    assert_eq!(q.cells(), 6000, "1,000 rows, no limit");
    q.root.filter = Cond::And(vec![Cond::True, row_in("t0", "id", 1000)]);
    assert_eq!(q.cells(), 6000, "inside the top And");
    q.root.limit = Some(10);
    assert_eq!(q.cells(), 60, "the limit is smaller");
    q.root.limit = None;
    q.root.filter = Cond::And(vec![row_in("t0", "id", 50), ids(3)]);
    assert_eq!(q.cells(), 18, "the smallest list bounds the page");
    // Without the root's id it bounds nothing: a range read with no limit.
    for filter in [
        row_in("t0", "c0", 5),
        row_in("t1", "id", 5),
        Cond::Or(vec![row_in("t0", "id", 5)]),
    ] {
        q.root.filter = filter;
        assert_eq!(q.cells(), u64::MAX, "{:?}", q.root.filter);
    }
}

// ── The grouped records read (#602) ──

/// `groups` groups by `keys` terms with `measures` measures and `ref_keys` `ref` keys, `cap`
/// records of `columns` columns and one ref each.
fn grouped(
    groups: Option<u32>,
    keys: usize,
    measures: usize,
    ref_keys: usize,
    cap: u32,
    columns: usize,
) -> crate::query::GroupedRead {
    crate::query::GroupedRead {
        groups: crate::query::Aggregate {
            tenant: TenantId(1),
            from: table("t0"),
            group_by: cols("t0", keys),
            measures: vec![(crate::query::Agg::Count, None); measures],
            filter: Cond::True,
            limit: groups,
            masks: Vec::new(),
        },
        key_refs: (0..ref_keys)
            .map(|i| join("t0", &format!("k{i}")))
            .collect(),
        records: crate::query::GroupRecords {
            from: table("g1"),
            columns: cols("g1", columns),
            keys: cols("g1", keys).into_iter().map(|c| (c, true)).collect(),
            filter: Cond::True,
            refs: vec![join("g1", "r1")],
            files: vec![],
            order: vec![],
            cap,
            names: vec![],
            path: crate::query::KeyPath::Index,
            masks: Vec::new(),
        },
    }
}

#[test]
fn a_grouped_read_counts_each_groups_head_and_its_records_plus_one() {
    // 20 groups x (2 keys + 2 x 1 ref key + 3 measures + 1 array + 21 x (8 + 2)).
    let q = grouped(Some(20), 2, 3, 1, 20, 8);
    assert_eq!(q.cells(), 20 * (2 + 2 + 3 + 1 + 21 * 10));
    // No grouping is one group, whatever the limit; no limit with a grouping has no bound.
    assert_eq!(grouped(Some(80), 0, 1, 0, 0, 1).cells(), 1 + 1 + 3);
    assert_eq!(grouped(None, 1, 1, 0, 0, 1).cells(), u64::MAX);
    // The bound: at it the read passes, one under it is refused.
    let at = q.cells();
    assert!(super::check_grouped(&q, at).is_ok());
    assert_eq!(
        super::check_grouped(&q, at - 1),
        Err(DbError::AnswerCells {
            asked: at,
            max: at - 1
        })
    );
    // Saturates: a huge cap never wraps.
    assert_eq!(
        grouped(Some(u32::MAX), 1, 1, 0, u32::MAX, 1000).cells(),
        u64::MAX
    );
    assert!(MAX_ANSWER_CELLS > q.cells());
}
