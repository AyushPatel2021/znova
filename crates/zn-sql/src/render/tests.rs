#![allow(clippy::unwrap_used)]

use super::*;
use crate::query::{CmpOp, Col, Cond, Exists, TableRef};

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

fn col(a: &str, c: &str) -> Col {
    Col {
        alias: id(a),
        column: id(c),
    }
}

fn table(t: &str, a: &str) -> TableRef {
    TableRef {
        table: id(t),
        alias: id(a),
    }
}

fn sel(filter: Cond) -> Select {
    Select {
        tenant: TenantId(7),
        from: table("demo_item", "l"),
        columns: vec![col("l", "id"), col("l", "name")],
        filter,
        order: vec![],
        limit: None,
        offset: None,
    }
}

fn cmp(c: &str, op: CmpOp, v: Value) -> Cond {
    Cond::Cmp {
        col: col("l", c),
        op,
        value: v,
    }
}

const HEAD: &str =
    r#"SELECT "l"."id", "l"."name" FROM "demo_item" AS "l" WHERE "l"."tenant_id" = $1::int8"#;

fn where_of(filter: Cond) -> (String, Vec<Option<Value>>) {
    let s = select(&sel(filter)).unwrap();
    assert!(s.sql.starts_with(HEAD), "{}", s.sql);
    assert_eq!(s.params[0], Some(Value::Int(7)));
    (s.sql[HEAD.len()..].to_owned(), s.params[1..].to_vec())
}

#[test]
fn plain_select_with_order_limit_offset() {
    let mut q = sel(Cond::True);
    q.order = vec![
        OrderBy {
            col: col("l", "name"),
            dir: Dir::Asc,
            nulls_first: false,
        },
        OrderBy {
            col: col("l", "id"),
            dir: Dir::Desc,
            nulls_first: true,
        },
    ];
    q.limit = Some(80);
    q.offset = Some(160);
    let s = select(&q).unwrap();
    assert_eq!(
        s.sql,
        format!(
            r#"{HEAD} ORDER BY "l"."name" ASC NULLS LAST, "l"."id" DESC NULLS FIRST LIMIT $2::int8 OFFSET $3::int8"#
        )
    );
    assert_eq!(
        s.params,
        vec![
            Some(Value::Int(7)),
            Some(Value::Int(80)),
            Some(Value::Int(160))
        ]
    );
}

#[test]
fn scoped_select_sets_the_tenant_first() {
    let s = scoped_select(&sel(cmp("name", CmpOp::Eq, Value::Text("a".into())))).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"SELECT "zn$q".* FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS "t") AS "zn$t" "#,
            r#"CROSS JOIN LATERAL (SELECT "l"."id" AS "c0", "l"."name" AS "c1" FROM "demo_item" AS "l" "#,
            r#"WHERE "zn$t"."t" IS NOT NULL AND "l"."tenant_id" = $1::int8 AND "l"."name" = $2::text OFFSET 0) AS "zn$q""#
        )
    );
    let mut q = sel(Cond::True);
    q.offset = Some(5);
    let s = scoped_select(&q).unwrap();
    assert!(
        s.sql.ends_with(r#"OFFSET $2::int8) AS "zn$q""#),
        "{}",
        s.sql
    );
    assert!(!s.sql.contains("OFFSET 0"));
}

#[test]
fn tenant_setting_is_a_safe_literal() {
    assert!(
        TENANT_SETTING
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_')
    );
    assert_eq!(
        begin(TenantId(-3)),
        "BEGIN; SELECT set_config('zn.tenant_id', '-3', true), pg_current_xact_id()"
    );
    // A read-only opening takes no transaction id.
    assert_eq!(
        begin_read(TenantId(-3)),
        "BEGIN; SELECT set_config('zn.tenant_id', '-3', true)"
    );
    // The policy reads the same setting the reads and writes set.
    assert!(TENANT_POLICY_EXPR.contains(&format!("current_setting('{TENANT_SETTING}', true)")));
    assert!(TENANT_POLICY_EXPR.starts_with("\"tenant_id\" = (SELECT NULLIF("));
}

