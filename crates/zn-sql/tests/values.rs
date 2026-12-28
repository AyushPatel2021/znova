//! Every value kind written as a text parameter and decoded back from the binary result, checked
//! against the server's own text output and by binding the decoded string again.
mod common;

use std::error::Error;

use common::{col, firsts, id, items, setup, text};
use zn_sql::DbError;
use zn_sql::admin::Admin;
use zn_sql::query::{CmpOp, Cond, Insert, TenantId, Value};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

#[tokio::test]
async fn every_kind_round_trips() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let cols = [
        "name", "amount", "due", "seen", "score", "active", "data", "small",
    ];
    let row = vec![
        text("O'Brien \"q\" \\ é 🙂 %_"),
        Some(Value::Decimal("-12.3400".into())),
        Some(Value::Date("2026-11-20".into())),
        Some(Value::Timestamp("2026-11-20T09:30:00.25+01:00".into())),
        Some(Value::Float(0.1)),
        Some(Value::Bool(false)),
        Some(Value::Json(
            serde_json::json!({"a": [1, "x", null], "b": {"c": true}}),
        )),
        Some(Value::Int(-7)),
    ];
    let tx = t.db().begin(TenantId(9)).await?;
    let ids = tx
        .insert(&Insert {
            tenant: TenantId(9),
            table: id("demo_item"),
            alias: id("demo_item"),
            columns: cols.iter().map(|c| id(c)).collect(),
            computed: Vec::new(),
            rows: vec![row.clone(), vec![None; cols.len()]],
            returning: vec![id("id")],
            money: Vec::new(),
        })
        .await?;
    assert_eq!(ids.len(), 2);
    tx.commit().await?;
    let rows = t.db().select(&items(9, &cols, Cond::True)).await?;
    let mut want = row;
    want[3] = Some(Value::Timestamp("2026-11-20T08:30:00.25Z".into()));
    assert_eq!(rows, vec![want, vec![None; cols.len()]]);
    Ok(())
}

#[tokio::test]
async fn floats_keep_special_values() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let values = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1e300,
        -5e-324,
        0.0,
    ];
    let tx = t.db().begin(TenantId(9)).await?;
    tx.insert(&Insert {
        tenant: TenantId(9),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("score")],
        computed: Vec::new(),
        rows: values
            .iter()
            .map(|v| vec![Some(Value::Float(*v))])
            .collect(),
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    let got = firsts(t.db().select(&items(9, &["score"], Cond::True)).await?);
    for (want, got) in values.iter().zip(&got) {
        match got {
            Some(Value::Float(g)) => assert!(
                g.to_bits() == want.to_bits() || (g.is_nan() && want.is_nan()),
                "{g} {want}"
            ),
            other => panic!("{other:?}"),
        }
    }
    Ok(())
}

/// Inserts literals as the owner into tenant 9 and returns the decoded column with its text twin.
async fn owner_rows(t: &TestDb, column: &str, literals: &[&str]) -> Result {
    let values: Vec<String> = literals.iter().map(|l| format!("(9, '{l}')")).collect();
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "INSERT INTO demo_item (tenant_id, {column}) VALUES {}",
            values.join(", ")
        ))
        .await?;
    Ok(())
}

#[tokio::test]
async fn numerics_match_the_server_text_form() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let literals = [
        "0",
        "-0.0001",
        "0.5",
        "100",
        "10000",
        "99999999.9999",
        "-1234567890.12345678",
        "1e-20",
        "123456789012345678901234567890.000000001",
        "1e30",
        "-0.000",
        "0.0010",
        "1.10",
    ];
    owner_rows(&t, "big", &literals).await?;
    let rows = t
        .db()
        .select(&items(9, &["big", "big_text"], Cond::True))
        .await?;
    assert_eq!(rows.len(), literals.len());
    for r in rows {
        match (&r[0], &r[1]) {
            (Some(Value::Decimal(d)), Some(Value::Text(server))) => assert_eq!(d, server),
            other => panic!("{other:?}"),
        }
    }
    Ok(())
}

