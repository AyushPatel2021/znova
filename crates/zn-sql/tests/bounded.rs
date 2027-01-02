//! Reads under one byte budget shared by several statements (`Tx::select_within`, docs/decisions.md
//! section 2.1 "Input budget"), against Postgres as `zn_app`: rows are counted in the caller's
//! measure as they are decoded, a read at the limit keeps every row, one byte under it stops at the
//! row that passes (the rows after it never decoded, proven by the budget's row count) and answers
//! `None` with the transaction still usable; the budget spans statements, sends nothing once past,
//! and holds the pool's answer memory until it is dropped, on every way out. A grow of answer memory
//! refused is `ZN-S335`, never a short batch.
#![allow(clippy::unwrap_used)]
mod common;

use std::error::Error;

use common::{col, table};
use zn_sql::db::{MIN_ANSWER_BYTES, PERMIT, ReadBudget};
use zn_sql::query::{Cond, Dir, OrderBy, RowLock, Select, TenantId, Value};
use zn_sql::{Db, DbConfig, DbError, Row};
use zn_testkit::{TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// 1,000 notes of 100 characters for tenant 1, one for tenant 2.
const SCHEMA: &str = r"
CREATE TABLE demo_note (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  body text,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE demo_note ENABLE ROW LEVEL SECURITY;
ALTER TABLE demo_note FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON demo_note USING ({policy}) WITH CHECK ({policy});
INSERT INTO demo_note (tenant_id, body)
  SELECT 1, repeat('x', 100) FROM generate_series(1, 1000);
INSERT INTO demo_note (tenant_id, body) VALUES (2, 'other');
";

const T1: TenantId = TenantId(1);
const NOTES: u64 = 1000;
/// What one note costs in [`body`]'s measure.
const NOTE: u64 = 100;

async fn database() -> Result<TestDb> {
    Ok(TestDb::new(
        "sqlbounded",
        &SCHEMA.replace("{policy}", zn_sql::TENANT_POLICY_EXPR),
    )
    .await?)
}

/// A pool with one connection per lane and `f` applied to the request defaults.
async fn pool(t: &TestDb, f: impl FnOnce(&mut DbConfig)) -> Result<Db> {
    let mut c = DbConfig::requests(format!("{} application_name=bounded", t.app_url()));
    c.readers = 1;
    c.writers = 1;
    c.scanners = 1;
    c.waits.per_tenant = 1;
    f(&mut c);
    Ok(Db::connect(&c).await?)
}

/// `id` and `body` of tenant 1's notes with `id` in `from..=to`, by id.
fn notes(from: i64, to: i64) -> Select {
    let at = |c: &str| col("n", c);
    Select {
        tenant: T1,
        from: table("demo_note", "n"),
        columns: vec![at("id"), at("body")],
        filter: Cond::And(vec![
            Cond::Cmp {
                col: at("id"),
                op: zn_sql::query::CmpOp::Ge,
                value: Value::Int(from),
            },
            Cond::Cmp {
                col: at("id"),
                op: zn_sql::query::CmpOp::Le,
                value: Value::Int(to),
            },
        ]),
        order: vec![OrderBy {
            col: at("id"),
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit: None,
        offset: None,
    }
}

/// A row's cost: the characters of its body.
fn body(row: &Row) -> u64 {
    match row.get(1) {
        Some(Some(Value::Text(s))) => s.len() as u64,
        _ => 0,
    }
}

fn len(rows: Option<&Vec<Row>>) -> Option<usize> {
    rows.map(Vec::len)
}

#[tokio::test]
async fn at_the_limit_every_row_comes_and_one_byte_under_the_read_stops_at_the_row_past_it()
-> Result {
    let t = database().await?;
    let db = pool(&t, |_| {}).await?;
    let tx = db.begin(T1).await?;

    // At the limit: every row, counted once each.
    let mut at = ReadBudget::new(NOTES * NOTE);
    let (rows, sent) = measure(tx.select_within(&notes(1, 1000), &mut at, &body)).await;
    assert_eq!(len(rows?.as_ref()), Some(1000));
    assert_eq!(sent.statements, 1, "one statement, as a plain select");
    assert_eq!(
        (at.spent(), at.rows(), at.over()),
        (NOTES * NOTE, NOTES, false)
    );
    drop(at);

    // One byte under it: the last row passes it, so the read answers None.
    let mut under = ReadBudget::new(NOTES * NOTE - 1);
    let refused = tx.select_within(&notes(1, 1000), &mut under, &body).await?;
    assert!(refused.is_none());
    assert!(under.over());
    assert_eq!(under.spent(), NOTES * NOTE);
    drop(under);

    // Room for 250 rows: the 251st passes, and the 749 rows after it are never decoded.
    let mut quarter = ReadBudget::new(250 * NOTE);
    let refused = tx
        .select_within(&notes(1, 1000), &mut quarter, &body)
        .await?;
    assert!(refused.is_none());
    assert_eq!((quarter.rows(), quarter.spent()), (251, 251 * NOTE));
    drop(quarter);

    // The transaction is still usable: the rows left on the connection were discarded.
    let after = tx.select(&notes(1, 3)).await?;
    assert_eq!(after.len(), 3);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_budget_spans_statements_and_sends_nothing_once_past_its_limit() -> Result {
    let t = database().await?;
    let db = pool(&t, |_| {}).await?;
    let tx = db.begin(T1).await?;
    let mut budget = ReadBudget::new(150 * NOTE);
    let first = tx.select_within(&notes(1, 100), &mut budget, &body).await?;
    assert_eq!(len(first.as_ref()), Some(100));
    // What the caller builds from the rows counts too.
    assert!(budget.add(20 * NOTE));
    let exact = tx
        .select_within(&notes(101, 130), &mut budget, &body)
        .await?;
    assert_eq!(len(exact.as_ref()), Some(30), "at the limit with both");
    assert!(!budget.over());
    let past = tx
        .select_within(&notes(131, 131), &mut budget, &body)
        .await?;
    assert!(past.is_none(), "one row more is past it");
    let (again, sent) = measure(tx.select_within(&notes(1, 1), &mut budget, &body)).await;
    assert!(again?.is_none());
    assert_eq!(sent.statements, 0, "nothing sent once past the limit");
    assert!(!budget.add(0), "still past it");
    // A locking read under a budget: the rows it keeps are locked like select_for_update's.
    let mut locking = ReadBudget::new(2 * NOTE);
    let locked = tx
        .select_for_update_within(&notes(1, 2), RowLock::NoKeyUpdate, &mut locking, &body)
        .await?;
    assert_eq!(len(locked.as_ref()), Some(2));
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn the_answer_memory_is_held_while_the_budget_lives_and_given_back_on_every_way_out() -> Result
{
    let t = database().await?;
    let db = pool(&t, |_| {}).await?;
    let tx = db.begin(T1).await?;
    let mut budget = ReadBudget::new(NOTES * NOTE);
    assert_eq!(budget.memory(), 0, "nothing before the first statement");
    tx.select_within(&notes(1, 1000), &mut budget, &body)
        .await?
        .ok_or("within the budget")?;
    assert!(budget.memory() >= PERMIT);
    assert_eq!(
        db.answers().in_use,
        u32::try_from(budget.memory() / PERMIT)?
    );
    drop(budget);
    assert_eq!(db.answers().in_use, 0, "given back with the budget");

    // Refused for its budget: given back too.
    let mut small = ReadBudget::new(10 * NOTE);
    assert!(
        tx.select_within(&notes(1, 1000), &mut small, &body)
            .await?
            .is_none()
    );
    assert!(db.answers().in_use > 0);
    drop(small);
    assert_eq!(db.answers().in_use, 0);

    // A statement that fails on the server: given back when the budget goes.
    let mut failing = ReadBudget::new(NOTES * NOTE);
    let mut bad = notes(1, 10);
    bad.from = table("demo_missing", "n");
    assert!(tx.select_within(&bad, &mut failing, &body).await.is_err());
    drop(failing);
    assert_eq!(db.answers().in_use, 0);
    drop(tx);

    // Another tenant's statement is refused before anything is taken.
    let tx = db.begin(TenantId(2)).await?;
    let mut other = ReadBudget::new(NOTE);
    let refused = tx.select_within(&notes(1, 1), &mut other, &body).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-S323"));
    assert_eq!((other.memory(), db.answers().in_use), (0, 0));
    Ok(())
}

#[tokio::test]
async fn answer_memory_refused_after_the_first_row_is_busy_never_a_short_batch() -> Result {
    let t = database().await?;
    // Six permits, a tenant at most three: the first rows fit them, then a grow is refused.
    let db = pool(&t, |c| {
        c.answer_bytes = MIN_ANSWER_BYTES;
        c.answer_memory = 6 * PERMIT;
    })
    .await?;
    let tx = db.begin(T1).await?;
    let mut budget = ReadBudget::new(u64::MAX);
    let refused = tx.select_within(&notes(1, 1000), &mut budget, &body).await;
    assert!(
        matches!(
            refused,
            Err(DbError::AnswerMemory {
                tenant_share: true,
                waited_ms: 0
            })
        ),
        "{refused:?}"
    );
    assert!(
        budget.rows() > 1 && budget.rows() < NOTES,
        "{}",
        budget.rows()
    );
    drop(budget);
    assert_eq!(db.answers().in_use, 0);
    tx.rollback().await?;
    Ok(())
}