#[test]
fn select_errors() {
    let mut q = sel(Cond::True);
    q.limit = Some(MAX_LIMIT);
    assert!(select(&q).is_ok());
    q.limit = Some(MAX_LIMIT + 1);
    assert_eq!(
        select(&q),
        Err(RenderError::LimitTooHigh {
            limit: MAX_LIMIT + 1,
            max: MAX_LIMIT
        })
    );
    let mut q = sel(Cond::True);
    q.columns.clear();
    assert_eq!(select(&q), Err(RenderError::Empty("select columns")));
    let mut q = sel(Cond::True);
    q.columns.push(col("x", "id"));
    assert_eq!(select(&q), Err(RenderError::UnknownAlias("x".into())));
    let mut q = sel(Cond::True);
    q.order.push(OrderBy {
        col: col("x", "id"),
        dir: Dir::Asc,
        nulls_first: false,
    });
    assert_eq!(
        scoped_select(&q),
        Err(RenderError::UnknownAlias("x".into()))
    );
}

#[test]
fn comparisons_bind_with_casts() {
    let all = [
        (CmpOp::Eq, Value::Bool(true), " = $2::bool"),
        (CmpOp::Ne, Value::Int(3), " IS DISTINCT FROM $2::int8"),
        (CmpOp::Lt, Value::Float(1.5), " < $2::float8"),
        (CmpOp::Le, Value::Decimal("1.0".into()), " <= $2::numeric"),
        (CmpOp::Gt, Value::Date("2026-01-01".into()), " > $2::date"),
        (
            CmpOp::Ge,
            Value::Timestamp("2026-01-01T00:00:00Z".into()),
            " >= $2::timestamptz",
        ),
        (CmpOp::Eq, Value::Json(serde_json::json!(1)), " = $2::jsonb"),
    ];
    for (op, v, tail) in all {
        let (sql, params) = where_of(cmp("x", op, v.clone()));
        assert_eq!(sql, format!(r#" AND "l"."x"{tail}"#));
        assert_eq!(params, vec![Some(v)]);
    }
}

#[test]
fn in_lists_are_one_array_parameter() {
    let (sql, params) = where_of(Cond::In {
        col: col("l", "id"),
        values: vec![Value::Int(1), Value::Int(2)],
        negated: false,
    });
    assert_eq!(sql, r#" AND "l"."id" = ANY($2::int8[])"#);
    assert_eq!(params, vec![Some(Value::Text("{\"1\",\"2\"}".into()))]);
    let (sql, _) = where_of(Cond::In {
        col: col("l", "name"),
        values: vec![Value::Text("a".into())],
        negated: true,
    });
    assert_eq!(sql, r#" AND "l"."name" <> ALL($2::text[])"#);
    let mixed = sel(Cond::In {
        col: col("l", "id"),
        values: vec![Value::Int(1), Value::Text("2".into())],
        negated: false,
    });
    assert_eq!(
        select(&mixed),
        Err(RenderError::MixedKinds("the list for l.id".into()))
    );
}

#[test]
fn null_and_like() {
    let null = |negated| Cond::IsNull {
        col: col("l", "x"),
        negated,
    };
    assert_eq!(where_of(null(false)).0, r#" AND "l"."x" IS NULL"#);
    assert_eq!(where_of(null(true)).0, r#" AND "l"."x" IS NOT NULL"#);
    let like = |case_insensitive, negated| Cond::Like {
        col: col("l", "name"),
        pattern: "a%".into(),
        case_insensitive,
        negated,
    };
    let (sql, params) = where_of(like(false, false));
    assert_eq!(sql, r#" AND "l"."name" LIKE $2::text ESCAPE E'\\'"#);
    assert_eq!(params, vec![Some(Value::Text("a%".into()))]);
    assert_eq!(
        where_of(like(true, true)).0,
        r#" AND ("l"."name" ILIKE $2::text ESCAPE E'\\') IS NOT TRUE"#
    );
}

#[test]
fn junctions_and_negation() {
    let a = || cmp("a", CmpOp::Eq, Value::Int(1));
    let b = || cmp("b", CmpOp::Eq, Value::Int(2));
    let (sql, params) = where_of(Cond::And(vec![
        a(),
        Cond::Or(vec![b(), Cond::Not(Box::new(a()))]),
    ]));
    assert_eq!(
        sql,
        r#" AND ("l"."a" = $2::int8 AND ("l"."b" = $3::int8 OR ("l"."a" = $4::int8) IS NOT TRUE))"#
    );
    assert_eq!(params.len(), 3);
}

#[test]
fn constants_fold_away_with_their_parameters() {
    let a = || cmp("a", CmpOp::Eq, Value::Int(1));
    let empty_in = |negated| Cond::In {
        col: col("l", "a"),
        values: vec![],
        negated,
    };
    let cases = [
        (Cond::True, ""),
        (Cond::False, " AND FALSE"),
        (Cond::And(vec![]), ""),
        (Cond::Or(vec![]), " AND FALSE"),
        (
            Cond::And(vec![Cond::True, a()]),
            r#" AND "l"."a" = $2::int8"#,
        ),
        (Cond::And(vec![a(), Cond::False]), " AND FALSE"),
        (Cond::Or(vec![a(), Cond::True]), ""),
        (
            Cond::Or(vec![Cond::False, a()]),
            r#" AND "l"."a" = $2::int8"#,
        ),
        (Cond::Not(Box::new(Cond::True)), " AND FALSE"),
        (Cond::Not(Box::new(Cond::Or(vec![]))), ""),
        (empty_in(false), " AND FALSE"),
        (empty_in(true), ""),
        (
            Cond::And(vec![a(), Cond::Or(vec![empty_in(false), Cond::False])]),
            " AND FALSE",
        ),
    ];
    for (c, want) in cases {
        let (sql, params) = where_of(c.clone());
        assert_eq!(sql, want, "{c:?}");
        assert_eq!(params.len(), usize::from(want.contains("$2")), "{c:?}");
    }
}

fn group_exists(filter: Cond) -> Cond {
    Cond::Exists(Box::new(Exists {
        from: table("demo_group", "s"),
        join: vec![(col("s", "id"), col("l", "group"))],
        filter,
    }))
}

#[test]
fn exists_carries_the_tenant_on_the_inner_table() {
    let (sql, params) = where_of(group_exists(Cond::Cmp {
        col: col("s", "name"),
        op: CmpOp::Eq,
        value: Value::Text("blue".into()),
    }));
    assert_eq!(
        sql,
        concat!(
            r#" AND EXISTS (SELECT 1 FROM "demo_group" AS "s" WHERE "s"."tenant_id" = $1::int8"#,
            r#" AND "s"."tenant_id" = "l"."tenant_id" AND "s"."id" = "l"."group""#,
            r#" AND "s"."name" = $2::text)"#
        )
    );
    assert_eq!(params.len(), 1);
    // Nested: the inner tenant join refers to the nearest enclosing alias.
    let nested = group_exists(Cond::Exists(Box::new(Exists {
        from: table("demo_team", "t"),
        join: vec![(col("t", "id"), col("s", "team"))],
        filter: Cond::True,
    })));
    let (sql, _) = where_of(nested);
    assert!(
        sql.contains(r#""t"."tenant_id" = $1::int8 AND "t"."tenant_id" = "s"."tenant_id""#),
        "{sql}"
    );
    assert!(sql.ends_with(r#""t"."id" = "s"."team"))"#), "{sql}");
    assert_eq!(where_of(group_exists(Cond::False)).0, " AND FALSE");
    assert_eq!(
        where_of(Cond::Not(Box::new(group_exists(Cond::True)))).0,
        concat!(
            r#" AND NOT EXISTS (SELECT 1 FROM "demo_group" AS "s" WHERE "s"."tenant_id" = $1::int8"#,
            r#" AND "s"."tenant_id" = "l"."tenant_id" AND "s"."id" = "l"."group")"#
        )
    );
}

#[test]
fn exists_alias_errors() {
    let shadow = Cond::Exists(Box::new(Exists {
        from: table("demo_group", "l"),
        join: vec![],
        filter: Cond::True,
    }));
    assert_eq!(
        select(&sel(shadow)),
        Err(RenderError::DuplicateName("l".into()))
    );
    let unknown = group_exists(Cond::IsNull {
        col: col("q", "x"),
        negated: false,
    });
    assert_eq!(
        select(&sel(unknown)),
        Err(RenderError::UnknownAlias("q".into()))
    );
    // The inner alias is gone after the subquery closes.
    let after = Cond::And(vec![
        group_exists(Cond::True),
        Cond::IsNull {
            col: col("s", "x"),
            negated: false,
        },
    ]);
    assert_eq!(
        select(&sel(after)),
        Err(RenderError::UnknownAlias("s".into()))
    );
}

fn agg() -> Aggregate {
    Aggregate {
        tenant: TenantId(7),
        from: table("sales_order", "o"),
        group_by: vec![col("o", "state")],
        measures: vec![(Agg::Count, None), (Agg::Sum, Some(col("o", "total")))],
        filter: Cond::True,
        limit: Some(10),
    }
}

#[test]
fn aggregates() {
    let s = aggregate(&agg()).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"SELECT "o"."state", count(*), sum("o"."total") FROM "sales_order" AS "o" WHERE "o"."tenant_id" = $1::int8"#,
            r#" GROUP BY "o"."state" ORDER BY "o"."state" ASC NULLS LAST LIMIT $2::int8"#
        )
    );
    let mut q = agg();
    q.group_by.clear();
    q.measures = vec![
        (Agg::Count, Some(col("o", "x"))),
        (Agg::Min, Some(col("o", "x"))),
        (Agg::Max, Some(col("o", "x"))),
        (Agg::Avg, Some(col("o", "x"))),
    ];
    q.limit = None;
    let s = scoped_aggregate(&q).unwrap();
    assert!(
        s.sql.contains(r#"count("o"."x") AS "c0", min("o"."x") AS "c1", max("o"."x") AS "c2", avg("o"."x") AS "c3""#),
        "{}",
        s.sql
    );
    assert!(s.sql.ends_with(r#"OFFSET 0) AS "zn$q""#));
    assert!(!s.sql.contains("GROUP BY"));
}

#[test]
fn aggregate_errors() {
    let mut q = agg();
    q.measures = vec![(Agg::Sum, None)];
    assert_eq!(
        aggregate(&q),
        Err(RenderError::MeasureWithoutColumn(Agg::Sum))
    );
    let mut q = agg();
    q.group_by.clear();
    q.measures.clear();
    assert_eq!(
        aggregate(&q),
        Err(RenderError::Empty("aggregate groups and measures"))
    );
    let mut q = agg();
    q.limit = Some(MAX_LIMIT + 1);
    assert!(matches!(
        aggregate(&q),
        Err(RenderError::LimitTooHigh { .. })
    ));
    let mut q = agg();
    q.group_by = vec![col("x", "y")];
    assert_eq!(aggregate(&q), Err(RenderError::UnknownAlias("x".into())));
    let mut q = agg();
    q.measures = vec![(Agg::Max, Some(col("x", "y")))];
    assert_eq!(aggregate(&q), Err(RenderError::UnknownAlias("x".into())));
}

mod writes;

#[test]
fn a_hidden_reference_compares_as_empty() {
    // The engine's `!=` on a reference whose target the caller may not read: the comparison, or a
    // target outside the read rules. A NULL reference makes the EXISTS false, so the negation holds.
    let hidden = Cond::Exists(Box::new(Exists {
        from: table("demo_unit", "t1"),
        join: vec![(col("t1", "id"), col("l", "unit"))],
        filter: cmp_at("t1", "owner", Value::Int(7)),
    }));
    let (sql, params) = where_of(Cond::Or(vec![
        cmp("unit", CmpOp::Ne, Value::Int(5)),
        Cond::Not(Box::new(hidden)),
    ]));
    assert_eq!(
        sql,
        concat!(
            r#" AND ("l"."unit" IS DISTINCT FROM $2::int8 OR NOT EXISTS (SELECT 1 FROM "demo_unit" "#,
            r#"AS "t1" WHERE "t1"."tenant_id" = $1::int8 AND "t1"."tenant_id" = "l"."tenant_id" "#,
            r#"AND "t1"."id" = "l"."unit" "#,
            r#"AND "t1"."owner" = $3::int8))"#
        )
    );
    assert_eq!(params, [Some(Value::Int(5)), Some(Value::Int(7))]);
}

fn cmp_at(alias: &str, c: &str, v: Value) -> Cond {
    Cond::Cmp {
        col: col(alias, c),
        op: CmpOp::Eq,
        value: v,
    }
}

mod reads;

mod expr;

#[test]
fn a_select_for_update_locks_its_own_table_after_the_order() {
    let mut q = sel(cmp("name", CmpOp::Eq, Value::Text("a".into())));
    q.order = vec![OrderBy {
        col: col("l", "id"),
        dir: Dir::Asc,
        nulls_first: false,
    }];
    let tail = r#"AND "l"."name" = $2::text ORDER BY "l"."id" ASC NULLS LAST"#;
    let s = select_for_update(&q, RowLock::NoKeyUpdate).unwrap();
    assert_eq!(s.sql, format!(r#"{HEAD} {tail} FOR NO KEY UPDATE OF "l""#));
    let delete = select_for_update(&q, RowLock::Update).unwrap();
    assert_eq!(delete.sql, format!(r#"{HEAD} {tail} FOR UPDATE OF "l""#));
    assert_eq!(delete.params, s.params);
    let share = select_for_update(&q, RowLock::KeyShare).unwrap();
    assert_eq!(share.sql, format!(r#"{HEAD} {tail} FOR KEY SHARE OF "l""#));
    assert_eq!(share.params, s.params);
    assert_eq!(
        s.params,
        vec![Some(Value::Int(7)), Some(Value::Text("a".into()))]
    );
    // The plain forms never lock.
    assert!(!select(&q).unwrap().sql.contains("FOR "));
    assert!(!scoped_select(&q).unwrap().sql.contains("FOR "));
    // It refuses what select refuses.
    q.columns.clear();
    for lock in [RowLock::KeyShare, RowLock::NoKeyUpdate, RowLock::Update] {
        assert_eq!(
            select_for_update(&q, lock),
            Err(RenderError::Empty("select columns"))
        );
    }
}

// Appended: guards and locks (C4a).
mod guard;

#[test]
fn a_select_that_skips_locked_rows_locks_without_waiting() {
    let mut q = sel(cmp("name", CmpOp::Eq, Value::Text("a".into())));
    q.order = vec![OrderBy {
        col: col("l", "id"),
        dir: Dir::Asc,
        nulls_first: false,
    }];
    let s = select_for_update_skip_locked(&q).unwrap();
    assert_eq!(
        s.sql,
        format!(
            r#"{HEAD} AND "l"."name" = $2::text ORDER BY "l"."id" ASC NULLS LAST FOR NO KEY UPDATE OF "l" SKIP LOCKED"#
        )
    );
    // The waiting form never skips.
    let waits = select_for_update(&q, RowLock::NoKeyUpdate).unwrap();
    assert_eq!(s.params, waits.params);
    assert!(!waits.sql.contains("SKIP"));
    q.columns.clear();
    assert_eq!(
        select_for_update_skip_locked(&q),
        Err(RenderError::Empty("select columns"))
    );
}

#[test]
fn a_read_that_never_waits_takes_the_lock_its_write_needs() {
    let mut q = sel(cmp("name", CmpOp::Eq, Value::Text("a".into())));
    q.order = vec![OrderBy {
        col: col("l", "id"),
        dir: Dir::Asc,
        nulls_first: false,
    }];
    let tail = r#"AND "l"."name" = $2::text ORDER BY "l"."id" ASC NULLS LAST"#;
    let update = select_skip_locked(&q, RowLock::NoKeyUpdate).unwrap();
    assert_eq!(update, select_for_update_skip_locked(&q).unwrap());
    assert_eq!(
        update.sql,
        format!(r#"{HEAD} {tail} FOR NO KEY UPDATE OF "l" SKIP LOCKED"#)
    );
    let delete = select_skip_locked(&q, RowLock::Update).unwrap();
    assert_eq!(
        delete.sql,
        format!(r#"{HEAD} {tail} FOR UPDATE OF "l" SKIP LOCKED"#)
    );
    assert_eq!(delete.params, update.params);
    q.columns.clear();
    for lock in [RowLock::NoKeyUpdate, RowLock::Update] {
        assert_eq!(
            select_skip_locked(&q, lock),
            Err(RenderError::Empty("select columns"))
        );
    }
}

// ── Row comparisons (keyset pages as one index condition, docs/decisions.md section 3) ──

fn row_of(op: CmpOp, terms: &[(&str, Value)]) -> Cond {
    Cond::Row {
        terms: terms
            .iter()
            .map(|(c, v)| (col("l", c), v.clone()))
            .collect(),
        op,
    }
}

#[test]
fn a_row_comparison_lists_its_columns_then_its_values_each_with_its_cast() {
    let terms = [
        ("at", Value::Timestamp("2026-01-01T00:00:00Z".into())),
        ("name", Value::Text("b".into())),
        ("id", Value::Int(9)),
    ];
    for (op, sign) in [
        (CmpOp::Gt, ">"),
        (CmpOp::Lt, "<"),
        (CmpOp::Ge, ">="),
        (CmpOp::Le, "<="),
        (CmpOp::Eq, "="),
        (CmpOp::Ne, "IS DISTINCT FROM"),
    ] {
        let (sql, params) = where_of(row_of(op, &terms));
        assert_eq!(
            sql,
            format!(
                r#" AND ("l"."at", "l"."name", "l"."id") {sign} ($2::timestamptz, $3::text, $4::int8)"#
            )
        );
        assert_eq!(
            params,
            terms
                .iter()
                .map(|(_, v)| Some(v.clone()))
                .collect::<Vec<_>>()
        );
    }
    // One pair is a parenthesised comparison; inside a junction it keeps its own parentheses.
    let (sql, _) = where_of(row_of(CmpOp::Gt, &[("id", Value::Int(1))]));
    assert_eq!(sql, r#" AND ("l"."id") > ($2::int8)"#);
    let (sql, params) = where_of(Cond::And(vec![
        cmp("name", CmpOp::Eq, Value::Text("a".into())),
        row_of(CmpOp::Lt, &[("at", Value::Int(2)), ("id", Value::Int(3))]),
    ]));
    assert_eq!(
        sql,
        r#" AND ("l"."name" = $2::text AND ("l"."at", "l"."id") < ($3::int8, $4::int8))"#
    );
    assert_eq!(params.len(), 3);
}

#[test]
fn a_row_comparison_is_refused_empty_or_on_an_alias_out_of_scope() {
    assert_eq!(
        select(&sel(row_of(CmpOp::Gt, &[]))),
        Err(RenderError::Empty("a row comparison"))
    );
    // Folding leaves it alone, also beside constants.
    assert_eq!(
        select(&sel(Cond::And(vec![Cond::True, row_of(CmpOp::Gt, &[])]))),
        Err(RenderError::Empty("a row comparison"))
    );
    let stray = Cond::Row {
        terms: vec![
            (col("l", "a"), Value::Int(1)),
            (col("x", "b"), Value::Int(2)),
        ],
        op: CmpOp::Gt,
    };
    assert_eq!(
        select(&sel(stray)),
        Err(RenderError::UnknownAlias("x".into()))
    );
}

// ── The row membership guard (docs/decisions.md 3.1 "Undo", build step 1) ──

fn versions(pairs: &[(i64, i64)]) -> Cond {
    Cond::RowIn {
        cols: vec![col("l", "id"), col("l", "version")],
        rows: pairs
            .iter()
            .map(|(i, v)| vec![Value::Int(*i), Value::Int(*v)])
            .collect(),
    }
}

#[test]
fn a_row_membership_is_one_array_per_column() {
    let (sql, params) = where_of(versions(&[(10, 3), (11, 1)]));
    assert_eq!(
        sql,
        r#" AND ("l"."id", "l"."version") IN (SELECT * FROM unnest($2::int8[], $3::int8[]))"#
    );
    assert_eq!(
        params,
        vec![
            Some(Value::Text("{\"10\",\"11\"}".into())),
            Some(Value::Text("{\"3\",\"1\"}".into())),
        ]
    );
    // The same two parameters for a thousand rows: the statement does not grow with them.
    let many: Vec<(i64, i64)> = (0..1000).map(|i| (i, 1)).collect();
    assert_eq!(where_of(versions(&many)).1.len(), 2);
    // Text columns are text arrays, escaped like an `In` list.
    let (sql, params) = where_of(Cond::RowIn {
        cols: vec![col("l", "name")],
        rows: vec![vec![Value::Text("a\"b".into())]],
    });
    assert_eq!(
        sql,
        r#" AND ("l"."name") IN (SELECT * FROM unnest($2::text[]))"#
    );
    assert_eq!(params, vec![Some(Value::Text("{\"a\\\"b\"}".into()))]);
}

#[test]
fn a_row_membership_with_no_rows_matches_nothing_and_a_bad_one_is_refused() {
    assert_eq!(where_of(versions(&[])).0, " AND FALSE");
    assert_eq!(
        where_of(Cond::Or(vec![versions(&[]), Cond::True])).0,
        "",
        "folded away with its constant"
    );
    let no_cols = sel(Cond::RowIn {
        cols: Vec::new(),
        rows: vec![vec![Value::Int(1)]],
    });
    assert_eq!(
        select(&no_cols),
        Err(RenderError::Empty("a row membership's columns"))
    );
    let empty_both = sel(Cond::RowIn {
        cols: Vec::new(),
        rows: Vec::new(),
    });
    assert_eq!(
        select(&empty_both),
        Err(RenderError::Empty("a row membership's columns"))
    );
    let narrow = sel(Cond::RowIn {
        cols: vec![col("l", "id"), col("l", "version")],
        rows: vec![vec![Value::Int(1), Value::Int(2)], vec![Value::Int(3)]],
    });
    assert_eq!(
        select(&narrow),
        Err(RenderError::RowWidth {
            row: 1,
            expected: 2,
            got: 1
        })
    );
    let mixed = sel(Cond::RowIn {
        cols: vec![col("l", "id"), col("l", "version")],
        rows: vec![
            vec![Value::Int(1), Value::Int(2)],
            vec![Value::Int(3), Value::Text("4".into())],
        ],
    });
    assert_eq!(
        select(&mixed),
        Err(RenderError::MixedKinds("the rows for l.version".into()))
    );
    let stray = sel(Cond::RowIn {
        cols: vec![col("x", "id")],
        rows: vec![vec![Value::Int(1)]],
    });
    assert_eq!(select(&stray), Err(RenderError::UnknownAlias("x".into())));
}

#[test]
fn a_row_membership_holds_at_most_a_page_of_rows() {
    let at: Vec<(i64, i64)> = (1..=i64::try_from(crate::render::MAX_ROW_IN_ROWS).unwrap_or(0))
        .map(|i| (i, 1))
        .collect();
    assert_eq!(at.len(), 10_000);
    assert_eq!(where_of(versions(&at)).1.len(), 2, "at the limit: rendered");
    let mut over = at;
    over.push((10_001, 1));
    assert_eq!(
        select(&sel(versions(&over))),
        Err(RenderError::TooManyRows {
            got: 10_001,
            max: 10_000
        })
    );
    assert_eq!(
        RenderError::TooManyRows {
            got: 10_001,
            max: 10_000
        }
        .to_string(),
        "ZN-S314: a row membership holds 10001 rows, above the maximum 10000"
    );
}

#[test]
fn a_row_membership_moves_with_its_alias() {
    let moved = versions(&[(1, 2)]).rebase(&id("l"), &id("k"));
    assert_eq!(
        moved,
        Cond::RowIn {
            cols: vec![col("k", "id"), col("k", "version")],
            rows: vec![vec![Value::Int(1), Value::Int(2)]],
        }
    );
}

// Appended: caller checks (decisions 2.2 "Caller checks").
mod failing;

// Appended: money (docs/decisions.md 7.20).
mod money;

// Appended: bulk inserts (docs/decisions.md 7.26 part 6).
mod bulk;

// Appended: the readable ones of listed ids of several tables (#955).
mod listed;

// Appended: a negated `EXISTS` in reads and in writes (#989).
mod negated;
