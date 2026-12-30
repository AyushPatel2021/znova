//! `Listed` texts and answers (the readable ones of listed ids of several tables, #955).

use super::*;
use crate::query::{Listed, ListedRow, ListedTable};
use crate::render::listed::listed_rows;

fn listed_table(t: &str, ids: Vec<i64>, filter: Cond, number: Option<&str>) -> ListedTable {
    ListedTable {
        from: table(t, "r"),
        filter,
        ids,
        number: number.map(|c| col("r", c)),
    }
}

#[test]
fn a_listed_read_is_one_scoped_select_a_branch_per_table() {
    let q = Listed {
        tenant: TenantId(7),
        tables: vec![
            listed_table(
                "demo_unit",
                vec![3],
                Cond::Cmp {
                    col: col("r", "code"),
                    op: CmpOp::Ne,
                    value: Value::Text("HID".into()),
                },
                Some("decimals"),
            ),
            listed_table("demo_item", vec![5, 4], Cond::True, None),
        ],
    };
    let s = listed(&q).unwrap();
    assert_eq!(
        s.sql,
        concat!(
            r#"SELECT "zn$q".* FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, true) "#,
            r#"AS "t") AS "zn$t" CROSS JOIN LATERAL ("#,
            r#"(SELECT 0::int8 AS "c0", "r"."id" AS "c1", "r"."decimals"::int8 AS "c2" "#,
            r#"FROM "demo_unit" AS "r" WHERE "zn$t"."t" IS NOT NULL AND "r"."tenant_id" = $1::int8 "#,
            r#"AND "r"."id" = ANY($2::int8[]) AND "r"."code" IS DISTINCT FROM $3::text) UNION ALL "#,
            r#"(SELECT 1::int8 AS "c0", "r"."id" AS "c1", NULL::int8 AS "c2" "#,
            r#"FROM "demo_item" AS "r" WHERE "zn$t"."t" IS NOT NULL AND "r"."tenant_id" = $1::int8 "#,
            r#"AND "r"."id" = ANY($4::int8[])) OFFSET 0) AS "zn$q""#,
        )
    );
    let text = |s: &str| Some(Value::Text(s.into()));
    // The ids bind as one array per table, whatever their number.
    assert_eq!(
        s.params,
        vec![
            Some(Value::Int(7)),
            text("{3}"),
            Some(Value::Text("HID".into())),
            text("{5,4}"),
        ]
    );
    assert_eq!(q.cells(), 9, "three values per listed id");
}

#[test]
fn a_listed_read_of_nothing_is_refused_before_anything_is_sent() {
    let empty = Listed {
        tenant: TenantId(1),
        tables: vec![],
    };
    assert_eq!(
        listed(&empty),
        Err(RenderError::Empty("the tables of a listed read"))
    );
    let no_ids = Listed {
        tenant: TenantId(1),
        tables: vec![listed_table("demo_item", vec![], Cond::True, None)],
    };
    assert_eq!(
        listed(&no_ids),
        Err(RenderError::Empty("the ids of a listed read's table"))
    );
}

#[test]
fn a_listed_reads_filter_and_number_stay_on_its_own_alias() {
    let q = Listed {
        tenant: TenantId(1),
        tables: vec![ListedTable {
            from: table("demo_item", "r"),
            filter: Cond::True,
            ids: vec![1],
            number: Some(col("other", "decimals")),
        }],
    };
    assert_eq!(listed(&q), Err(RenderError::UnknownAlias("other".into())));
    let q = Listed {
        tenant: TenantId(1),
        tables: vec![listed_table(
            "demo_item",
            vec![1],
            cmp("name", CmpOp::Eq, Value::Text("x".into())),
            None,
        )],
    };
    assert_eq!(listed(&q), Err(RenderError::UnknownAlias("l".into())));
}

#[test]
fn a_listed_answer_reads_each_row_or_refuses_its_shape() {
    let row = |k: i64, id: i64, n: Option<i64>| {
        vec![Some(Value::Int(k)), Some(Value::Int(id)), n.map(Value::Int)]
    };
    assert_eq!(
        listed_rows(&[row(1, 5, None), row(0, 3, Some(2))], 2).unwrap(),
        vec![
            ListedRow {
                table: 1,
                id: 5,
                number: None,
            },
            ListedRow {
                table: 0,
                id: 3,
                number: Some(2),
            },
        ]
    );
    assert_eq!(listed_rows(&[], 1).unwrap(), vec![]);
    for bad in [
        row(2, 5, None),
        row(-1, 5, None),
        vec![Some(Value::Int(0)), None, None],
        vec![Some(Value::Int(0)), Some(Value::Int(1))],
        vec![
            Some(Value::Int(0)),
            Some(Value::Int(1)),
            Some(Value::Text("2".into())),
        ],
    ] {
        assert_eq!(
            listed_rows(std::slice::from_ref(&bad), 2).map_err(|e| e.code()),
            Err("ZN-S322"),
            "{bad:?}"
        );
    }
}
