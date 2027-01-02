//! One-statement reads: joins, nested arrays, the capped count, and the conditions placed on joined
//! tables.

use super::*;
use crate::query::{Nested, Read, RefJoin};

fn root(filter: Cond) -> Select {
    Select {
        tenant: TenantId(7),
        from: table("demo_item", "t0"),
        columns: vec![col("t0", "id")],
        filter,
        order: vec![OrderBy {
            col: col("t0", "id"),
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit: Some(50),
        offset: None,
    }
}

fn group_join(filter: Cond) -> RefJoin {
    RefJoin {
        column: col("t0", "group"),
        from: table("demo_group", "r1"),
        filter,
        display: Some(id("name")),
        inner: false,
    }
}

fn lines() -> Nested {
    Nested {
        from: table("demo_line", "n1"),
        columns: vec![col("n1", "id"), col("n1", "qty")],
        join: (col("n1", "item"), col("t0", "id")),
        filter: Cond::True,
        refs: vec![RefJoin {
            column: col("n1", "unit"),
            from: table("demo_unit", "r2"),
            filter: Cond::True,
            display: None,
            inner: true,
        }],
        files: Vec::new(),
        order: vec![OrderBy {
            col: col("n1", "id"),
            dir: Dir::Desc,
            nulls_first: true,
        }],
        cap: 100,
        masks: Vec::new(),
    }
}

fn read_of(refs: Vec<RefJoin>, nested: Vec<Nested>, count: Option<u32>) -> Read {
    Read {
        root: root(Cond::True),
        refs,
        files: Vec::new(),
        nested,
        count,
        names: crate::query::Names::default(),
        keyset: None,
        arms: Vec::new(),
        masks: Vec::new(),
    }
}

const SCOPE: &str =
    r#"(SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS "t") AS "zn$t" "#;

#[test]
fn a_reference_joins_under_its_scope() {
    let q = read_of(
        vec![group_join(cmp_at("r1", "name", Value::Text("red".into())))],
        vec![],
        None,
    );
    let s = scoped_read(&q).unwrap();
    assert_eq!(
        s.sql,
        [
            r#"SELECT "zn$q".* FROM "#,
            SCOPE,
            r#"CROSS JOIN LATERAL (SELECT "t0"."id" AS "c0", "r1"."id" AS "c1", "r1"."name" AS "c2" "#,
            // The page first, under the root's alias; the join runs for its rows only.
            r#"FROM (SELECT "t0".* FROM "demo_item" AS "t0" WHERE "zn$t"."t" IS NOT NULL AND "t0"."tenant_id" = $1::int8 "#,
            r#"ORDER BY "t0"."id" ASC NULLS LAST LIMIT $3::int8) AS "t0" "#,
            r#"LEFT JOIN "demo_group" AS "r1" ON "r1"."tenant_id" = $1::int8 "#,
            r#"AND "r1"."id" = "t0"."group" AND "r1"."tenant_id" = "t0"."tenant_id" AND "r1"."name" = $2::text "#,
            r#"ORDER BY "t0"."id" ASC NULLS LAST OFFSET 0) AS "zn$q""#,
        ]
        .concat()
    );
    assert_eq!(
        s.params,
        [
            Some(Value::Int(7)),
            Some(Value::Text("red".into())),
            Some(Value::Int(50))
        ]
    );
    // The plain form: no tenant setting, no fence.
    let s = read(&q).unwrap();
    assert!(
        s.sql
            .starts_with(r#"SELECT "zn$q".* FROM (SELECT "t0"."id" AS "c0""#),
        "{}",
        s.sql
    );
    assert!(
        s.sql
            .ends_with(r#"ORDER BY "t0"."id" ASC NULLS LAST) AS "zn$q""#),
        "{}",
        s.sql
    );
}

#[test]
fn nested_rows_aggregate_in_a_lateral_with_their_cap() {
    let s = read(&read_of(vec![], vec![lines()], None)).unwrap();
    assert_eq!(
        s.sql,
        [
            r#"SELECT "zn$q".* FROM (SELECT "t0"."id" AS "c0", "zn$n0"."a" AS "c1" FROM (SELECT "t0".* "#,
            r#"FROM "demo_item" AS "t0" WHERE "t0"."tenant_id" = $1::int8 ORDER BY "t0"."id" ASC NULLS LAST "#,
            r#"LIMIT $3::int8) AS "t0" "#,
            r#"LEFT JOIN LATERAL (SELECT array_agg(ROW("zn$x"."c0", "zn$x"."c1", "zn$x"."c2") "#,
            r#"ORDER BY "zn$x"."o0" DESC NULLS FIRST) AS "a" FROM (SELECT "n1"."id" AS "c0", "n1"."qty" AS "c1", "#,
            r#""r2"."id" AS "c2", "n1"."id" AS "o0" FROM "demo_line" AS "n1" JOIN "demo_unit" AS "r2" "#,
            r#"ON "r2"."tenant_id" = $1::int8 AND "r2"."id" = "n1"."unit" AND "r2"."tenant_id" = "n1"."tenant_id" "#,
            r#"WHERE "n1"."tenant_id" = $1::int8 AND "n1"."item" = "t0"."id" AND "n1"."tenant_id" = "t0"."tenant_id" "#,
            r#"ORDER BY "n1"."id" DESC NULLS FIRST LIMIT $2::int8) AS "zn$x") AS "zn$n0" ON true "#,
            r#"ORDER BY "t0"."id" ASC NULLS LAST) AS "zn$q""#,
        ]
        .concat()
    );
    // The cap reads one row more, which is how the answer knows there were more.
    assert_eq!(s.params[1], Some(Value::Int(101)));
}

#[test]
fn the_count_is_a_lateral_beside_the_page() {
    let mut q = read_of(vec![], vec![], Some(10_000));
    q.root.filter = cmp_at("t0", "name", Value::Text("a".into()));
    let s = scoped_read(&q).unwrap();
    assert_eq!(
        s.sql,
        [
            r#"SELECT "zn$c"."n", "zn$q".* FROM "#,
            SCOPE,
            r#"CROSS JOIN LATERAL (SELECT count(*) AS "n" FROM (SELECT 1 FROM "demo_item" AS "t0" "#,
            r#"WHERE "zn$t"."t" IS NOT NULL AND "t0"."tenant_id" = $1::int8 AND "t0"."name" = $2::text "#,
            r#"LIMIT $3::int8) AS "zn$k") AS "zn$c" LEFT JOIN LATERAL (SELECT TRUE AS "zn$p", "#,
            r#""t0"."id" AS "c0" FROM (SELECT "t0".* FROM "demo_item" AS "t0" WHERE "zn$t"."t" IS NOT NULL AND "#,
            r#""t0"."tenant_id" = $1::int8 AND "t0"."name" = $4::text ORDER BY "t0"."id" ASC NULLS LAST "#,
            r#"LIMIT $5::int8) AS "t0" ORDER BY "t0"."id" ASC NULLS LAST OFFSET 0) AS "zn$q" ON true"#,
        ]
        .concat()
    );
    assert_eq!(s.params[2], Some(Value::Int(10_001)));
    let plain = read(&q).unwrap();
    assert!(
        plain.sql.starts_with(
            r#"SELECT "zn$c"."n", "zn$q".* FROM (SELECT count(*) AS "n" FROM (SELECT 1 FROM "demo_item" AS "t0" WHERE "t0"."tenant_id""#
        ),
        "{}",
        plain.sql
    );
    assert!(
        plain.sql.ends_with(r#") AS "zn$q" ON true"#),
        "{}",
        plain.sql
    );
}

#[test]
fn an_exists_in_a_join_correlates_with_the_joined_table() {
    // The root's own `Exists` correlates with t0, the join's with r1, though both are written in
    // one statement.
    let exists = |outer: &str| {
        Cond::Exists(Box::new(Exists {
            from: table("demo_unit", "t1"),
            join: vec![(col("t1", "owner"), col(outer, "id"))],
            filter: Cond::True,
        }))
    };
    let mut q = read_of(
        vec![group_join(exists("t0").rebase(&id("t0"), &id("r1")))],
        vec![],
        None,
    );
    q.root.filter = exists("t0");
    let s = read(&q).unwrap();
    assert!(
        s.sql.contains(
            r#"ON "r1"."tenant_id" = $1::int8 AND "r1"."id" = "t0"."group" AND "r1"."tenant_id" = "t0"."tenant_id" AND EXISTS (SELECT 1 FROM "demo_unit" AS "t1" WHERE "t1"."tenant_id" = $1::int8 AND "t1"."tenant_id" = "r1"."tenant_id" AND "t1"."owner" = "r1"."id")"#
        ),
        "{}",
        s.sql
    );
    assert!(
        s.sql.contains(
            r#"WHERE "t0"."tenant_id" = $1::int8 AND EXISTS (SELECT 1 FROM "demo_unit" AS "t1" WHERE "t1"."tenant_id" = $1::int8 AND "t1"."tenant_id" = "t0"."tenant_id" AND "t1"."owner" = "t0"."id")"#
        ),
        "{}",
        s.sql
    );
}

#[test]
fn read_errors() {
    let mut q = read_of(vec![], vec![], None);
    q.root.columns.clear();
    assert_eq!(read(&q).unwrap_err().code(), "ZN-S302");
    let mut q = read_of(vec![], vec![], Some(MAX_LIMIT + 1));
    assert_eq!(read(&q).unwrap_err().code(), "ZN-S301");
    q.count = None;
    q.root.limit = Some(MAX_LIMIT + 1);
    assert_eq!(read(&q).unwrap_err().code(), "ZN-S301");
    let mut n = lines();
    n.cap = MAX_LIMIT + 1;
    assert_eq!(
        read(&read_of(vec![], vec![n], None)).unwrap_err().code(),
        "ZN-S301"
    );
    let mut n = lines();
    n.columns.clear();
    assert_eq!(
        read(&read_of(vec![], vec![n], None)).unwrap_err().code(),
        "ZN-S302"
    );
    // A join that shadows the root alias, one on an alias out of scope, a nested correlation out of
    // scope.
    let mut shadow = group_join(Cond::True);
    shadow.from.alias = id("t0");
    assert_eq!(
        read(&read_of(vec![shadow], vec![], None))
            .unwrap_err()
            .code(),
        "ZN-S304"
    );
    let mut stray = group_join(Cond::True);
    stray.column = col("zz", "group");
    assert_eq!(
        read(&read_of(vec![stray], vec![], None))
            .unwrap_err()
            .code(),
        "ZN-S309"
    );
    let mut n = lines();
    n.join.1 = col("zz", "id");
    assert_eq!(
        read(&read_of(vec![], vec![n], None)).unwrap_err().code(),
        "ZN-S309"
    );
    let mut n = lines();
    n.order[0].col = col("zz", "id");
    assert_eq!(
        read(&read_of(vec![], vec![n], None)).unwrap_err().code(),
        "ZN-S309"
    );
    let mut q = read_of(vec![], vec![], None);
    q.root.columns = vec![col("zz", "id")];
    assert_eq!(read(&q).unwrap_err().code(), "ZN-S309");
}

#[test]
fn rebase_moves_one_alias_everywhere() {
    let at = |a: &str| {
        Cond::And(vec![
            cmp_at(a, "x", Value::Int(1)),
            Cond::In {
                col: col(a, "y"),
                values: vec![Value::Int(2)],
                negated: false,
            },
            Cond::IsNull {
                col: col(a, "z"),
                negated: true,
            },
            Cond::Like {
                col: col(a, "w"),
                pattern: "a%".into(),
                case_insensitive: true,
                negated: false,
            },
            Cond::Or(vec![Cond::True, Cond::Not(Box::new(Cond::False))]),
            Cond::Exists(Box::new(Exists {
                from: table("demo_unit", "t1"),
                join: vec![(col("t1", "owner"), col(a, "id"))],
                filter: Cond::And(vec![
                    cmp_at("t1", "k", Value::Int(3)),
                    cmp_at(a, "v", Value::Int(4)),
                ]),
            })),
            Cond::Row {
                terms: vec![(col(a, "r"), Value::Int(5)), (col(a, "id"), Value::Int(6))],
                op: CmpOp::Gt,
            },
        ])
    };
    assert_eq!(at("t0").rebase(&id("t0"), &id("r1")), at("r1"));
    assert_eq!(at("t5").rebase(&id("t0"), &id("r1")), at("t5"));
}

#[test]
fn the_joins_run_before_the_cut_only_when_they_must() {
    let one_level = |q: &Read| {
        let s = read(q).unwrap();
        !s.sql.contains(r#"(SELECT "t0".* FROM"#)
    };
    let joined = || read_of(vec![group_join(Cond::True)], vec![lines()], None);
    assert!(
        !one_level(&joined()),
        "a limit, a root order, no inner join: the page first"
    );
    // No limit: nothing to cut.
    let mut q = joined();
    q.root.limit = None;
    assert!(one_level(&q));
    // An inner join drops root rows, so it must run before the limit.
    let mut q = joined();
    q.refs[0].inner = true;
    assert!(one_level(&q));
    // A sort on a joined column needs the join first.
    let mut q = joined();
    q.root.order.insert(
        0,
        OrderBy {
            col: col("r1", "name"),
            dir: Dir::Asc,
            nulls_first: false,
        },
    );
    assert!(one_level(&q));
    // Both forms bind the same values in the same order.
    let mut q = joined();
    q.root.offset = Some(100);
    let cut = read(&q).unwrap();
    q.refs[0].inner = true;
    let flat = read(&q).unwrap();
    assert_eq!(cut.params, flat.params);
    assert!(
        cut.sql
            .contains(r#"LIMIT $3::int8 OFFSET $4::int8) AS "t0""#),
        "{}",
        cut.sql
    );
}

// ── Keyset pages split by runs (docs/decisions.md section 3 "Keyset pages split by runs") ──

/// The sales order's `d DESC NULLS LAST` (nullable), `n`, `id`, after `(d, n, id)`.
fn split_order() -> Vec<OrderBy> {
    let term = |name: &str, dir: Dir| OrderBy {
        col: col("t0", name),
        dir,
        nulls_first: false,
    };
    vec![
        term("d", Dir::Desc),
        term("n", Dir::Asc),
        term("id", Dir::Asc),
    ]
}

/// A page of the split order after `after`, its whole order held by an index, with `budget`.
fn split_read(after: &[Option<Value>], budget: usize, count: Option<u32>) -> Read {
    let order = split_order();
    let mut q = read_of(vec![], vec![], count);
    q.root.filter = cmp_at("t0", "state", Value::Text("open".into()));
    q.keyset = Some(Box::new(crate::keyset::split(
        &order,
        after,
        &[true, false, false],
        3,
        budget,
    )));
    q.root.order = order;
    q
}

/// `q` with its keyset written into its filter as `cond`, as before the split.
fn in_filter(q: &Read, cond: &Cond) -> Read {
    let mut q = q.clone();
    q.root.filter = Cond::And(vec![q.root.filter.clone(), cond.clone()]);
    q.keyset = None;
    q
}

fn values() -> [Option<Value>; 3] {
    [
        Some(Value::Int(5)),
        Some(Value::Text("A-1".into())),
        Some(Value::Int(9)),
    ]
}

#[test]
fn one_branch_is_written_where_the_keyset_was() {
    // A cursor in the null group: one branch, `d IS NULL AND (n, id) > (..)`.
    let after = [None, Some(Value::Text("A-1".into())), Some(Value::Int(9))];
    let q = split_read(&after, 9, Some(100));
    let k = q.keyset.clone().unwrap();
    assert_eq!(k.branches.len(), 1);
    // The page holds the branch exactly as a filter would; the count the nested condition.
    let mut uncounted = q.clone();
    uncounted.count = None;
    assert_eq!(
        scoped_read(&uncounted).unwrap(),
        scoped_read(&in_filter(&uncounted, &k.branches[0])).unwrap()
    );
    let s = scoped_read(&q).unwrap();
    let count = scoped_read(&in_filter(&q, &k.nested)).unwrap();
    let cut = |sql: &str| sql.find("LEFT JOIN LATERAL").unwrap_or(0);
    assert_eq!(s.sql[..cut(&s.sql)], count.sql[..cut(&count.sql)]);
    assert!(
        s.sql.contains(
            r#"AND ("t0"."d" IS NULL AND ("t0"."n", "t0"."id") > ($8::text, $9::int8))) ORDER BY"#
        ),
        "{}",
        s.sql
    );
    // An order of one run renders exactly as when its keyset sat in the filter.
    let mut one = read_of(vec![], vec![], None);
    let order = [split_order()[1].clone(), split_order()[2].clone()];
    let after = [Some(Value::Text("A-1".into())), Some(Value::Int(9))];
    one.keyset = Some(Box::new(crate::keyset::split(
        &order,
        &after,
        &[false, false],
        2,
        9,
    )));
    one.root.order = order.to_vec();
    let before = in_filter(&one, &crate::keyset(&order, &after, &[false, false]));
    assert_eq!(scoped_read(&one).unwrap(), scoped_read(&before).unwrap());
}

#[test]
fn several_branches_are_a_chain_each_limited_to_what_is_left() {
    let q = split_read(&values(), 9, None);
    assert_eq!(q.keyset.as_ref().map(|k| k.branches.len()), Some(3));
    let s = scoped_read(&q).unwrap();
    let part = |i: usize, branch: &str, limit: &str| {
        [
            format!(
                r#""zn$b{i}" AS MATERIALIZED (SELECT "t0"."tenant_id", "t0"."id", "t0"."d", "t0"."n" FROM "demo_item" AS "t0" WHERE "#
            ),
            r#""zn$t"."t" IS NOT NULL AND "t0"."tenant_id" = $1::int8 AND "t0"."state" = $2::text"#
                .to_owned(),
            branch.to_owned(),
            r#" ORDER BY "t0"."d" DESC NULLS LAST, "t0"."n" ASC NULLS LAST, "t0"."id" ASC NULLS LAST LIMIT "#
                .to_owned(),
            limit.to_owned(),
            ")".to_owned(),
        ]
        .concat()
    };
    let want = [
        r#"SELECT "zn$q".* FROM "#.to_owned(),
        SCOPE.to_owned(),
        r#"CROSS JOIN LATERAL (SELECT "t0"."id" AS "c0" FROM (WITH "#.to_owned(),
        part(
            0,
            r#" AND ("t0"."d" = $3::int8 AND ("t0"."n", "t0"."id") > ($4::text, $5::int8))"#,
            "$6::int8",
        ),
        r#", "zn$r1" AS MATERIALIZED (SELECT $6::int8 - (SELECT count(*) FROM "zn$b0") AS "r"), "#
            .to_owned(),
        part(
            1,
            r#" AND "t0"."d" < $3::int8"#,
            r#"(SELECT "r" FROM "zn$r1")"#,
        ),
        r#", "zn$r2" AS MATERIALIZED (SELECT (SELECT "r" FROM "zn$r1") - (SELECT count(*) FROM "zn$b1") AS "r"), "#
            .to_owned(),
        part(2, r#" AND "t0"."d" IS NULL"#, r#"(SELECT "r" FROM "zn$r2")"#),
        r#" SELECT * FROM "zn$b0" UNION ALL SELECT * FROM "zn$b1" UNION ALL SELECT * FROM "zn$b2" LIMIT $6::int8) "#
            .to_owned(),
        r#"AS "t0" ORDER BY "t0"."d" DESC NULLS LAST, "t0"."n" ASC NULLS LAST, "t0"."id" ASC NULLS LAST "#
            .to_owned(),
        r#"OFFSET 0) AS "zn$q""#.to_owned(),
    ]
    .concat();
    assert_eq!(s.sql, want);
    // Each cursor value and the page's size are bound once.
    assert_eq!(
        s.params,
        [
            Some(Value::Int(7)),
            Some(Value::Text("open".into())),
            Some(Value::Int(5)),
            Some(Value::Text("A-1".into())),
            Some(Value::Int(9)),
            Some(Value::Int(50)),
        ]
    );
}

#[test]
fn the_count_keeps_the_nested_condition_beside_a_chain() {
    let q = split_read(&values(), 9, Some(100));
    let s = scoped_read(&q).unwrap();
    let (count, page) = s.sql.split_at(s.sql.find("LEFT JOIN LATERAL").unwrap());
    // The count: the rows from the cursor on, nested, its values bound once and shared.
    assert!(
        count.contains(r#""t0"."d" < $3::int8 OR "t0"."d" IS NULL"#),
        "{count}"
    );
    assert!(!count.contains("zn$b"), "{count}");
    assert!(
        page.contains(r#""t0"."d" = $3::int8 AND ("t0"."n", "t0"."id") > ($4::text, $5::int8)"#),
        "{page}"
    );
    // Tenant, filter (twice: once for the count, once for every part), the three cursor values,
    // the count's cap and the page's size.
    assert_eq!(s.params.len(), 8, "{:?}", s.params);
    // The plain form is the same chain without the tenant setting.
    let plain = read(&q).unwrap();
    assert!(
        plain.sql.contains(r#"FROM (WITH "zn$b0" AS MATERIALIZED"#),
        "{}",
        plain.sql
    );
    assert!(!plain.sql.contains("zn$t"), "{}", plain.sql);
}

#[test]
fn an_offset_or_a_page_not_cut_first_keeps_the_nested_form() {
    let q = split_read(&values(), 9, None);
    let nested = q.keyset.clone().unwrap().nested;
    let mut offset = q.clone();
    offset.root.offset = Some(10);
    assert_eq!(
        scoped_read(&offset).unwrap(),
        scoped_read(&in_filter(&offset, &nested)).unwrap()
    );
    // So does an offset with one branch (a cursor in the null group), the same rows either way.
    let mut null = split_read(
        &[None, Some(Value::Text("A-1".into())), Some(Value::Int(9))],
        9,
        None,
    );
    null.root.offset = Some(10);
    let k = null.keyset.clone().unwrap();
    assert_eq!(k.branches.len(), 1);
    assert_eq!(
        scoped_read(&null).unwrap(),
        scoped_read(&in_filter(&null, &k.nested)).unwrap()
    );
    // An inner root join runs before the cut, so the page is one level.
    let mut joined = q.clone();
    joined.refs = vec![group_join(Cond::True)];
    joined.refs[0].inner = true;
    assert_eq!(
        scoped_read(&joined).unwrap(),
        scoped_read(&in_filter(&joined, &nested)).unwrap()
    );
    // A budget of 1 is the nested form too.
    let one = split_read(&values(), 1, None);
    assert_eq!(
        scoped_read(&one).unwrap(),
        scoped_read(&in_filter(&one, &nested)).unwrap()
    );
}

#[test]
fn thirty_nullable_terms_split_whole_bind_no_more_than_the_nested_form() {
    // The extreme an index holds: 30 nullable terms, then `id`, split whole into 61 branches.
    let mut order: Vec<OrderBy> = (0..30)
        .map(|i| OrderBy {
            col: col("t0", &format!("c{i}")),
            dir: Dir::Asc,
            nulls_first: false,
        })
        .collect();
    order.push(split_order()[2].clone());
    let after: Vec<Option<Value>> = (0..31).map(|i| Some(Value::Int(1000 + i))).collect();
    let mut nullable = vec![true; 30];
    nullable.push(false);
    let mut q = read_of(vec![], vec![], Some(100));
    q.keyset = Some(Box::new(crate::keyset::split(
        &order, &after, &nullable, 31, 61,
    )));
    q.root.order = order;
    assert_eq!(q.keyset.as_ref().map(|k| k.branches.len()), Some(61));
    let split = scoped_read(&q).unwrap();
    let nested = scoped_read(&in_filter(&q, &q.keyset.clone().unwrap().nested)).unwrap();
    assert!(
        split.params.len() <= nested.params.len(),
        "{} against {}",
        split.params.len(),
        nested.params.len()
    );
    // Tenant, 31 cursor values once, the count's cap and the page's size.
    assert_eq!(split.params.len(), 34);
    assert_eq!(split.sql.len(), 120_076, "the text's length, pinned");
}

#[test]
fn a_chain_part_selects_every_root_column_the_statement_names_and_no_other() {
    // Each place a root column may be named, each with a column of its own: the select list, the
    // order, a join's column and its scope (inside an `EXISTS`), a nested read's join, scope,
    // columns, order and joins. Columns of other aliases (`n1`, `x`, `r2`) are never listed.
    let at = |name: &str| col("t0", name);
    let exists = |a: &str| {
        Cond::Exists(Box::new(crate::query::Exists {
            from: table("demo_group", "x"),
            join: vec![(col("x", "id"), at(a))],
            filter: Cond::Not(Box::new(Cond::Row {
                terms: vec![(col("x", "k"), Value::Int(1))],
                op: CmpOp::Gt,
            })),
        }))
    };
    let mut q = read_of(
        vec![RefJoin {
            filter: Cond::Or(vec![Cond::False, exists("d")]),
            ..group_join(Cond::True)
        }],
        vec![Nested {
            join: (col("n1", "item"), at("e")),
            filter: Cond::And(vec![
                Cond::IsNull {
                    col: at("f"),
                    negated: false,
                },
                Cond::Like {
                    col: at("h"),
                    pattern: "a%".into(),
                    case_insensitive: false,
                    negated: false,
                },
                Cond::In {
                    col: at("i"),
                    values: vec![Value::Int(1)],
                    negated: false,
                },
            ]),
            columns: vec![col("n1", "id"), at("j")],
            order: vec![OrderBy {
                col: at("k"),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            refs: vec![RefJoin {
                column: at("l"),
                from: table("demo_unit", "r2"),
                filter: Cond::Cmp {
                    col: at("m"),
                    op: CmpOp::Eq,
                    value: Value::Int(1),
                },
                display: None,
                inner: true,
            }],
            ..lines()
        }],
        None,
    );
    q.root.columns = vec![at("a"), at("id")];
    q.root.order.insert(
        0,
        OrderBy {
            col: at("b"),
            dir: Dir::Desc,
            nulls_first: false,
        },
    );
    let names: Vec<String> = super::super::read::read_columns(&q)
        .iter()
        .map(|c| c.as_str().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "tenant_id",
            "id",
            "a",
            "b",
            "d",
            "e",
            "f",
            "group",
            "h",
            "i",
            "j",
            "k",
            "l",
            "m"
        ]
    );
}

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

fn photo(parent: &str, file: &str, blob: &str) -> crate::query::FileJoin {
    crate::query::FileJoin {
        column: col(parent, "photo__file"),
        file: id(file),
        blob: id(blob),
    }
}

#[test]
fn a_file_column_joins_its_file_and_blob_under_the_tenant() {
    let mut q = read_of(vec![group_join(Cond::True)], vec![], None);
    q.files = vec![photo("t0", "r2", "r3")];
    let s = read(&q).unwrap();
    assert_eq!(
        s.sql,
        [
            r#"SELECT "zn$q".* FROM (SELECT "t0"."id" AS "c0", "r1"."id" AS "c1", "r1"."name" AS "c2", "#,
            r#""r2"."id" AS "c3", "r2"."name" AS "c4", "r2"."type" AS "c5", "r3"."size" AS "c6", "r3"."state" AS "c7" "#,
            r#"FROM (SELECT "t0".* FROM "demo_item" AS "t0" WHERE "t0"."tenant_id" = $1::int8 "#,
            r#"ORDER BY "t0"."id" ASC NULLS LAST LIMIT $2::int8) AS "t0" "#,
            r#"LEFT JOIN "demo_group" AS "r1" ON "r1"."tenant_id" = $1::int8 "#,
            r#"AND "r1"."id" = "t0"."group" AND "r1"."tenant_id" = "t0"."tenant_id" "#,
            r#"LEFT JOIN "zn_file" AS "r2" ON "r2"."tenant_id" = $1::int8 "#,
            r#"AND "r2"."id" = "t0"."photo__file" AND "r2"."tenant_id" = "t0"."tenant_id" "#,
            r#"LEFT JOIN "zn_blob" AS "r3" ON "r3"."tenant_id" = $1::int8 "#,
            r#"AND "r3"."id" = "r2"."blob_id" AND "r3"."tenant_id" = "r2"."tenant_id" "#,
            r#"ORDER BY "t0"."id" ASC NULLS LAST) AS "zn$q""#,
        ]
        .concat()
    );
    // Outer joins only: the page is still cut first, and the joins run for its rows.
}

#[test]
fn a_nested_row_carries_its_files_after_its_references() {
    let mut n = lines();
    n.files = vec![photo("n1", "r3", "r4")];
    let s = read(&read_of(vec![], vec![n], None)).unwrap();
    assert!(
        s.sql.contains(concat!(
            r#"array_agg(ROW("zn$x"."c0", "zn$x"."c1", "zn$x"."c2", "zn$x"."c3", "zn$x"."c4", "#,
            r#""zn$x"."c5", "zn$x"."c6", "zn$x"."c7") "#
        )),
        "{}",
        s.sql
    );
    assert!(
        s.sql.contains(concat!(
            r#""r2"."id" AS "c2", "r3"."id" AS "c3", "r3"."name" AS "c4", "r3"."type" AS "c5", "#,
            r#""r4"."size" AS "c6", "r4"."state" AS "c7", "n1"."id" AS "o0""#
        )),
        "{}",
        s.sql
    );
    assert!(
        s.sql.contains(concat!(
            r#"LEFT JOIN "zn_file" AS "r3" ON "r3"."tenant_id" = $1::int8 AND "r3"."id" = "n1"."photo__file" "#,
            r#"AND "r3"."tenant_id" = "n1"."tenant_id" LEFT JOIN "zn_blob" AS "r4" ON "r4"."tenant_id" = $1::int8 "#,
            r#"AND "r4"."id" = "r3"."blob_id" AND "r4"."tenant_id" = "r3"."tenant_id" WHERE "#
        )),
        "{}",
        s.sql
    );
}

#[test]
fn a_file_join_refuses_a_shadowing_alias_and_a_column_out_of_scope() {
    let with = |f| {
        let mut q = read_of(vec![], vec![], None);
        q.files = vec![f];
        read(&q).map(|_| ()).map_err(|e| e.code())
    };
    assert_eq!(with(photo("t0", "t0", "r2")), Err("ZN-S304"));
    assert_eq!(with(photo("t0", "r1", "r1")), Err("ZN-S304"));
    assert_eq!(with(photo("x9", "r1", "r2")), Err("ZN-S309"));
    assert_eq!(with(photo("t0", "r1", "r2")), Ok(()));
}

// ── One branch per rule (docs/decisions.md section 5 "Indexes for declared paths", *One branch per rule*) ──

/// A page of the split order under `seller = 4 OR state = 'draft'`, read as its two arms.
fn armed(count: Option<u32>) -> Read {
    let mut q = read_of(vec![], vec![], count);
    let seller = cmp_at("t0", "seller", Value::Int(4));
    let draft = cmp_at("t0", "state", Value::Text("draft".into()));
    q.root.filter = Cond::Or(vec![seller.clone(), draft.clone()]);
    q.root.order = split_order();
    q.arms = vec![seller, draft];
    q
}

const ORDER: &str =
    r#" ORDER BY "t0"."d" DESC NULLS LAST, "t0"."n" ASC NULLS LAST, "t0"."id" ASC NULLS LAST"#;

#[test]
fn arms_are_one_ordered_limited_branch_each_kept_once() {
    let s = scoped_read(&armed(None)).unwrap();
    let branch = |arm: &str| {
        [
            r#"(SELECT "t0"."tenant_id", "t0"."id", "t0"."d", "t0"."n" FROM "demo_item" AS "t0" WHERE "#,
            r#""zn$t"."t" IS NOT NULL AND "t0"."tenant_id" = $1::int8 AND "#,
            arm,
            ORDER,
            " LIMIT $4::int8)",
        ]
        .concat()
    };
    let want = [
        r#"SELECT "zn$q".* FROM "#.to_owned(),
        SCOPE.to_owned(),
        r#"CROSS JOIN LATERAL (SELECT "t0"."id" AS "c0" FROM (SELECT DISTINCT ON ("t0"."d", "t0"."n", "t0"."id") * FROM ("#.to_owned(),
        branch(r#""t0"."seller" = $2::int8"#),
        " UNION ALL ".to_owned(),
        branch(r#""t0"."state" = $3::text"#),
        r#") AS "t0""#.to_owned(),
        ORDER.to_owned(),
        r#" LIMIT $4::int8) AS "t0""#.to_owned(),
        ORDER.to_owned(),
        r#" OFFSET 0) AS "zn$q""#.to_owned(),
    ]
    .concat();
    assert_eq!(s.sql, want);
    // Each arm's value once, the page's size once for every branch; the `OR` is never bound.
    assert_eq!(
        s.params,
        [
            Some(Value::Int(7)),
            Some(Value::Int(4)),
            Some(Value::Text("draft".into())),
            Some(Value::Int(50)),
        ]
    );
    // The plain form is the same union without the tenant setting.
    let plain = read(&armed(None)).unwrap();
    assert!(plain.sql.contains("SELECT DISTINCT ON ("), "{}", plain.sql);
    assert!(!plain.sql.contains("zn$t"), "{}", plain.sql);
}

#[test]
fn an_arm_stands_where_its_or_stood_among_the_conjuncts() {
    // `open AND (x AND (seller = 4 OR (state = draft OR seller = 5)))`: the `OR` found through the
    // nested `AND`s and its conditions through the nested `OR`s; every other conjunct kept.
    let open = cmp_at("t0", "stage", Value::Text("open".into()));
    let x = cmp_at("t0", "x", Value::Int(1));
    let (seller, draft, five) = (
        cmp_at("t0", "seller", Value::Int(4)),
        cmp_at("t0", "state", Value::Text("draft".into())),
        cmp_at("t0", "seller", Value::Int(5)),
    );
    let mut q = armed(None);
    q.root.filter = Cond::And(vec![
        open.clone(),
        Cond::And(vec![
            x.clone(),
            Cond::Or(vec![
                seller.clone(),
                Cond::Or(vec![draft.clone(), five.clone()]),
            ]),
        ]),
    ]);
    q.arms = vec![seller.clone(), draft.clone(), five.clone()];
    let s = scoped_read(&q).unwrap();
    for arm in [
        r#""t0"."seller" = $4::int8"#,
        r#""t0"."state" = $5::text"#,
        r#""t0"."seller" = $6::int8"#,
    ] {
        let want = format!(
            r#"AND ("t0"."stage" = $2::text AND ("t0"."x" = $3::int8 AND {arm})) ORDER BY"#
        );
        assert_eq!(s.sql.matches(&want).count(), 1, "{want} in {}", s.sql);
    }
    assert_eq!(s.sql.matches(" UNION ALL ").count(), 2, "{}", s.sql);
    // Arms that are not the conditions of one `OR` of the filter, in order, read it whole.
    let plain = |q: &Read| {
        let mut q = q.clone();
        q.arms = Vec::new();
        scoped_read(&q).unwrap()
    };
    for arms in [
        vec![draft.clone(), seller.clone(), five.clone()],
        vec![seller.clone(), draft.clone()],
        vec![seller.clone(), Cond::Or(vec![draft.clone(), five.clone()])],
        vec![x.clone(), open.clone()],
    ] {
        let mut other = q.clone();
        other.arms = arms;
        assert_eq!(
            scoped_read(&other).unwrap(),
            plain(&other),
            "{:?}",
            other.arms
        );
    }
    // An `OR` of the arms that is not a conjunct of the filter reads it whole: under a `not` (the
    // arms would read the rows it refuses) or beside another condition in an outer `OR` (they
    // would miss that condition's rows).
    let or = Cond::Or(vec![
        seller.clone(),
        Cond::Or(vec![draft.clone(), five.clone()]),
    ]);
    for filter in [
        Cond::And(vec![open.clone(), x.clone()]),
        Cond::Not(Box::new(or.clone())),
        Cond::And(vec![open.clone(), Cond::Not(Box::new(or.clone()))]),
        Cond::Or(vec![x.clone(), or.clone()]),
        Cond::And(vec![open.clone(), Cond::Or(vec![or.clone(), x.clone()])]),
    ] {
        let mut other = q.clone();
        other.root.filter = filter;
        assert_eq!(
            scoped_read(&other).unwrap(),
            plain(&other),
            "{:?}",
            other.root.filter
        );
    }
}

#[test]
fn each_arm_reads_the_keyset_as_its_own_chain_or_branch() {
    // Three branches: a chain inside each arm, its parts and remainders named by the arm.
    let mut q = armed(None);
    q.keyset = split_read(&values(), 9, None).keyset;
    let s = scoped_read(&q).unwrap();
    for arm in ["a0", "a1"] {
        for name in ["b0", "b1", "b2"] {
            let part = format!(r#""zn${arm}{name}" AS MATERIALIZED (SELECT"#);
            assert_eq!(s.sql.matches(&part).count(), 1, "{part} in {}", s.sql);
        }
        let union = format!(
            r#" SELECT * FROM "zn${arm}b0" UNION ALL SELECT * FROM "zn${arm}b1" UNION ALL SELECT * FROM "zn${arm}b2" LIMIT "#
        );
        assert!(s.sql.contains(&union), "{}", s.sql);
    }
    assert!(!s.sql.contains(r#""zn$b0""#), "{}", s.sql);
    assert!(
        s.sql
            .contains(r#"AND "t0"."seller" = $2::int8 AND ("t0"."d" = $4::int8"#),
        "the arm, then the branch, with the cursor values bound once: {}",
        s.sql
    );
    // Tenant, the arms' two values, three cursor values, the page's size.
    assert_eq!(s.params.len(), 7, "{:?}", s.params);
    // One branch (a cursor in the null group) is written in each arm's filter.
    let mut one = armed(None);
    one.keyset = split_read(
        &[None, Some(Value::Text("A-1".into())), Some(Value::Int(9))],
        9,
        None,
    )
    .keyset;
    let s = scoped_read(&one).unwrap();
    assert!(!s.sql.contains("WITH"), "{}", s.sql);
    assert_eq!(
        s.sql
            .matches(r#""t0"."d" IS NULL AND ("t0"."n", "t0"."id") > ($3::text, $4::int8)"#)
            .count(),
        2,
        "{}",
        s.sql
    );
}

#[test]
fn the_count_reads_the_filter_alone_beside_arms() {
    let s = scoped_read(&armed(Some(100))).unwrap();
    let (count, page) = s.sql.split_at(s.sql.find("LEFT JOIN LATERAL").unwrap());
    // Every row the filter matches once, whatever arm holds it.
    assert!(
        count.ends_with(r#""t0"."tenant_id" = $1::int8 AND ("t0"."seller" = $2::int8 OR "t0"."state" = $3::text) LIMIT $4::int8) AS "zn$k") AS "zn$c" "#),
        "{count}"
    );
    assert!(!count.contains("DISTINCT"), "{count}");
    assert!(page.contains("SELECT DISTINCT ON ("), "{page}");
    assert!(!page.contains(" OR "), "{page}");
}

#[test]
fn arms_are_read_only_where_a_union_keeps_the_page() {
    let plain = |q: &Read| {
        let mut q = q.clone();
        q.arms = Vec::new();
        scoped_read(&q).unwrap()
    };
    // One arm is the filter alone.
    let mut one = armed(Some(100));
    one.arms.truncate(1);
    assert_eq!(scoped_read(&one).unwrap(), plain(&one));
    // An offset, a page not cut first (an inner root join, no limit), and an order not ending
    // in `id` read the filter as one level.
    let mut offset = armed(None);
    offset.root.offset = Some(10);
    assert_eq!(scoped_read(&offset).unwrap(), plain(&offset));
    let mut joined = armed(None);
    joined.refs = vec![group_join(Cond::True)];
    joined.refs[0].inner = true;
    assert_eq!(scoped_read(&joined).unwrap(), plain(&joined));
    let mut unlimited = armed(None);
    unlimited.root.limit = None;
    assert_eq!(scoped_read(&unlimited).unwrap(), plain(&unlimited));
    let mut untied = armed(None);
    untied.root.order.pop();
    assert_eq!(scoped_read(&untied).unwrap(), plain(&untied));
    // An arm on an alias out of scope fails the statement, like the filter would.
    let mut bad = armed(None);
    let stray = cmp_at("x9", "state", Value::Int(1));
    bad.root.filter = Cond::Or(vec![bad.arms[0].clone(), stray.clone()]);
    bad.arms[1] = stray;
    assert!(scoped_read(&bad).is_err());
}

/// `seller = 4 OR state = 'draft'` read as its arms beside an `in` list, a row membership, and an
/// equal number under two casts.
fn armed_with_lists() -> Read {
    let mut q = armed(None);
    let either = q.root.filter.clone();
    q.root.filter = Cond::And(vec![
        Cond::In {
            col: col("t0", "k"),
            values: vec![Value::Int(1), Value::Int(2)],
            negated: false,
        },
        Cond::RowIn {
            cols: vec![col("t0", "a"), col("t0", "b")],
            rows: vec![
                vec![Value::Int(1), Value::Int(2)],
                vec![Value::Int(3), Value::Int(4)],
            ],
        },
        cmp_at("t0", "m", Value::Int(1)),
        cmp_at("t0", "p", Value::Decimal("1".into())),
        either,
    ]);
    q
}

#[test]
fn arms_bind_each_list_once() {
    // #666: an `in` list and a row membership's columns are bound once for every arm, like the
    // comparisons: the armed page binds exactly what the plain read binds.
    let plain = |q: &Read| {
        let mut q = q.clone();
        q.arms = Vec::new();
        scoped_read(&q).unwrap()
    };
    let q = armed_with_lists();
    let s = scoped_read(&q).unwrap();
    assert!(s.sql.contains("SELECT DISTINCT ON ("), "{}", s.sql);
    assert_eq!(s.params.len(), plain(&q).params.len(), "{:?}", s.params);
    // Tenant, the list, the two membership columns, `1` as `int8` and as `numeric` (equal text,
    // other casts: two parameters), the arms' two values, the page's size.
    assert_eq!(s.params.len(), 9, "{:?}", s.params);
    assert_eq!(
        s.sql.matches(r#""t0"."k" = ANY($2::int8[])"#).count(),
        2,
        "{}",
        s.sql
    );
    assert_eq!(
        s.sql
            .matches("IN (SELECT * FROM unnest($3::int8[], $4::int8[]))")
            .count(),
        2,
        "{}",
        s.sql
    );
    assert_eq!(s.sql.matches(r#""t0"."m" = $5::int8"#).count(), 2);
    assert_eq!(s.sql.matches(r#""t0"."p" = $6::numeric"#).count(), 2);
    // With a keyset read as a chain in each arm, the cursor values come once more on both sides.
    let mut chained = armed_with_lists();
    chained.keyset = split_read(&values(), 9, None).keyset;
    let s = scoped_read(&chained).unwrap();
    assert!(s.sql.contains(r#""zn$a1b2""#), "{}", s.sql);
    assert_eq!(s.params.len(), plain(&chained).params.len());
    assert_eq!(s.params.len(), 9 + 3, "{:?}", s.params);
}

/// `k` arms of `seller` beside `lists` `in` lists: `lists + k + 2` filter nodes (the `AND`, the
/// lists, the `OR` and its arms).
fn listed(k: i64, lists: i64) -> Read {
    let arms: Vec<Cond> = (0..k)
        .map(|n| cmp_at("t0", "seller", Value::Int(n)))
        .collect();
    let mut conjuncts: Vec<Cond> = (0..lists)
        .map(|i| Cond::In {
            col: col("t0", "k"),
            values: vec![Value::Int(2 * i), Value::Int(2 * i + 1)],
            negated: true,
        })
        .collect();
    conjuncts.push(Cond::Or(arms.clone()));
    let mut q = armed(None);
    q.root.filter = Cond::And(conjuncts);
    q.arms = arms;
    q
}

#[test]
fn arms_read_up_to_their_node_bound_and_the_filter_whole_past_it() {
    // #666: arms times filter nodes at `MAX_ARM_NODES` read as arms, binding what the plain read
    // binds; one node past, the filter whole, the plain statement itself (the same rows).
    let plain = |q: &Read| {
        let mut q = q.clone();
        q.arms = Vec::new();
        scoped_read(&q).unwrap()
    };
    let max = i64::try_from(crate::render::MAX_ARM_NODES).unwrap();
    for k in [2, 7] {
        let at = max / k - k - 2;
        let q = listed(k, at);
        assert!(crate::render::arms_fit(&q.root.filter, q.arms.len()));
        let s = scoped_read(&q).unwrap();
        assert_eq!(s.sql.matches("SELECT DISTINCT ON (").count(), 1, "{k} arms");
        // Tenant, the lists, the arms' values, the page's size: each once.
        assert_eq!(s.params.len(), usize::try_from(1 + at + k + 1).unwrap());
        assert_eq!(s.params.len(), plain(&q).params.len());
        let past = listed(k, at + 1);
        assert!(!crate::render::arms_fit(&past.root.filter, past.arms.len()));
        assert_eq!(scoped_read(&past).unwrap(), plain(&past), "{k} arms");
    }
    // 10,000 lists, the largest `ZN_FILTER_NODES` (zn-engine's `MAX_FILTER_NODES_SETTING`), with
    // seven arms: read whole. Bound per arm before #666 they passed the wire's 65,535 parameters
    // (`ZN-S306`).
    let largest = listed(7, 10_000);
    let s = scoped_read(&largest).unwrap();
    assert_eq!(s, plain(&largest));
    assert_eq!(s.params.len(), 1 + 10_000 + 7 + 1);
    // The count stops at the bound, whatever the filter's depth: nested groups count each level.
    let mut deep = Cond::True;
    for _ in 0..crate::render::MAX_ARM_NODES {
        deep = Cond::Not(Box::new(deep));
    }
    assert!(!crate::render::arms_fit(&deep, 1));
    assert!(crate::render::arms_fit(
        &Cond::True,
        crate::render::MAX_ARM_NODES
    ));
    assert!(!crate::render::arms_fit(
        &Cond::And(vec![Cond::True]),
        crate::render::MAX_ARM_NODES
    ));
}

#[test]
fn a_chain_part_selects_a_root_file_join_column() {
    // #666: a part selects only the columns `read_columns` lists, so a root file join's column
    // not in the select list must be among them, or the statement fails (no such column).
    let mut q = armed(None);
    q.files = vec![photo("t0", "r1", "r2")];
    let names: Vec<String> = super::super::read::read_columns(&q)
        .iter()
        .map(|c| c.as_str().to_owned())
        .collect();
    assert_eq!(names, ["tenant_id", "id", "d", "n", "photo__file"]);
    let s = scoped_read(&q).unwrap();
    assert_eq!(
        s.sql
            .matches(r#""t0"."n", "t0"."photo__file" FROM "demo_item" AS "t0""#)
            .count(),
        2,
        "{}",
        s.sql
    );
    // A nested row's file names the nested alias, never a root column.
    let mut nested = armed(None);
    nested.nested = vec![Nested {
        files: vec![photo("n1", "r3", "r4")],
        ..lines()
    }];
    let names: Vec<String> = super::super::read::read_columns(&nested)
        .iter()
        .map(|c| c.as_str().to_owned())
        .collect();
    assert!(!names.contains(&"photo__file".to_owned()), "{names:?}");
}
