//! The grouped records read's statement: its whole text for one required key, the branches for 0,
//! 1, 2 and 3 nullable keys, no grouping, a twin order, a `ref` key, the scoped and guarded forms,
//! values bound once, and each refusal; then the same for the partitioned scan of an unindexed
//! grouping (#841).

#![allow(clippy::unwrap_used)]

use super::*;
use crate::Ident;
use crate::query::{Aggregate, CmpOp, Cond, Seek, TableRef, TenantId, Walk};

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

fn col(a: &str, c: &str) -> Col {
    Col {
        alias: id(a),
        column: id(c),
    }
}

fn asc(a: &str, c: &str) -> OrderBy {
    OrderBy {
        col: col(a, c),
        dir: Dir::Asc,
        nulls_first: false,
    }
}

/// Orders grouped by `keys` (each `(column, nullable)`), counted, five records a group of their
/// id and name by name then id.
fn grouped(keys: &[(&str, bool)]) -> GroupedRead {
    GroupedRead {
        groups: Aggregate {
            tenant: TenantId(7),
            from: TableRef {
                table: id("sales_order"),
                alias: id("t0"),
            },
            group_by: keys.iter().map(|(k, _)| col("t0", k)).collect(),
            measures: vec![(Agg::Count, None)],
            filter: Cond::True,
            limit: Some(20),
            masks: Vec::new(),
        },
        key_refs: vec![],
        records: GroupRecords {
            from: TableRef {
                table: id("sales_order"),
                alias: id("g1"),
            },
            columns: vec![col("g1", "id"), col("g1", "name")],
            keys: keys.iter().map(|(k, n)| (col("g1", k), *n)).collect(),
            filter: Cond::True,
            refs: vec![],
            files: vec![],
            order: vec![asc("g1", "name"), asc("g1", "id")],
            cap: 5,
            names: vec![],
            path: KeyPath::Index,
            masks: Vec::new(),
        },
    }
}

fn sql(q: &GroupedRead) -> String {
    grouped_read(q).unwrap().sql
}

#[test]
fn one_required_key_reads_one_equal_branch_in_key_then_record_order() {
    let st = grouped_read(&grouped(&[("state", false)])).unwrap();
    assert_eq!(
        st.sql,
        concat!(
            r#"SELECT "zn$g".*, "zn$r"."a" FROM (SELECT "t0"."state" AS "c0", count(*) AS "c1" "#,
            r#"FROM "sales_order" AS "t0" WHERE "t0"."tenant_id" = $1::int8 GROUP BY "t0"."state" "#,
            r#"ORDER BY "t0"."state" ASC NULLS LAST LIMIT $2::int8) AS "zn$g" "#,
            r#"LEFT JOIN LATERAL (SELECT array_agg(ROW("zn$x"."c0", "zn$x"."c1") "#,
            r#"ORDER BY "zn$x"."o0" ASC NULLS LAST, "zn$x"."o1" ASC NULLS LAST) AS "a" FROM ("#,
            r#"(SELECT "g1"."id" AS "c0", "g1"."name" AS "c1", "g1"."name" AS "o0", "g1"."id" AS "o1" "#,
            r#"FROM (SELECT "g1".* FROM "sales_order" AS "g1" WHERE "g1"."tenant_id" = $1::int8 "#,
            r#"AND "g1"."state" = "zn$g"."c0" ORDER BY "g1"."state" ASC NULLS LAST, "#,
            r#""g1"."name" ASC NULLS LAST, "g1"."id" ASC NULLS LAST LIMIT $3::int8) AS "g1")"#,
            r#") AS "zn$x") AS "zn$r" ON true ORDER BY "zn$g"."c0" ASC NULLS LAST"#,
        )
    );
    assert_eq!(
        st.params,
        vec![
            Some(Value::Int(7)),
            Some(Value::Int(20)),
            Some(Value::Int(6))
        ]
    );
}

