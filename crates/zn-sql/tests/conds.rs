//! Conditions and aggregates against real rows: two-valued logic around NULL, related-record paths,
//! paging and grouping. Tenant 1 has items ada (group red), bob (group blue, amount NULL) and an item
//! with a NULL name (blue); tenant 2 has cyd (red) and dee (blue).
mod common;

use std::error::Error;

use common::{col, firsts, items, setup, table, text};
use zn_sql::query::{Agg, Aggregate, CmpOp, Cond, Exists, TenantId, Value};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

async fn names(t: &TestDb, filter: Cond) -> Result<Vec<Option<Value>>> {
    Ok(firsts(t.db().select(&items(1, &["name"], filter)).await?))
}

fn name_is(op: CmpOp, v: &str) -> Cond {
    Cond::Cmp {
        col: col("l", "name"),
        op,
        value: Value::Text(v.into()),
    }
}

fn blue() -> Cond {
    Cond::Exists(Box::new(Exists {
        from: table("demo_group", "s"),
        join: vec![(col("s", "id"), col("l", "group"))],
        filter: Cond::Cmp {
            col: col("s", "name"),
            op: CmpOp::Eq,
            value: Value::Text("blue".into()),
        },
    }))
}

#[tokio::test]
async fn negations_follow_two_valued_logic() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let all = vec![text("ada"), text("bob"), None];
    assert_eq!(names(&t, Cond::True).await?, all);
    assert_eq!(
        names(&t, name_is(CmpOp::Eq, "ada")).await?,
        vec![text("ada")]
    );
    // A NULL name is "not equal" to ada, and "not (name = ada)" includes it.
    assert_eq!(
        names(&t, name_is(CmpOp::Ne, "ada")).await?,
        vec![text("bob"), None]
    );
    assert_eq!(
        names(&t, Cond::Not(Box::new(name_is(CmpOp::Eq, "ada")))).await?,
        vec![text("bob"), None]
    );
    assert_eq!(
        names(&t, Cond::Not(Box::new(name_is(CmpOp::Gt, "b")))).await?,
        vec![text("ada"), None]
    );
    let not_in = Cond::In {
        col: col("l", "name"),
        values: vec![Value::Text("ada".into())],
        negated: true,
    };
    // A negated `In` is SQL `NOT IN`: NULL is out unless the engine asks for it.
    assert_eq!(names(&t, not_in.clone()).await?, vec![text("bob")]);
    let or_null = Cond::Or(vec![
        not_in,
        Cond::IsNull {
            col: col("l", "name"),
            negated: false,
        },
    ]);
    assert_eq!(names(&t, or_null).await?, vec![text("bob"), None]);
    let not_like = Cond::Like {
        col: col("l", "name"),
        pattern: "a%".into(),
        case_insensitive: false,
        negated: true,
    };
    assert_eq!(names(&t, not_like).await?, vec![text("bob"), None]);
    let null = Cond::IsNull {
        col: col("l", "name"),
        negated: false,
    };
    assert_eq!(names(&t, null).await?, vec![None]);
    Ok(())
}

#[tokio::test]
async fn lists_patterns_and_junctions() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let by_name = Cond::In {
        col: col("l", "name"),
        values: vec![
            Value::Text("bob".into()),
            Value::Text("cyd".into()),
            Value::Text("q\"x,}".into()),
        ],
        negated: false,
    };
    assert_eq!(names(&t, by_name).await?, vec![text("bob")]);
    let any_case = Cond::Like {
        col: col("l", "name"),
        pattern: "A%".into(),
        case_insensitive: true,
        negated: false,
    };
    assert_eq!(names(&t, any_case).await?, vec![text("ada")]);
    let exact_case = Cond::Like {
        col: col("l", "name"),
        pattern: "A%".into(),
        case_insensitive: false,
        negated: false,
    };
    assert_eq!(names(&t, exact_case).await?.len(), 0);
    let amount = |op, v: &str| Cond::Cmp {
        col: col("l", "amount"),
        op,
        value: Value::Decimal(v.into()),
    };
    let or = Cond::Or(vec![amount(CmpOp::Ge, "10.5"), name_is(CmpOp::Eq, "bob")]);
    assert_eq!(names(&t, or).await?, vec![text("ada"), text("bob")]);
    let and = Cond::And(vec![
        amount(CmpOp::Lt, "11"),
        Cond::Not(Box::new(amount(CmpOp::Eq, "3"))),
    ]);
    assert_eq!(names(&t, and).await?, vec![text("ada")]);
    let active = Cond::Cmp {
        col: col("l", "active"),
        op: CmpOp::Ne,
        value: Value::Bool(true),
    };
    assert_eq!(names(&t, active).await?, vec![text("bob"), None]);
    Ok(())
}

