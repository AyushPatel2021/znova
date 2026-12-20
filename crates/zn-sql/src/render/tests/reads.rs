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
        order: vec![OrderBy {
            col: col("n1", "id"),
            dir: Dir::Desc,
            nulls_first: true,
        }],
        cap: 100,
    }
}

fn read_of(refs: Vec<RefJoin>, nested: Vec<Nested>, count: Option<u32>) -> Read {
    Read {
        root: root(Cond::True),
        refs,
        nested,
        count,
        names: crate::query::Names::default(),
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