#[test]
fn a_nullable_key_reads_two_gated_branches_each_one_range() {
    let s = sql(&grouped(&[("state", true)]));
    assert_eq!(s.matches(" UNION ALL ").count(), 1, "{s}");
    assert!(
        s.contains(r#"AND "zn$g"."c0" IS NOT NULL AND "g1"."state" = "zn$g"."c0" ORDER BY"#),
        "{s}"
    );
    assert!(
        s.contains(r#"AND "zn$g"."c0" IS NULL AND "g1"."state" IS NULL ORDER BY "g1"."state" ASC"#),
        "the null branch orders by its key first: {s}"
    );
}

#[test]
fn two_nullable_keys_read_four_branches_and_a_required_one_stays_equal() {
    let s = sql(&grouped(&[
        ("state", true),
        ("kind", false),
        ("owner", true),
    ]));
    assert_eq!(s.matches(" UNION ALL ").count(), 3, "{s}");
    assert_eq!(s.matches(r#""g1"."kind" = "zn$g"."c1""#).count(), 4, "{s}");
    for gate in [
        r#""zn$g"."c0" IS NOT NULL AND "g1"."state" = "zn$g"."c0""#,
        r#""zn$g"."c0" IS NULL AND "g1"."state" IS NULL"#,
        r#""zn$g"."c2" IS NOT NULL AND "g1"."owner" = "zn$g"."c2""#,
        r#""zn$g"."c2" IS NULL AND "g1"."owner" IS NULL"#,
    ] {
        assert_eq!(s.matches(gate).count(), 2, "{gate}: {s}");
    }
    assert!(
        s.contains(r#"ORDER BY "g1"."state" ASC NULLS LAST, "g1"."kind" ASC NULLS LAST, "g1"."owner" ASC NULLS LAST, "g1"."name""#),
        "{s}"
    );
    assert!(!s.contains("IS NOT DISTINCT FROM"), "{s}");
}

#[test]
fn past_the_gated_terms_one_null_safe_branch_reads_them() {
    let keys = [("a", true), ("b", true), ("c", true), ("d", false)];
    assert_eq!(keys.iter().filter(|k| k.1).count(), GATED_NULL_TERMS + 1);
    let s = sql(&grouped(&keys));
    assert!(!s.contains(" UNION ALL "), "{s}");
    for (i, k) in ["a", "b", "c"].iter().enumerate() {
        let same = format!(r#""g1"."{k}" IS NOT DISTINCT FROM "zn$g"."c{i}""#);
        assert!(s.contains(&same), "{same}: {s}");
    }
    assert!(s.contains(r#""g1"."d" = "zn$g"."c3""#), "{s}");
    assert!(!s.contains("IS NULL AND"), "{s}");
}

#[test]
fn no_grouping_is_one_group_read_by_one_branch_without_a_key() {
    let s = sql(&grouped(&[]));
    assert!(!s.contains("GROUP BY") && !s.contains(" UNION ALL "), "{s}");
    assert!(s.contains(r#"(SELECT count(*) AS "c0" FROM"#), "{s}");
    assert!(
        s.contains(r#"WHERE "g1"."tenant_id" = $1::int8 ORDER BY "g1"."name" ASC"#),
        "{s}"
    );
    assert!(s.ends_with(r#"AS "zn$r" ON true"#), "no outer order: {s}");
}

#[test]
fn a_twin_order_writes_the_keys_descending_nulls_first() {
    let mut q = grouped(&[("state", true)]);
    q.records.order = vec![
        OrderBy {
            col: col("g1", "name"),
            dir: Dir::Desc,
            nulls_first: true,
        },
        OrderBy {
            col: col("g1", "id"),
            dir: Dir::Desc,
            nulls_first: true,
        },
    ];
    let s = sql(&q);
    assert_eq!(
        s.matches(r#"ORDER BY "g1"."state" DESC NULLS FIRST, "g1"."name" DESC NULLS FIRST, "g1"."id" DESC NULLS FIRST"#)
            .count(),
        2,
        "{s}"
    );
    // A mixed order keeps the keys ascending.
    q.records.order[1].dir = Dir::Asc;
    q.records.order[1].nulls_first = false;
    let s = sql(&q);
    assert!(
        s.contains(r#"ORDER BY "g1"."state" ASC NULLS LAST, "g1"."name" DESC"#),
        "{s}"
    );
}

#[test]
fn a_ref_key_is_joined_under_its_scope_and_answered_beside_the_group() {
    let mut q = grouped(&[("customer", true)]);
    q.key_refs = vec![RefJoin {
        column: col("t0", "customer"),
        from: TableRef {
            table: id("contacts_contact"),
            alias: id("k1"),
        },
        filter: Cond::Cmp {
            col: col("k1", "active"),
            op: CmpOp::Eq,
            value: Value::Bool(true),
        },
        display: Some(id("name")),
        inner: false,
    }];
    let st = grouped_read(&q).unwrap();
    assert!(
        st.sql.starts_with(
            r#"SELECT "zn$g".*, "k1"."id" AS "j0", "k1"."d" AS "j1", "zn$r"."a" FROM "#
        ),
        "{}",
        st.sql
    );
    assert!(
        st.sql.contains(concat!(
            r#") AS "zn$g" LEFT JOIN LATERAL (SELECT "k1"."id" AS "id", "k1"."name" AS "d" FROM "#,
            r#""contacts_contact" "#,
            r#"AS "k1" WHERE "k1"."tenant_id" = $1::int8 AND "k1"."id" = "zn$g"."c0" "#,
            r#"AND "k1"."active" = $3::bool LIMIT 1 OFFSET 0) AS "k1" ON true LEFT JOIN LATERAL"#
        )),
        "{}",
        st.sql
    );
    // Scoped, the key's lateral waits for the tenant setting like every other table (#848).
    let scoped = scoped_grouped_read(&q).unwrap();
    assert!(
        scoped.sql.contains(concat!(
            r#"LEFT JOIN LATERAL (SELECT "k1"."id" AS "id", "k1"."name" AS "d" FROM "contacts_contact" AS "k1" "#,
            r#"WHERE "zn$t"."t" IS NOT NULL AND "k1"."tenant_id" = $1::int8 AND "k1"."id" = "zn$g"."c0" "#,
            r#"AND "k1"."active" = $3::bool LIMIT 1 OFFSET 0) AS "k1" ON true"#
        )),
        "{}",
        scoped.sql
    );
    // A display column itself named `id` reads under its own output name, so it is never ambiguous.
    q.key_refs[0].display = Some(id("id"));
    let same = grouped_read(&q).unwrap();
    assert!(
        same.sql.starts_with(
            r#"SELECT "zn$g".*, "k1"."id" AS "j0", "k1"."d" AS "j1", "zn$r"."a" FROM "#
        ) && same
            .sql
            .contains(r#"(SELECT "k1"."id" AS "id", "k1"."id" AS "d" FROM "contacts_contact""#),
        "{}",
        same.sql
    );
    // A key without a display reads its id alone; an inner one drops a group whose key is unreadable.
    q.key_refs[0].display = None;
    q.key_refs[0].inner = true;
    let bare = grouped_read(&q).unwrap();
    assert!(
        bare.sql.contains(
            r#") AS "zn$g" JOIN LATERAL (SELECT "k1"."id" AS "id" FROM "contacts_contact" AS "k1" WHERE "#
        ),
        "{}",
        bare.sql
    );
    assert!(
        bare.sql
            .starts_with(r#"SELECT "zn$g".*, "k1"."id" AS "j0", "zn$r"."a" FROM "#),
        "{}",
        bare.sql
    );
    // A key that names no group term is refused.
    q.key_refs[0].column = col("t0", "owner");
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S309"));
}

#[test]
fn the_scoped_form_sets_the_tenant_and_guards_every_table() {
    let mut q = grouped(&[("state", true)]);
    q.records.filter = Cond::Cmp {
        col: col("g1", "amount"),
        op: CmpOp::Gt,
        value: Value::Int(100),
    };
    q.groups.filter = Cond::Cmp {
        col: col("t0", "amount"),
        op: CmpOp::Gt,
        value: Value::Int(100),
    };
    let st = scoped_grouped_read(&q).unwrap();
    assert!(
        st.sql.starts_with(concat!(
            r#"SELECT "zn$g".*, "zn$r"."a" FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS "t") "#,
            r#"AS "zn$t" CROSS JOIN LATERAL (SELECT "t0"."state""#
        )),
        "{}",
        st.sql
    );
    assert!(
        st.sql
            .contains(r#"WHERE "zn$t"."t" IS NOT NULL AND "t0"."tenant_id" = $1::int8 AND"#),
        "{}",
        st.sql
    );
    // The records' filter is written once and pasted into both branches: its value is bound once.
    assert_eq!(
        st.sql
            .matches(r#"WHERE "zn$t"."t" IS NOT NULL AND "g1"."tenant_id" = $1::int8 AND "g1"."amount" > $4::int8"#)
            .count(),
        2,
        "{}",
        st.sql
    );
    assert_eq!(
        st.params.len(),
        5,
        "tenant, page filter, limit, records filter, cap"
    );
    let guarded = guarded_grouped_read(&q, "2026-12-27T10:00:00Z").unwrap();
    assert!(
        guarded.sql.contains(&format!(
            r#"AS "t" WHERE "{}"($6::text) = 0) AS "zn$t""#,
            crate::control::GUARD_FUNCTION
        )),
        "{}",
        guarded.sql
    );
}

#[test]
fn a_ref_and_a_file_of_the_records_are_joined_once_in_every_branch() {
    let mut q = grouped(&[("state", true)]);
    q.records.columns.push(col("g1", "customer"));
    q.records.columns.push(col("g1", "photo"));
    q.records.refs = vec![RefJoin {
        column: col("g1", "customer"),
        from: TableRef {
            table: id("contacts_contact"),
            alias: id("r1"),
        },
        filter: Cond::True,
        display: Some(id("name")),
        inner: false,
    }];
    q.records.files = vec![crate::query::FileJoin {
        column: col("g1", "photo"),
        file: id("f2"),
        blob: id("b3"),
    }];
    let s = sql(&q);
    assert_eq!(
        s.matches(r#"LEFT JOIN "contacts_contact" AS "r1""#).count(),
        2,
        "{s}"
    );
    assert_eq!(
        s.matches(r#"LEFT JOIN "zn_file" AS "f2""#).count(),
        2,
        "{s}"
    );
    // Columns, the ref's id and name, the file's five values: eleven per element.
    assert!(
        s.contains(r#""zn$x"."c10")"#) && !s.contains(r#""zn$x"."c11""#),
        "{s}"
    );
}

#[test]
fn each_refusal_has_its_code() {
    let mut q = grouped(&[("state", true)]);
    q.records.keys.pop();
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S303"));
    let mut q = grouped(&[("state", true)]);
    q.groups.measures.clear();
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S302"));
    let mut q = grouped(&[("state", true)]);
    q.records.columns.clear();
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S302"));
    let mut q = grouped(&[("state", true)]);
    q.records.cap = super::super::MAX_LIMIT + 1;
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S301"));
    let mut q = grouped(&[("state", true)]);
    q.groups.limit = Some(super::super::MAX_LIMIT + 1);
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S301"));
    let mut q = grouped(&[("state", true)]);
    q.groups.measures = vec![(Agg::Sum, None)];
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S307"));
    // A records alias that shadows the group page's ref key alias.
    let mut q = grouped(&[("customer", true)]);
    q.key_refs = vec![RefJoin {
        column: col("t0", "customer"),
        from: TableRef {
            table: id("contacts_contact"),
            alias: id("g1"),
        },
        filter: Cond::True,
        display: None,
        inner: false,
    }];
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S304"));
    // A records column on an alias out of scope.
    let mut q = grouped(&[("state", true)]);
    q.records.columns.push(col("t0", "name"));
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S309"));
}

#[test]
fn branches_combine_the_nullable_keys_only() {
    let keys = |n: &[bool]| -> Vec<(Col, bool)> {
        n.iter()
            .enumerate()
            .map(|(i, &b)| (col("g1", &format!("k{i}")), b))
            .collect()
    };
    assert_eq!(branches(&keys(&[])), vec![Vec::<Match>::new()]);
    assert_eq!(branches(&keys(&[false])), vec![vec![Match::Equal]]);
    assert_eq!(
        branches(&keys(&[true, false])),
        vec![
            vec![Match::Set, Match::Equal],
            vec![Match::Unset, Match::Equal]
        ]
    );
    assert_eq!(branches(&keys(&[true, true])).len(), 4);
    assert_eq!(
        branches(&keys(&[true, true, true])),
        vec![vec![Match::Same, Match::Same, Match::Same]]
    );
    assert!(!twin(&[]));
}

// ── One partitioned scan for an unindexed grouping (#841) ──

/// The split's group count in these tests: groups of at most this many records go by the scan.
const SCAN_ROWS: u32 = 100;

/// [`grouped`] read along [`KeyPath::Scan`].
fn scanned(keys: &[(&str, bool)]) -> GroupedRead {
    let mut q = grouped(keys);
    q.records.path = KeyPath::Scan {
        rows: SCAN_ROWS,
        walk: crate::query::Walk::Laterals,
    };
    q
}

#[test]
fn an_unindexed_key_reads_small_groups_by_one_scan_and_large_ones_by_gated_laterals() {
    let st = grouped_read(&scanned(&[("state", false)])).unwrap();
    assert_eq!(
        st.sql,
        concat!(
            r#"SELECT "zn$g"."c0", "zn$g"."c1", "zn$g"."a" FROM (WITH "zn$p" AS MATERIALIZED ("#,
            r#"SELECT "t0"."state" AS "c0", count(*) AS "c1" FROM "sales_order" AS "t0" "#,
            r#"WHERE "t0"."tenant_id" = $1::int8 GROUP BY "t0"."state" "#,
            r#"ORDER BY "t0"."state" ASC NULLS LAST LIMIT $2::int8) "#,
            r#"SELECT "zn$p".*, COALESCE("zn$r"."a", "zn$l"."a") AS "a" FROM "zn$p" "#,
            // The small groups: one scan of their rows, numbered per group and cut.
            r#"LEFT JOIN (SELECT "zn$x"."k0", "#,
            r#"array_agg(ROW("zn$x"."c0", "zn$x"."c1") "#,
            r#"ORDER BY "zn$x"."o0" ASC NULLS LAST, "zn$x"."o1" ASC NULLS LAST) AS "a" FROM ("#,
            r#"SELECT "g1"."id" AS "c0", "g1"."name" AS "c1", "g1"."name" AS "o0", "g1"."id" AS "o1", "#,
            r#""g1"."state" AS "k0" FROM (SELECT "g1".*, row_number() OVER (PARTITION BY "g1"."state" "#,
            r#"ORDER BY "g1"."name" ASC NULLS LAST, "g1"."id" ASC NULLS LAST) AS "zn$n" "#,
            r#"FROM "sales_order" AS "g1" WHERE "g1"."tenant_id" = $1::int8 "#,
            r#"AND ("g1"."state") IN (SELECT "zn$p"."c0" FROM "zn$p" WHERE ("zn$p"."c1" <= $4::int8 "#,
            // ... and the large groups holding at most an eighth of the page (#891).
            r#"OR "zn$p"."c1" * 8 <= (SELECT sum("zn$q"."c1") FROM "zn$p" AS "zn$q")))) "#,
            r#"AS "g1" WHERE "g1"."zn$n" <= $3::int8) AS "zn$x" GROUP BY "zn$x"."k0") AS "zn$r" "#,
            r#"ON "zn$r"."k0" = "zn$p"."c0" "#,
            // The large groups holding more than an eighth of the page: a lateral each, gated on
            // the group's count and its share (#891).
            r#"LEFT JOIN LATERAL (SELECT array_agg(ROW("zn$x"."c0", "zn$x"."c1") "#,
            r#"ORDER BY "zn$x"."o0" ASC NULLS LAST, "zn$x"."o1" ASC NULLS LAST) AS "a" FROM (("#,
            r#"SELECT "g1"."id" AS "c0", "g1"."name" AS "c1", "g1"."name" AS "o0", "g1"."id" AS "o1" "#,
            r#"FROM (SELECT "g1".* FROM "sales_order" AS "g1" WHERE "g1"."tenant_id" = $1::int8 "#,
            r#"AND "zn$p"."c1" > $4::int8 "#,
            r#"AND "zn$p"."c1" * 8 > (SELECT sum("zn$q"."c1") FROM "zn$p" AS "zn$q") "#,
            r#"AND "g1"."state" = "zn$p"."c0" "#,
            r#"ORDER BY "g1"."state" ASC NULLS LAST, "g1"."name" ASC NULLS LAST, "#,
            r#""g1"."id" ASC NULLS LAST LIMIT $3::int8) AS "g1")) AS "zn$x") AS "zn$l" ON true"#,
            r#") AS "zn$g" ORDER BY "zn$g"."c0" ASC NULLS LAST"#,
        )
    );
    // The share is the renderer's literal, never a parameter: the page's total is read from
    // `"zn$p"` in both conditions, which are each other's complement.
    assert_eq!(LATERAL_SHARE, 8);
    assert_eq!(
        st.sql.matches(r#"FROM "zn$p" AS "zn$q""#).count(),
        2,
        "{}",
        st.sql
    );
    // The laterals' values (tenant, page, cap + 1), then the split's count, bound once for both
    // sides.
    assert_eq!(
        st.params,
        vec![
            Some(Value::Int(7)),
            Some(Value::Int(20)),
            Some(Value::Int(6)),
            Some(Value::Int(SCAN_ROWS.into()))
        ]
    );
    assert_eq!(st.sql.matches("$4::int8").count(), 2, "{}", st.sql);
    // 0: no group is small, so every group goes by its lateral when it holds more than an eighth
    // of the page, by the scan otherwise; the text is the same.
    let mut q = scanned(&[("state", false)]);
    q.records.path = KeyPath::Scan {
        rows: 0,
        walk: crate::query::Walk::Laterals,
    };
    let zero = grouped_read(&q).unwrap();
    assert_eq!(zero.sql, st.sql);
    assert_eq!(zero.params.last(), Some(&Some(Value::Int(0))));
}

#[test]
fn the_split_needs_the_count_of_every_row_as_the_first_measure() {
    // The split compares each group's count with the setting: a first measure other than
    // `count(*)` (a sum, or the count of one column's values) would send a group down the wrong
    // side, or, null, down neither.
    for first in [
        (Agg::Sum, Some(col("t0", "amount"))),
        (Agg::Count, Some(col("t0", "amount"))),
    ] {
        let mut q = scanned(&[("state", false)]);
        q.groups.measures.insert(0, first.clone());
        assert_eq!(
            grouped_read(&q).err().map(|e| e.code()),
            Some("ZN-S302"),
            "{first:?}"
        );
        // The laterals need no count.
        q.records.path = KeyPath::Index;
        assert!(grouped_read(&q).is_ok(), "{first:?}");
    }
}

#[test]
fn a_nullable_key_of_the_scan_compares_as_an_array_in_one_scan_at_any_count() {
    // One nullable key beside a required one: the array on both sides of the semi join and the
    // join back, the required key plain.
    let s = sql(&scanned(&[("state", true), ("kind", false)]));
    assert!(
        s.contains(concat!(
            r#"AND (ARRAY["g1"."state"], "g1"."kind") IN "#,
            r#"(SELECT ARRAY["zn$p"."c0"], "zn$p"."c1" FROM "zn$p" WHERE ("zn$p"."c2" <= $4::int8 "#,
            r#"OR "zn$p"."c2" * 8 <= (SELECT sum("zn$q"."c2") FROM "zn$p" AS "zn$q")))"#
        )),
        "{s}"
    );
    assert!(
        s.contains(concat!(
            r#"ON ARRAY["zn$r"."k0"] = ARRAY["zn$p"."c0"] AND "zn$r"."k1" = "zn$p"."c1" "#,
            r#"LEFT JOIN LATERAL"#
        )),
        "{s}"
    );
    // The large groups' laterals keep their gated branches, each behind the count's gate and the
    // share's.
    assert!(
        s.contains(concat!(
            r#"AND "zn$p"."c2" > $4::int8 AND "zn$p"."c2" * 8 > (SELECT sum("zn$q"."c2") FROM "zn$p" AS "zn$q") "#,
            r#"AND "zn$p"."c0" IS NOT NULL AND "g1"."state" = "zn$p"."c0" "#,
            r#"AND "g1"."kind" = "zn$p"."c1" ORDER BY"#
        )),
        "{s}"
    );
    assert!(
        s.contains(concat!(
            r#"AND "zn$p"."c2" > $4::int8 AND "zn$p"."c2" * 8 > (SELECT sum("zn$q"."c2") FROM "zn$p" AS "zn$q") "#,
            r#"AND "zn$p"."c0" IS NULL AND "g1"."state" IS NULL "#,
            r#"AND "g1"."kind" = "zn$p"."c1" ORDER BY"#
        )),
        "{s}"
    );
    assert!(
        s.contains(r#"PARTITION BY "g1"."state", "g1"."kind" ORDER BY"#),
        "{s}"
    );
    // Past the gated terms of the laterals: the scan still compares arrays, and the laterals read
    // one null-safe branch (two reads of the table in all).
    let keys = [("a", true), ("b", true), ("c", true), ("d", false)];
    assert_eq!(keys.iter().filter(|k| k.1).count(), GATED_NULL_TERMS + 1);
    let s = sql(&scanned(&keys));
    assert_eq!(s.matches(r#"FROM "sales_order" AS "g1""#).count(), 2, "{s}");
    assert!(!s.contains(" UNION ALL "), "{s}");
    assert_eq!(s.matches(" IS NOT DISTINCT FROM ").count(), 3, "{s}");
    // The null-safe branch holds the share's gate too.
    assert!(
        s.contains(concat!(
            r#"AND "zn$p"."c4" > $4::int8 AND "zn$p"."c4" * 8 > (SELECT sum("zn$q"."c4") FROM "zn$p" AS "zn$q") "#,
            r#"AND "g1"."a" IS NOT DISTINCT FROM "zn$p"."c0""#
        )),
        "{s}"
    );
    assert!(
        s.contains(r#"(ARRAY["g1"."a"], ARRAY["g1"."b"], ARRAY["g1"."c"], "g1"."d") IN"#),
        "{s}"
    );
    assert!(
        s.contains(r#"GROUP BY "zn$x"."k0", "zn$x"."k1", "zn$x"."k2", "zn$x"."k3")"#),
        "{s}"
    );
}

#[test]
fn a_scan_without_a_grouping_numbers_the_one_group_without_a_partition() {
    let s = sql(&scanned(&[]));
    assert!(
        s.contains(r#"row_number() OVER (ORDER BY "g1"."name" ASC NULLS LAST, "g1"."id" ASC NULLS LAST) AS "zn$n""#),
        "{s}"
    );
    assert!(!s.contains("PARTITION BY") && !s.contains(" IN ("), "{s}");
    assert!(!s.contains("GROUP BY"), "{s}");
    assert!(
        s.starts_with(r#"SELECT "zn$g"."c0", "zn$g"."a" FROM"#),
        "{s}"
    );
    // The one group is read by the scan when it is small, by the lateral when it is not.
    assert!(
        s.contains(concat!(
            r#"AND EXISTS (SELECT FROM "zn$p" WHERE ("zn$p"."c0" <= $4::int8 "#,
            r#"OR "zn$p"."c0" * 8 <= (SELECT sum("zn$q"."c0") FROM "zn$p" AS "zn$q")))) AS "g1""#
        )),
        "{s}"
    );
    assert!(s.contains(r#"AS "zn$r" ON true LEFT JOIN LATERAL"#), "{s}");
    // The one group holds the whole page, so past `rows` it always passes the share: one read and
    // a top-N, never a sort of the filter.
    assert!(
        s.contains(concat!(
            r#"AND "zn$p"."c0" > $4::int8 "#,
            r#"AND "zn$p"."c0" * 8 > (SELECT sum("zn$q"."c0") FROM "zn$p" AS "zn$q") ORDER BY"#
        )),
        "{s}"
    );
    assert!(
        s.ends_with(r#"AS "zn$l" ON true) AS "zn$g""#),
        "no outer order: {s}"
    );
    // An order of no terms: the window numbers in no order (the model always ends in `id`).
    let mut q = scanned(&[("state", false)]);
    q.records.order.clear();
    let s = sql(&q);
    assert!(
        s.contains(r#"row_number() OVER (PARTITION BY "g1"."state") AS "zn$n""#),
        "{s}"
    );
}

#[test]
fn the_scoped_scan_guards_both_tables_binds_each_value_once_and_keeps_the_key_refs_gated() {
    let mut q = scanned(&[("customer", true)]);
    q.records.filter = Cond::Cmp {
        col: col("g1", "amount"),
        op: CmpOp::Gt,
        value: Value::Int(100),
    };
    q.groups.filter = Cond::Cmp {
        col: col("t0", "amount"),
        op: CmpOp::Gt,
        value: Value::Int(100),
    };
    q.key_refs = vec![RefJoin {
        column: col("t0", "customer"),
        from: TableRef {
            table: id("contacts_contact"),
            alias: id("k1"),
        },
        filter: Cond::True,
        display: Some(id("name")),
        inner: false,
    }];
    let st = scoped_grouped_read(&q).unwrap();
    assert!(
        st.sql.starts_with(concat!(
            r#"SELECT "zn$g"."c0", "zn$g"."c1", "k1"."id" AS "j0", "k1"."d" AS "j1", "zn$g"."a" "#,
            r#"FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS "t") AS "zn$t" "#,
            r#"CROSS JOIN LATERAL (WITH "zn$p" AS MATERIALIZED (SELECT "t0"."customer" AS "c0", "#,
            r#"count(*) AS "c1" FROM "sales_order" AS "t0" WHERE "zn$t"."t" IS NOT NULL AND "#,
            r#""t0"."tenant_id" = $1::int8 AND "t0"."amount" > $2::int8 "#
        )),
        "{}",
        st.sql
    );
    assert!(
        st.sql.contains(concat!(
            r#"FROM "sales_order" AS "g1" WHERE "zn$t"."t" IS NOT NULL AND "g1"."tenant_id" = $1::int8 "#,
            r#"AND "g1"."amount" > $4::int8 AND (ARRAY["g1"."customer"]) IN"#
        )),
        "{}",
        st.sql
    );
    // The scope and filter sit in the WHERE of the numbered rows, so an unreadable row never takes
    // a rank (rule 9).
    let window = st.sql.find("row_number() OVER").unwrap();
    let filtered = st.sql.find(r#""g1"."amount" > $4::int8"#).unwrap();
    let cut = st.sql.find(r#") AS "g1" WHERE "g1"."zn$n" <= "#).unwrap();
    assert!(window < filtered && filtered < cut, "{}", st.sql);
    // The key's lateral reads per group after the page, behind the gate (#848).
    assert!(
        st.sql.contains(concat!(
            r#") AS "zn$g" LEFT JOIN LATERAL (SELECT "k1"."id" AS "id", "k1"."name" AS "d" "#,
            r#"FROM "contacts_contact" AS "k1" WHERE "zn$t"."t" IS NOT NULL AND "#,
            r#""k1"."tenant_id" = $1::int8 AND "k1"."id" = "zn$g"."c0" LIMIT 1 OFFSET 0) AS "k1" ON true "#,
            r#"ORDER BY "zn$g"."c0" ASC NULLS LAST"#
        )),
        "{}",
        st.sql
    );
    // Both sides read behind the tenant gate, the records filter bound once for both.
    assert!(
        st.sql.contains(concat!(
            r#"FROM "sales_order" AS "g1" WHERE "zn$t"."t" IS NOT NULL AND "g1"."tenant_id" = $1::int8 "#,
            r#"AND "g1"."amount" > $4::int8 AND "zn$p"."c1" > $6::int8 "#,
            r#"AND "zn$p"."c1" * 8 > (SELECT sum("zn$q"."c1") FROM "zn$p" AS "zn$q") AND"#
        )),
        "{}",
        st.sql
    );
    assert_eq!(st.sql.matches("$4::int8").count(), 3, "{}", st.sql);
    assert_eq!(
        st.params.len(),
        6,
        "tenant, page filter, limit, records filter, cap, split"
    );
    let guarded = guarded_grouped_read(&q, "2026-12-27T10:00:00Z").unwrap();
    assert!(
        guarded.sql.contains(&format!(
            r#"AS "t" WHERE "{}"($7::text) = 0) AS "zn$t" CROSS JOIN LATERAL (WITH "zn$p""#,
            crate::control::GUARD_FUNCTION
        )),
        "{}",
        guarded.sql
    );
}

#[test]
fn the_scan_joins_refs_and_files_once_after_the_cut() {
    let mut q = scanned(&[("state", true)]);
    q.records.columns.push(col("g1", "customer"));
    q.records.columns.push(col("g1", "photo"));
    q.records.refs = vec![RefJoin {
        column: col("g1", "customer"),
        from: TableRef {
            table: id("contacts_contact"),
            alias: id("r1"),
        },
        filter: Cond::True,
        display: Some(id("name")),
        inner: false,
    }];
    q.records.files = vec![crate::query::FileJoin {
        column: col("g1", "photo"),
        file: id("f2"),
        blob: id("b3"),
    }];
    let s = sql(&q);
    // Once in the scan, once in each of the laterals' two branches.
    assert_eq!(
        s.matches(r#"LEFT JOIN "contacts_contact" AS "r1""#).count(),
        3,
        "{s}"
    );
    assert_eq!(
        s.matches(r#"LEFT JOIN "zn_file" AS "f2""#).count(),
        3,
        "{s}"
    );
    // The joins come after the numbered rows and before the cut, so only kept rows join.
    let joins = s.find(r#"LEFT JOIN "contacts_contact" AS "r1""#).unwrap();
    let numbered = s.find(r#"AS "zn$q")))) AS "g1""#).unwrap();
    let cut = s.find(r#"WHERE "g1"."zn$n" <= $3::int8"#).unwrap();
    assert!(numbered < joins && joins < cut, "{s}");
    assert!(
        s.contains(r#""zn$x"."c10")"#) && !s.contains(r#""zn$x"."c11""#),
        "{s}"
    );
}

#[test]
fn each_refusal_of_the_scan_has_its_code() {
    let mut q = scanned(&[("state", true)]);
    q.records.keys.pop();
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S303"));
    let mut q = scanned(&[("state", true)]);
    q.records.columns.clear();
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S302"));
    let mut q = scanned(&[("state", true)]);
    q.records.cap = super::super::MAX_LIMIT + 1;
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S301"));
    // A records alias that shadows a key join's alias.
    let mut q = scanned(&[("customer", true)]);
    q.key_refs = vec![RefJoin {
        column: col("t0", "customer"),
        from: TableRef {
            table: id("contacts_contact"),
            alias: id("g1"),
        },
        filter: Cond::True,
        display: None,
        inner: false,
    }];
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S304"));
    // A records column on an alias out of scope.
    let mut q = scanned(&[("state", true)]);
    q.records.columns.push(col("t0", "name"));
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S309"));
}

// ── The bounded walk (#881) ──

/// [`grouped`] read along [`KeyPath::Scan`] with its large groups walked from `seek`.
fn walked(keys: &[(&str, bool)], seek: Seek) -> GroupedRead {
    let mut q = grouped(keys);
    q.records.path = KeyPath::Scan {
        rows: SCAN_ROWS,
        walk: Walk::Order { seek },
    };
    q
}

/// The CTE of the walks, `"zn$l"`, of a walked statement.
fn walks(s: &str) -> &str {
    let start = s.find(r#""zn$l" AS MATERIALIZED ("#).unwrap();
    let end = s.find(r#") SELECT "zn$p".*"#).unwrap();
    &s[start..end]
}

#[test]
fn a_walked_key_reads_each_large_group_from_its_seek_bounded_by_its_count() {
    let st = grouped_read(&walked(&[("state", false)], Seek::Extreme)).unwrap();
    let array = concat!(
        r#"array_agg(ROW("zn$x"."c0", "zn$x"."c1") "#,
        r#"ORDER BY "zn$x"."o0" ASC NULLS LAST, "zn$x"."o1" ASC NULLS LAST) AS "a""#
    );
    let select =
        r#"SELECT "g1"."id" AS "c0", "g1"."name" AS "c1", "g1"."name" AS "o0", "g1"."id" AS "o1""#;
    let order = r#"ORDER BY "g1"."name" ASC NULLS LAST, "g1"."id" ASC NULLS LAST"#;
    assert_eq!(
        st.sql,
        [
            r#"SELECT "zn$g"."c0", "zn$g"."c1", "zn$g"."a" FROM (WITH "zn$p" AS MATERIALIZED ("#,
            r#"SELECT "t0"."state" AS "c0", count(*) AS "c1", min("t0"."name") AS "s" "#,
            r#"FROM "sales_order" AS "t0" WHERE "t0"."tenant_id" = $1::int8 GROUP BY "t0"."state" "#,
            r#"ORDER BY "t0"."state" ASC NULLS LAST LIMIT $2::int8), "#,
            // The walks: from the seek, at most the group's count, then the key, then the cut.
            r#""zn$l" AS MATERIALIZED (SELECT "zn$p"."c0", "zn$p"."c1", "zn$w"."a", "zn$w"."n" "#,
            r#"FROM "zn$p" CROSS JOIN LATERAL (SELECT "#,
            array,
            r#", count(*) AS "n" FROM ("#,
            select,
            r#" FROM (SELECT "g1".* FROM (SELECT "g1".* FROM "sales_order" AS "g1" "#,
            r#"WHERE "g1"."tenant_id" = $1::int8 AND "g1"."name" >= "zn$p"."s" "#,
            order,
            r#" LIMIT "zn$p"."c1") AS "g1" WHERE "g1"."state" = "zn$p"."c0" "#,
            order,
            r#" LIMIT $3::int8) AS "g1") AS "zn$x") AS "zn$w" WHERE "zn$p"."c1" > $4::int8) "#,
            r#"SELECT "zn$p".*, COALESCE("zn$r"."a", "zn$l"."a") AS "a" FROM "zn$p" "#,
            r#"LEFT JOIN "zn$l" ON "zn$l"."c0" = "zn$p"."c0" "#,
            // The small groups and the short walks: one scan.
            r#"LEFT JOIN (SELECT "zn$x"."k0", "#,
            array,
            " FROM (",
            select,
            r#", "g1"."state" AS "k0" FROM (SELECT "g1".*, row_number() OVER ("#,
            r#"PARTITION BY "g1"."state" "#,
            order,
            r#") AS "zn$n" FROM "sales_order" AS "g1" WHERE "g1"."tenant_id" = $1::int8 "#,
            r#"AND ("g1"."state") IN (SELECT "zn$p"."c0" FROM "zn$p" WHERE "zn$p"."c1" <= $4::int8 "#,
            r#"UNION ALL SELECT "zn$l"."c0" FROM "zn$l" "#,
            r#"WHERE "zn$l"."n" < least("zn$l"."c1", $3::int8))) "#,
            r#"AS "g1" WHERE "g1"."zn$n" <= $3::int8) AS "zn$x" GROUP BY "zn$x"."k0") AS "zn$r" "#,
            r#"ON "zn$r"."k0" = "zn$p"."c0") AS "zn$g" ORDER BY "zn$g"."c0" ASC NULLS LAST"#,
        ]
        .concat()
    );
    // Tenant, page, cap + 1 and the split's count, each bound once.
    assert_eq!(
        st.params,
        vec![
            Some(Value::Int(7)),
            Some(Value::Int(20)),
            Some(Value::Int(6)),
            Some(Value::Int(SCAN_ROWS.into()))
        ]
    );
}

#[test]
fn the_seek_follows_the_first_terms_direction_and_type() {
    let mut q = walked(&[("state", false)], Seek::Extreme);
    q.records.order[0].dir = Dir::Desc;
    let s = sql(&q);
    assert!(s.contains(r#"max("t0"."name") AS "s""#), "{s}");
    assert!(s.contains(r#""g1"."name" <= "zn$p"."s""#), "{s}");
    // The twin: every term descending nulls first, walked backward from the greatest.
    for o in &mut q.records.order {
        o.dir = Dir::Desc;
        o.nulls_first = true;
    }
    let s = sql(&q);
    assert!(s.contains(r#"max("t0"."name") AS "s""#), "{s}");
    assert!(
        s.contains(concat!(
            r#"AND "g1"."name" <= "zn$p"."s" ORDER BY "g1"."name" DESC NULLS FIRST, "#,
            r#""g1"."id" DESC NULLS FIRST LIMIT "zn$p"."c1""#
        )),
        "{s}"
    );
    // A `bool` first term: `bool_and` ascending, `bool_or` descending.
    let mut q = walked(&[("state", false)], Seek::Bool);
    let s = sql(&q);
    assert!(s.contains(r#"bool_and("t0"."name") AS "s""#), "{s}");
    assert!(s.contains(r#""g1"."name" >= "zn$p"."s""#), "{s}");
    q.records.order[0].dir = Dir::Desc;
    let s = sql(&q);
    assert!(s.contains(r#"bool_or("t0"."name") AS "s""#), "{s}");
    assert!(s.contains(r#""g1"."name" <= "zn$p"."s""#), "{s}");
    // No aggregate for the type: no seek column and the walk starts at the tenant's first row.
    let s = sql(&walked(&[("state", false)], Seek::None));
    assert!(
        !s.contains(r#"AS "s""#) && !s.contains(r#""zn$p"."s""#),
        "{s}"
    );
    assert!(
        s.contains(r#"WHERE "g1"."tenant_id" = $1::int8 ORDER BY "g1"."name" ASC"#),
        "{s}"
    );
}

#[test]
fn a_nullable_walked_key_matches_null_safe_without_branches() {
    let s = sql(&walked(&[("state", true), ("kind", false)], Seek::Extreme));
    let l = walks(&s);
    assert!(
        l.contains(concat!(
            r#"WHERE "g1"."state" IS NOT DISTINCT FROM "zn$p"."c0" "#,
            r#"AND "g1"."kind" = "zn$p"."c1" ORDER BY"#
        )),
        "{l}"
    );
    assert!(!l.contains(" UNION ALL "), "{l}");
    // Both joins compare the nullable key as an array.
    assert!(
        s.contains(concat!(
            r#"LEFT JOIN "zn$l" ON ARRAY["zn$l"."c0"] = ARRAY["zn$p"."c0"] "#,
            r#"AND "zn$l"."c1" = "zn$p"."c1" LEFT JOIN ("#
        )),
        "{s}"
    );
    assert!(
        s.contains(concat!(
            r#"UNION ALL SELECT ARRAY["zn$l"."c0"], "zn$l"."c1" FROM "zn$l" "#,
            r#"WHERE "zn$l"."n" < least("zn$l"."c2", $3::int8)"#
        )),
        "{s}"
    );
    // Two and three nullable keys: still one walk, no branches; the one UNION ALL is the scan's.
    for keys in [
        &[("a", true), ("b", true)][..],
        &[("a", true), ("b", true), ("c", true)][..],
    ] {
        let s = sql(&walked(keys, Seek::Extreme));
        assert!(!walks(&s).contains(" UNION ALL "), "{s}");
        assert_eq!(s.matches(" UNION ALL ").count(), 1, "{s}");
        for (i, (k, _)) in keys.iter().enumerate() {
            let same = format!(r#""g1"."{k}" IS NOT DISTINCT FROM "zn$p"."c{i}""#);
            assert!(walks(&s).contains(&same), "{same}: {s}");
        }
    }
}

#[test]
fn a_walk_without_a_grouping_walks_the_one_group() {
    let s = sql(&walked(&[], Seek::Extreme));
    let l = walks(&s);
    assert!(
        l.contains(r#"SELECT "zn$p"."c0", "zn$w"."a", "zn$w"."n" FROM "zn$p""#),
        "{l}"
    );
    assert!(
        l.contains(r#"LIMIT "zn$p"."c0") AS "g1" ORDER BY "g1"."name""#),
        "no key to match: {l}"
    );
    assert!(s.contains(r#"LEFT JOIN "zn$l" ON true LEFT JOIN ("#), "{s}");
    assert!(
        s.contains(concat!(
            r#"AND EXISTS (SELECT FROM "zn$p" WHERE "zn$p"."c0" <= $4::int8 "#,
            r#"UNION ALL SELECT FROM "zn$l" WHERE "zn$l"."n" < least("zn$l"."c0", $3::int8))"#
        )),
        "{s}"
    );
}

#[test]
fn the_walk_filters_after_its_count_and_joins_refs_and_files_after_its_cut() {
    let mut q = walked(&[("state", false)], Seek::Extreme);
    let amount = Cond::Cmp {
        col: col("g1", "amount"),
        op: CmpOp::Ge,
        value: Value::Int(90),
    };
    q.records.filter = amount;
    q.records.columns.push(col("g1", "customer"));
    q.records.columns.push(col("g1", "photo"));
    q.records.refs = vec![RefJoin {
        column: col("g1", "customer"),
        from: TableRef {
            table: id("contacts_contact"),
            alias: id("r1"),
        },
        filter: Cond::True,
        display: Some(id("name")),
        inner: false,
    }];
    q.records.files = vec![crate::query::FileJoin {
        column: col("g1", "photo"),
        file: id("f2"),
        blob: id("b3"),
    }];
    let st = scoped_grouped_read(&q).unwrap();
    let s = st.sql.as_str();
    let l = walks(s);
    // The innermost read holds the gate, the tenant and the seek only; the filter comes after the
    // count's cut, before the key.
    assert!(
        l.contains(concat!(
            r#"WHERE "zn$t"."t" IS NOT NULL AND "g1"."tenant_id" = $1::int8 "#,
            r#"AND "g1"."name" >= "zn$p"."s" ORDER BY"#
        )),
        "{l}"
    );
    let cut = l.find(r#"LIMIT "zn$p"."c1") AS "g1" WHERE "g1"."amount" >= $3::int8 AND "g1"."state" = "zn$p"."c0""#);
    assert!(cut.is_some(), "{l}");
    // The joins run inside the walks after the cap's cut, once there and once in the scan.
    let joins = l.find(r#"LEFT JOIN "contacts_contact" AS "r1""#).unwrap();
    let capped = l.find(r#"LIMIT $4::int8) AS "g1""#).unwrap();
    assert!(capped < joins, "{l}");
    assert_eq!(
        s.matches(r#"LEFT JOIN "contacts_contact" AS "r1""#).count(),
        2,
        "{s}"
    );
    assert_eq!(
        s.matches(r#"LEFT JOIN "zn_file" AS "f2""#).count(),
        2,
        "{s}"
    );
    // The records' filter is bound once and read by the walks and the scan.
    assert_eq!(s.matches(r#""g1"."amount" >= $3::int8"#).count(), 2, "{s}");
    assert_eq!(st.params.len(), 5, "{:?}", st.params);
}

#[test]
fn each_refusal_of_the_walk_has_its_code() {
    let mut q = walked(&[("state", true)], Seek::Extreme);
    q.records.order.clear();
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S302"));
    let mut q = walked(&[("state", true)], Seek::None);
    q.records.order.clear();
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S302"));
    let mut q = walked(&[("state", true)], Seek::Extreme);
    q.records.order[0].col = col("t0", "name");
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S309"));
    let mut q = walked(&[("state", true)], Seek::Extreme);
    q.records.columns.clear();
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S302"));
    let mut q = walked(&[("state", true)], Seek::Extreme);
    q.records.cap = super::super::MAX_LIMIT + 1;
    assert_eq!(grouped_read(&q).err().map(|e| e.code()), Some("ZN-S301"));
}

/// Groups and records are only read, so a negated `EXISTS` of either filter is an anti join (#989).
#[test]
fn a_negated_exists_of_the_groups_and_of_the_records_is_not_exists() {
    let none = |alias: &str| {
        Cond::Not(Box::new(Cond::Exists(Box::new(crate::query::Exists {
            from: TableRef {
                table: id("sales_line"),
                alias: id("x1"),
            },
            join: vec![(col("x1", "order"), col(alias, "id"))],
            filter: Cond::True,
        }))))
    };
    let mut q = grouped(&[("state", false)]);
    q.groups.filter = none("t0");
    q.records.filter = none("g1");
    let s = sql(&q);
    assert_eq!(
        s.matches(r#" AND NOT EXISTS (SELECT 1 FROM "sales_line""#)
            .count(),
        2,
        "{s}"
    );
    assert!(!s.contains("IS NOT TRUE"), "{s}");
}
