//! `Failing` texts and answers (caller checks).

use super::*;
use crate::query::{Failing, FailingCheck};
use crate::render::failing::failing_rows;

fn check(t: &str, a: &str, rows: Vec<(i64, u32)>, pass: Cond) -> FailingCheck {
    FailingCheck {
        from: table(t, a),
        rows,
        pass,
    }
}

#[test]
fn a_failing_read_is_one_select_a_branch_per_check_in_order() {
    let q = Failing {
        tenant: TenantId(7),
        checks: vec![
            check(
                "demo_item",
                "t0",
                vec![(5, 0), (4, 2), (5, 3)],
                Cond::Or(vec![
                    Cond::IsNull {
                        col: col("t0", "company"),
                        negated: false,
                    },
                    Cond::In {
                        col: col("t0", "company"),
                        values: vec![Value::Int(3), Value::Int(4)],
                        negated: false,
                    },
                ]),
            ),
            check("demo_group", "t0", vec![(9, 1)], Cond::True),
        ],
    };
    let s = failing(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"(SELECT 0, "zn$w"."pos" FROM unnest($2::int8[], $3::int4[]) AS "zn$w" ("id", "pos") "#,
            r#"JOIN "demo_item" AS "t0" ON "t0"."tenant_id" = $1::int8 AND "t0"."id" = "zn$w"."id" "#,
            r#"WHERE (("t0"."company" IS NULL OR "t0"."company" = ANY($4::int8[]))) IS NOT TRUE "#,
            r#"ORDER BY "zn$w"."pos" LIMIT 1) UNION ALL "#,
            r#"(SELECT 1, "zn$w"."pos" FROM unnest($5::int8[], $6::int4[]) AS "zn$w" ("id", "pos") "#,
            r#"JOIN "demo_group" AS "t0" ON "t0"."tenant_id" = $1::int8 AND "t0"."id" = "zn$w"."id" "#,
            r#"WHERE (TRUE) IS NOT TRUE ORDER BY "zn$w"."pos" LIMIT 1)"#,
        )
    );
    let text = |s: &str| Some(Value::Text(s.into()));
    // Ids and positions pair by index: a row written by two ops is listed twice.
    assert_eq!(
        s.params,
        vec![
            Some(Value::Int(7)),
            text("{5,4,5}"),
            text("{0,2,3}"),
            text(r#"{"3","4"}"#),
            text("{9}"),
            text("{1}"),
        ]
    );
}

#[test]
fn a_failing_read_of_nothing_is_refused_before_anything_is_sent() {
    let empty = Failing {
        tenant: TenantId(1),
        checks: vec![],
    };
    assert_eq!(
        failing(&empty),
        Err(RenderError::Guard(
            "a caller check statement holds no check"
        ))
    );
    let no_rows = Failing {
        tenant: TenantId(1),
        checks: vec![check("demo_item", "t0", vec![], Cond::True)],
    };
    assert_eq!(
        failing(&no_rows),
        Err(RenderError::Guard("a caller check lists no row"))
    );
    let top = i32::MAX.unsigned_abs();
    let past = Failing {
        tenant: TenantId(1),
        checks: vec![check("demo_item", "t0", vec![(1, top + 1)], Cond::True)],
    };
    assert_eq!(
        failing(&past).map_err(|e| e.code()),
        Err("ZN-S317"),
        "a position past int4"
    );
    let at_top = Failing {
        tenant: TenantId(1),
        checks: vec![check("demo_item", "t0", vec![(1, top)], Cond::True)],
    };
    assert!(failing(&at_top).is_ok(), "a position at the top of int4");
}

#[test]
fn a_failing_read_refuses_an_unknown_alias_in_its_condition() {
    let q = Failing {
        tenant: TenantId(1),
        checks: vec![check(
            "demo_item",
            "t0",
            vec![(1, 0)],
            cmp("name", CmpOp::Eq, Value::Text("x".into())),
        )],
    };
    assert_eq!(failing(&q).map_err(|e| e.code()), Err("ZN-S309"));
}

#[test]
fn the_answer_is_sorted_by_check_and_refused_when_malformed() {
    let row = |k: i64, at: i64| vec![Some(Value::Int(k)), Some(Value::Int(at))];
    assert_eq!(
        failing_rows(&[row(2, 5), row(0, 1)], 3).ok(),
        Some(vec![(0, 1), (2, 5)])
    );
    assert_eq!(failing_rows(&[], 3).ok(), Some(vec![]));
    for bad in [
        vec![row(3, 0)],
        vec![row(-1, 0)],
        vec![row(0, -1)],
        vec![row(1, 0), row(1, 2)],
        vec![vec![Some(Value::Int(0))]],
        vec![vec![Some(Value::Text("0".into())), Some(Value::Int(0))]],
        vec![vec![None, Some(Value::Int(0))]],
    ] {
        assert_eq!(
            failing_rows(&bad, 3).map_err(|e| e.code()),
            Err("ZN-S322"),
            "{bad:?}"
        );
    }
}
