//! The grouped records read's statement: its whole text for one required key, the branches for 0,
//! 1, 2 and 3 nullable keys, no grouping, a twin order, a `ref` key, the scoped and guarded forms,
//! values bound once, and each refusal.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::Ident;
use crate::query::{Aggregate, CmpOp, Cond, TableRef, TenantId};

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
