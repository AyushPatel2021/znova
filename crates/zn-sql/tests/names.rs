//! Names and patterns that need care: reserved words as column names, escaped `LIKE` patterns.
mod common;

use std::error::Error;

use common::{col, firsts, id, items, setup, table, text};
use zn_sql::query::{Agg, Aggregate, CmpOp, Cond, Dir, Insert, OrderBy, TenantId, Update, Value};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

#[tokio::test]
async fn escaped_patterns_match_literally() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(4)).await?;
    tx.insert(&Insert {
        tenant: TenantId(4),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("name")],
        computed: Vec::new(),
        rows: ["50%_off", "50xyoff", r"back\slash", "back_slash"]
            .iter()
            .map(|n| vec![text(n)])
            .collect(),
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    let found = async |pattern: &str| -> Result<Vec<Option<Value>>> {
        let like = Cond::Like {
            col: col("l", "name"),
            pattern: pattern.into(),
            case_insensitive: false,
            negated: false,
        };
        Ok(firsts(t.db().select(&items(4, &["name"], like)).await?))
    };
    // The engine's escaping: `\%`, `\_` and `\\` are literal characters.
    assert_eq!(found(r"50\%\_off").await?, vec![text("50%_off")]);
    assert_eq!(
        found("50__off").await?,
        vec![text("50%_off"), text("50xyoff")]
    );
    assert_eq!(found(r"back\\%").await?, vec![text(r"back\slash")]);
    assert_eq!(found(r"back\_slash").await?, vec![text("back_slash")]);
    Ok(())
}

#[tokio::test]
async fn reserved_words_are_valid_column_names() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let order = || col("l", "order");
    let tx = t.db().begin(TenantId(4)).await?;
    let rows = tx
        .insert(&Insert {
            tenant: TenantId(4),
            table: id("demo_item"),
            alias: id("demo_item"),
            columns: vec![id("order"), id("name")],
            computed: Vec::new(),
            rows: vec![
                vec![Some(Value::Int(2)), text("second")],
                vec![Some(Value::Int(1)), text("first")],
            ],
            returning: vec![id("id"), id("order")],
            money: Vec::new(),
        })
        .await?;
    let returned: Vec<_> = rows.iter().map(|r| r[1].clone()).collect();
    assert_eq!(returned, vec![Some(Value::Int(2)), Some(Value::Int(1))]);
    let Some(Some(Value::Int(second))) = rows.first().and_then(|r| r.first()).cloned() else {
        return Err("no id returned".into());
    };
    let changed = tx
        .update(&Update {
            tenant: TenantId(4),
            from: table("demo_item", "l"),
            columns: vec![id("order")],
            computed: Vec::new(),
            rows: vec![(second, vec![Some(Value::Int(3))])],
            filter: Cond::Cmp {
                col: order(),
                op: CmpOp::Eq,
                value: Value::Int(2),
            },
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    assert_eq!(changed, 1);
    tx.commit().await?;
    let mut q = items(
        4,
        &["name", "order"],
        Cond::Cmp {
            col: order(),
            op: CmpOp::Ge,
            value: Value::Int(1),
        },
    );
    q.order = vec![OrderBy {
        col: order(),
        dir: Dir::Desc,
        nulls_first: false,
    }];
    let rows = t.db().select(&q).await?;
    assert_eq!(
        rows,
        vec![
            vec![text("second"), Some(Value::Int(3))],
            vec![text("first"), Some(Value::Int(1))]
        ]
    );
    let groups = t
        .db()
        .aggregate(&Aggregate {
            tenant: TenantId(4),
            from: table("demo_item", "l"),
            group_by: vec![order()],
            measures: vec![(Agg::Max, Some(order()))],
            filter: Cond::True,
            limit: None,
            masks: Vec::new(),
        })
        .await?;
    assert_eq!(
        groups,
        vec![
            vec![Some(Value::Int(1)), Some(Value::Int(1))],
            vec![Some(Value::Int(3)), Some(Value::Int(3))]
        ]
    );
    Ok(())
}