#[tokio::test]
async fn related_paths_stay_inside_the_tenant() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    assert_eq!(names(&t, blue()).await?, vec![text("bob"), None]);
    assert_eq!(
        names(&t, Cond::Not(Box::new(blue()))).await?,
        vec![text("ada")]
    );
    let tenant2 = firsts(t.db().select(&items(2, &["name"], blue())).await?);
    assert_eq!(tenant2, vec![text("dee")]);
    Ok(())
}

#[tokio::test]
async fn paging_is_ordered_and_bounded() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let mut q = items(1, &["email"], Cond::True);
    q.limit = Some(2);
    assert_eq!(
        firsts(t.db().select(&q).await?),
        vec![text("ada@a"), text("bob@a")]
    );
    q.offset = Some(2);
    assert_eq!(firsts(t.db().select(&q).await?), vec![text("nil@a")]);
    q.offset = Some(3);
    assert_eq!(t.db().select(&q).await?.len(), 0);
    Ok(())
}

#[tokio::test]
async fn aggregates_group_in_order() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let q = Aggregate {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        group_by: vec![col("l", "group")],
        measures: vec![
            (Agg::Count, None),
            (Agg::Sum, Some(col("l", "amount"))),
            (Agg::Count, Some(col("l", "name"))),
        ],
        filter: Cond::True,
        limit: None,
        masks: Vec::new(),
    };
    let rows = t.db().aggregate(&q).await?;
    let int = |i| Some(Value::Int(i));
    let dec = |d: &str| Some(Value::Decimal(d.into()));
    assert_eq!(
        rows,
        vec![
            vec![int(1), int(1), dec("10.5000"), int(1)],
            vec![int(2), int(2), dec("3.0000"), int(1)]
        ]
    );
    let total = Aggregate {
        group_by: vec![],
        measures: vec![
            (Agg::Count, None),
            (Agg::Min, Some(col("l", "name"))),
            (Agg::Max, Some(col("l", "amount"))),
            (Agg::Avg, Some(col("l", "amount"))),
        ],
        limit: Some(1),
        ..q.clone()
    };
    let rows = t.db().aggregate(&total).await?;
    assert_eq!(
        rows,
        vec![vec![
            int(3),
            text("ada"),
            dec("10.5000"),
            dec("6.7500000000000000")
        ]]
    );
    // An empty tenant still gets its one summary row.
    let empty = Aggregate {
        tenant: TenantId(77),
        ..total
    };
    assert_eq!(
        t.db().aggregate(&empty).await?,
        vec![vec![int(0), None, None, None]]
    );
    let tx = t.db().begin(TenantId(1)).await?;
    assert_eq!(tx.aggregate(&q).await?.len(), 2);
    tx.rollback().await?;
    Ok(())
}

/// The contract rules on `Cond` (query.rs): `Not` is two-valued like `Ne`, negated `In` is plain
/// `NOT IN`, empty lists are constants.
#[tokio::test]
async fn not_matches_ne_and_empty_lists_are_constants() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    // amount: ada 10.5, bob NULL, the unnamed item 3.
    let amount_is_3 = Cond::Cmp {
        col: col("l", "amount"),
        op: CmpOp::Eq,
        value: Value::Decimal("3".into()),
    };
    let ne = Cond::Cmp {
        col: col("l", "amount"),
        op: CmpOp::Ne,
        value: Value::Decimal("3".into()),
    };
    let not = Cond::Not(Box::new(amount_is_3));
    assert_eq!(names(&t, not).await?, vec![text("ada"), text("bob")]);
    assert_eq!(names(&t, ne).await?, vec![text("ada"), text("bob")]);
    let list = |values: Vec<Value>, negated| Cond::In {
        col: col("l", "amount"),
        values,
        negated,
    };
    // Plain NOT IN: the NULL amount is out.
    let three = || vec![Value::Decimal("3".into())];
    assert_eq!(names(&t, list(three(), true)).await?, vec![text("ada")]);
    assert_eq!(names(&t, list(three(), false)).await?, vec![None]);
    assert_eq!(names(&t, list(vec![], false)).await?.len(), 0);
    assert_eq!(
        names(&t, list(vec![], true)).await?,
        vec![text("ada"), text("bob"), None]
    );
    Ok(())
}