#[tokio::test]
async fn dates_and_instants_read_back_to_the_same_value() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    owner_rows(
        &t,
        "due",
        &["0001-01-01", "1999-12-31", "2000-02-29", "9999-12-31"],
    )
    .await?;
    let dates = firsts(t.db().select(&items(9, &["due"], Cond::True)).await?);
    let want = ["0001-01-01", "1999-12-31", "2000-02-29", "9999-12-31"];
    assert_eq!(
        dates,
        want.iter()
            .map(|d| Some(Value::Date((*d).into())))
            .collect::<Vec<_>>()
    );
    for d in dates.into_iter().flatten() {
        let found = t
            .db()
            .select(&items(
                9,
                &["due"],
                Cond::Cmp {
                    col: col("l", "due"),
                    op: CmpOp::Eq,
                    value: d.clone(),
                },
            ))
            .await?;
        assert_eq!(found.len(), 1, "{d:?}");
    }

    let t = TestDb::new("sql", &setup()).await?;
    owner_rows(
        &t,
        "seen",
        &[
            "2000-01-01 00:00:00+00",
            "1969-07-20 20:17:40.5+00",
            "2026-11-20 23:59:59.999999+05:30",
            "0001-01-01 00:00:00+00",
            "9999-12-31 23:59:59.999999+00",
        ],
    )
    .await?;
    let seen = firsts(t.db().select(&items(9, &["seen"], Cond::True)).await?);
    let want = [
        "2000-01-01T00:00:00Z",
        "1969-07-20T20:17:40.5Z",
        "2026-11-20T18:29:59.999999Z",
        "0001-01-01T00:00:00Z",
        "9999-12-31T23:59:59.999999Z",
    ];
    assert_eq!(
        seen,
        want.iter()
            .map(|s| Some(Value::Timestamp((*s).into())))
            .collect::<Vec<_>>()
    );
    for s in seen.into_iter().flatten() {
        let found = t
            .db()
            .select(&items(
                9,
                &["seen"],
                Cond::Cmp {
                    col: col("l", "seen"),
                    op: CmpOp::Eq,
                    value: s.clone(),
                },
            ))
            .await?;
        assert_eq!(found.len(), 1, "{s:?}");
    }
    Ok(())
}

#[tokio::test]
async fn values_without_a_string_form_are_decode_errors() -> Result {
    for (column, literal) in [
        ("big", "NaN"),
        ("big", "Infinity"),
        ("due", "infinity"),
        ("due", "0044-03-15 BC"),
        ("seen", "-infinity"),
        ("due", "12345-06-07"),
        ("seen", "10000-01-01 00:00:00+00"),
    ] {
        let t = TestDb::new("sql", &setup()).await?;
        owner_rows(&t, column, &[literal]).await?;
        let err = t.db().select(&items(9, &[column], Cond::True)).await.err();
        assert!(
            matches!(&err, Some(DbError::Decode(_))),
            "{literal}: {err:?}"
        );
        assert_eq!(err.map(|e| e.code()), Some("ZN-S322"));
    }
    Ok(())
}

#[tokio::test]
async fn rejected_values_are_not_echoed_in_errors() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(9)).await?;
    let err = tx
        .insert(&Insert {
            tenant: TenantId(9),
            table: id("demo_item"),
            alias: id("demo_item"),
            columns: vec![id("amount")],
            computed: Vec::new(),
            rows: vec![vec![Some(Value::Decimal("4111-1111-secret".into()))]],
            returning: vec![],
            money: Vec::new(),
        })
        .await
        .err();
    assert_eq!(err.as_ref().and_then(DbError::sqlstate), Some("22P02"));
    let shown = err.map_or_else(String::new, |e| e.to_string());
    assert!(
        !shown.contains("4111") && !shown.contains("secret"),
        "{shown}"
    );
    tx.rollback().await?;
    Ok(())
}
