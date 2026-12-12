//! `Guard` and `Lock` texts.

use super::*;
use crate::query::{Check, Guard, Lock, Probe, Verdict};

fn rows(ids: Vec<i64>, fail: Cond) -> Probe {
    Probe::Rows {
        from: table("demo_item", "l"),
        ids,
        fail,
    }
}

fn absent(ids: Vec<i64>, ok: Cond) -> Probe {
    Probe::Absent {
        from: table("demo_group", "g"),
        ids,
        ok,
    }
}

fn check(verdict: Verdict, op: u32, rows: Probe) -> Check {
    Check { verdict, op, rows }
}

#[test]
fn a_guard_is_one_select_calling_zn_guard_per_check_in_order() {
    let q = Guard {
        tenant: TenantId(7),
        checks: vec![
            check(
                Verdict::OutOfScope,
                3,
                rows(
                    vec![5, 4, 5],
                    cmp("name", CmpOp::Eq, Value::Text("x".into())),
                ),
            ),
            check(
                Verdict::Reference,
                4,
                absent(
                    vec![9],
                    Cond::Cmp {
                        col: col("g", "name"),
                        op: CmpOp::Ne,
                        value: Value::Text("hidden".into()),
                    },
                ),
            ),
            check(Verdict::Check(2), 5, rows(vec![1], Cond::True)),
        ],
    };
    let s = guard(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"SELECT zn_guard(ARRAY(SELECT "l"."id" FROM "demo_item" AS "l" WHERE "l"."tenant_id" = $1::int8 "#,
            r#"AND "l"."id" = ANY($2::int8[]) AND "l"."name" = $3::text ORDER BY "l"."id" LIMIT 10), "#,
            r#"'ZNV03', $4::int4, $5::int4), "#,
            r#"zn_guard(ARRAY(SELECT "zn$x"."id" FROM unnest($6::int8[]) AS "zn$x" ("id") WHERE NOT EXISTS "#,
            r#"(SELECT 1 FROM "demo_group" AS "g" WHERE "g"."tenant_id" = $1::int8 AND "g"."id" = "zn$x"."id" "#,
            r#"AND "g"."name" IS DISTINCT FROM $7::text) ORDER BY 1 LIMIT 10), 'ZNV04', $8::int4, $9::int4), "#,
            r#"zn_guard(ARRAY(SELECT "l"."id" FROM "demo_item" AS "l" WHERE "l"."tenant_id" = $1::int8 "#,
            r#"AND "l"."id" = ANY($10::int8[]) ORDER BY "l"."id" LIMIT 10), 'ZNV05', $11::int4, $12::int4)"#,
        )
    );
    let text = |s: &str| Some(Value::Text(s.into()));
    assert_eq!(
        s.params,
        vec![
            Some(Value::Int(7)),
            // Sorted, without repeats.
            text("{4,5}"),
            text("x"),
            Some(Value::Int(3)),
            Some(Value::Int(0)),
            text("{9}"),
            text("hidden"),
            Some(Value::Int(4)),
            Some(Value::Int(0)),
            text("{1}"),
            Some(Value::Int(5)),
            // The check's index rides as the rule.
            Some(Value::Int(2)),
        ]
    );
}

#[test]
fn a_guard_without_checks_or_ids_is_malformed() {
    let q = |checks| Guard {
        tenant: TenantId(7),
        checks,
    };
    assert_eq!(
        guard(&q(vec![])),
        Err(RenderError::Guard("a guard holds no check"))
    );
    for probe in [rows(vec![], Cond::True), absent(vec![], Cond::True)] {
        let e = guard(&q(vec![check(Verdict::Missing, 0, probe)])).unwrap_err();
        assert_eq!(e, RenderError::Guard("a probe lists no id"));
        assert_eq!(e.code(), "ZN-S317");
    }
    // A condition naming an alias out of scope is the renderer's usual error.
    let stray = check(
        Verdict::Missing,
        0,
        rows(
            vec![1],
            Cond::IsNull {
                col: col("zz", "name"),
                negated: false,
            },
        ),
    );
    assert_eq!(
        guard(&q(vec![stray])),
        Err(RenderError::UnknownAlias("zz".into()))
    );
}

#[test]
fn every_verdict_has_its_sqlstate_and_comes_back_from_it() {
    for (v, state) in [
        (Verdict::Missing, "ZNV01"),
        (Verdict::Version, "ZNV02"),
        (Verdict::OutOfScope, "ZNV03"),
        (Verdict::Reference, "ZNV04"),
        (Verdict::Check(9), "ZNV05"),
    ] {
        assert_eq!(v.sqlstate(), state);
        assert_eq!(Verdict::from_sqlstate(state, v.rule()), Some(v));
    }
    assert_eq!(Verdict::Check(9).rule(), 9);
    assert_eq!(Verdict::Missing.rule(), 0);
    assert_eq!(Verdict::from_sqlstate("ZNV06", 1), None);
    assert_eq!(Verdict::from_sqlstate("23505", 0), None);
}

#[test]
fn a_lock_takes_rows_in_id_order_and_raises_past_its_cap() {
    let q = Lock {
        tenant: TenantId(7),
        from: table("demo_item", "l"),
        rows: cmp("name", CmpOp::Eq, Value::Text("x".into())),
        cap: 50,
    };
    let s = lock(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"WITH "zn$l" AS MATERIALIZED (SELECT "l"."id" FROM "demo_item" AS "l" WHERE "l"."tenant_id" = $1::int8 "#,
            r#"AND "l"."name" = $2::text ORDER BY "l"."id" LIMIT $3::int8 FOR NO KEY UPDATE OF "l") "#,
            r#"SELECT "zn$l"."id" FROM "zn$l" WHERE (SELECT zn_guard(ARRAY(SELECT "zn$l"."id" FROM "zn$l" "#,
            r#"ORDER BY 1 OFFSET $4::int8), 'ZNV06', 0, $5::int4)) = 0 ORDER BY "zn$l"."id""#,
        )
    );
    assert_eq!(
        s.params,
        vec![
            Some(Value::Int(7)),
            Some(Value::Text("x".into())),
            Some(Value::Int(51)),
            Some(Value::Int(50)),
            Some(Value::Int(50)),
        ]
    );
    assert_eq!(
        lock(&Lock {
            cap: 0,
            ..q.clone()
        }),
        Err(RenderError::Guard("a lock's cap is 0"))
    );
    // The cap is bound as int4: at its largest value it binds one more, above it is refused.
    let int4 = i32::MAX.unsigned_abs();
    let max = lock(&Lock {
        cap: int4,
        ..q.clone()
    })
    .unwrap();
    assert_eq!(max.params[2], Some(Value::Int(i64::from(int4) + 1)));
    let over = lock(&Lock { cap: int4 + 1, ..q }).unwrap_err();
    assert_eq!(over.code(), "ZN-S317");
}

#[test]
fn op_and_check_numbers_fit_int4() {
    let int4 = i32::MAX.unsigned_abs();
    let one = |verdict, op| {
        guard(&Guard {
            tenant: TenantId(7),
            checks: vec![check(verdict, op, rows(vec![1], Cond::True))],
        })
    };
    assert!(one(Verdict::Check(int4), int4).is_ok());
    for (verdict, op) in [(Verdict::Missing, int4 + 1), (Verdict::Check(int4 + 1), 0)] {
        assert_eq!(one(verdict, op).unwrap_err().code(), "ZN-S317");
    }
}

#[test]
fn keep_links_deletes_the_unlisted_readable_links_of_one_source_in_one_statement() {
    let q = crate::query::KeepLinks {
        tenant: TenantId(7),
        table: id("demo_item__tags"),
        source: id("source"),
        target: id("target"),
        source_id: 5,
        keep: vec![3, 1],
        of: table("demo_tag", "t0"),
        readable: Cond::Cmp {
            col: col("t0", "name"),
            op: CmpOp::Ne,
            value: Value::Text("hidden".into()),
        },
    };
    let s = keep_links(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"DELETE FROM "demo_item__tags" AS "zn$k" WHERE "zn$k"."tenant_id" = $1::int8 "#,
            r#"AND "zn$k"."source" = $2::int8 AND NOT ("zn$k"."target" = ANY($3::int8[])) "#,
            r#"AND EXISTS (SELECT 1 FROM "demo_tag" AS "t0" WHERE "t0"."tenant_id" = $1::int8 "#,
            r#"AND "t0"."id" = "zn$k"."target" AND "t0"."name" IS DISTINCT FROM $4::text)"#,
        )
    );
    assert_eq!(
        s.params,
        vec![
            Some(Value::Int(7)),
            Some(Value::Int(5)),
            Some(Value::Text("{3,1}".into())),
            Some(Value::Text("hidden".into())),
        ]
    );
    // Keeping nothing binds an empty array: every readable link goes. The text never grows.
    let none = keep_links(&crate::query::KeepLinks {
        keep: vec![],
        ..q.clone()
    })
    .unwrap();
    assert_eq!(none.sql, s.sql);
    assert_eq!(none.params[2], Some(Value::Text("{}".into())));
    let many = keep_links(&crate::query::KeepLinks {
        keep: (1..=1000).collect(),
        ..q.clone()
    })
    .unwrap();
    assert_eq!((many.sql == s.sql, many.params.len()), (true, 4));
    // A condition naming an alias out of scope is refused.
    let stray = keep_links(&crate::query::KeepLinks {
        readable: Cond::IsNull {
            col: col("zz", "name"),
            negated: false,
        },
        ..q
    });
    assert_eq!(stray, Err(RenderError::UnknownAlias("zz".into())));
}
