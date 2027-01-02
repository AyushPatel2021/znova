//! Gapless numbering against Postgres 18 as `zn_app` with FORCE row-level security
//! (docs/decisions.md 7.17, SQ1): the SQL renderer and the key builder pass the shared vectors
//! (`spec/vectors/sequence.json`); a draw numbers in insert order, per series, per tenant, and its
//! counter moves past kept numbers; a rolled-back draw leaves no gap; parallel writers of one series
//! commit exactly `start` to `start + N - 1`; two writers crossing two series or two tables never
//! deadlock; a null series date and a kept number of another period are refused in SQL; the counter
//! is never deleted by the application role, and its updates stay HOT; a draw of 1,000 records,
//! in one series or over 1,000 series, joins nothing that grows with their product; a kept number
//! raises a counter that exists, a write that only keeps leaves its `drawn_at` and a drawing one
//! moves it, under a scope text that needs escaping; a record whose series the counter map misses
//! is refused, never left unnumbered while its counter moves; a two-digit year numbers only the 100
//! years around today; a given number of a field without a date names its own period.
mod common;

use std::error::Error;
use std::sync::Arc;

use common::id;
use serde_json::Value as Json;
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::query::{Cond, Dir, Insert, OrderBy, Select, TableRef, TenantId, Update, Value};
use zn_sql::sequence::{
    self, Assign, Draw, FillWhen, InsertFill, Kept, Numbered, Part, Reset, ScopeKind, Target,
    UpdateFill,
};
use zn_sql::{Answer, Db, DbError, Fixed, Item, Opening, Tx, Wave};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// A numbered document: scoped by company, dated by `dated`, a `due` stored beside it; `amount`
/// is a scope no manifest declares (a `numeric`), for the counter map's miss (#657).
const SCHEMA: &str = r"
CREATE TABLE seq_doc (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  number text,
  company bigint,
  state text,
  dated date,
  code text,
  amount numeric,
  PRIMARY KEY (tenant_id, id)
);
CREATE UNIQUE INDEX seq_doc__number__uq ON seq_doc (tenant_id, company, number) NULLS NOT DISTINCT
  WHERE number IS NOT NULL;
CREATE TABLE seq_note (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  ref text,
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE seq_doc ENABLE ROW LEVEL SECURITY;
ALTER TABLE seq_doc FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON seq_doc USING ({policy}) WITH CHECK ({policy});
ALTER TABLE seq_note ENABLE ROW LEVEL SECURITY;
ALTER TABLE seq_note FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON seq_note USING ({policy}) WITH CHECK ({policy});
";

fn app_role() -> Result<AppRole> {
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    Ok(AppRole::new(id(&app))?)
}

/// The tables with `sql-0002-guard` and `sql-0010-sequence-counter` applied by the migrator.
async fn migrated() -> Result<TestDb> {
    let t = TestDb::new(
        "seq",
        &SCHEMA.replace("{policy}", zn_sql::TENANT_POLICY_EXPR),
    )
    .await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for entry in zn_sql::wave::framework_migrations(&app_role()?)?
        .into_iter()
        .chain(sequence::framework_migrations(&app_role()?)?)
    {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    Ok(t)
}

async fn raw(url: &str) -> Result<tokio_postgres::Client> {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(client)
}

async fn pool(t: &TestDb, writers: usize) -> Result<Db> {
    let mut c = zn_sql::DbConfig::requests(t.app_url());
    c.readers = 1;
    c.scanners = 1;
    c.writers = writers;
    c.waits.per_tenant = writers - 1;
    Ok(Db::connect(&c).await?)
}

/// `D-{yy}{month}-{n:3}`, monthly, per company, dated by `dated`.
fn doc(assign: Assign) -> Numbered {
    Numbered {
        model: "demo:1".into(),
        field: "demo:2".into(),
        column: id("number"),
        parts: vec![
            Part::Text("D-".into()),
            Part::Yy,
            Part::Month,
            Part::Text("-".into()),
            Part::Counter { width: 3 },
        ],
        reset: Reset::Month,
        scope: vec![id("company")],
        date: Some(id("dated")),
        assign,
        start: 1,
        kind: zn_sql::sequence::Kind::Gapless,
    }
}

/// `N{n}`, never reset, no scope, dated by the tenant's today.
fn note() -> Numbered {
    Numbered {
        model: "demo:3".into(),
        field: "demo:1".into(),
        column: id("ref"),
        parts: vec![Part::Text("N".into()), Part::Counter { width: 1 }],
        reset: Reset::Never,
        scope: vec![],
        date: None,
        assign: Assign::Create,
        start: 100,
        kind: zn_sql::sequence::Kind::Gapless,
    }
}

fn text(v: &str) -> Value {
    Value::Text(v.to_owned())
}

fn date(v: &str) -> Value {
    Value::Date(v.to_owned())
}

/// Inserts documents `(company, dated, number)`; their ids in order.
async fn insert_docs(
    tx: &Tx,
    rows: &[(i64, Option<&str>, Option<&str>)],
    fill: bool,
) -> Result<Vec<i64>> {
    let q = Insert {
        tenant: tx.tenant(),
        table: id("seq_doc"),
        alias: id("seq_doc"),
        columns: vec![id("company"), id("dated"), id("number")],
        computed: vec![],
        rows: rows
            .iter()
            .map(|(c, d, n)| vec![Some(Value::Int(*c)), d.map(date), n.map(text)])
            .collect(),
        returning: vec![id("id")],
        money: Vec::new(),
    };
    let fills = if fill {
        vec![InsertFill {
            column: id("dated"),
            rows: vec![true; rows.len()],
        }]
    } else {
        vec![]
    };
    let out = tx.insert_filling(&q, &fills).await?;
    Ok(out
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect())
}

fn one<'a>(table: &str, field: &'a Numbered, ids: Vec<i64>, kept: Vec<Kept>) -> Draw<'a> {
    Draw {
        tenant: TenantId(1),
        tables: vec![(id(table), vec![Target { field, ids, kept }])],
    }
}

/// `(id, number, company, dated)` of every document of `tenant`, by id.
async fn docs(db: &Db, tenant: i64) -> Result<Vec<(i64, Option<String>, i64, Option<String>)>> {
    let tx = db.begin(TenantId(tenant)).await?;
    let rows = tx
        .select(&Select {
            tenant: TenantId(tenant),
            from: TableRef {
                table: id("seq_doc"),
                alias: id("d"),
            },
            columns: vec![
                common::col("d", "id"),
                common::col("d", "number"),
                common::col("d", "company"),
                common::col("d", "dated"),
            ],
            filter: Cond::True,
            order: vec![OrderBy {
                col: common::col("d", "id"),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?;
    tx.rollback().await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let int = |v: &Option<Value>| match v {
                Some(Value::Int(i)) => *i,
                _ => 0,
            };
            let txt = |v: &Option<Value>| match v {
                Some(Value::Text(s) | Value::Date(s)) => Some(s.clone()),
                _ => None,
            };
            (int(&r[0]), txt(&r[1]), int(&r[2]), txt(&r[3]))
        })
        .collect())
}

fn numbers(rows: &[(i64, Option<String>, i64, Option<String>)]) -> Vec<String> {
    rows.iter().filter_map(|r| r.1.clone()).collect()
}

/// A format of the vectors as parts; the vectors' formats are valid, read with the grammar's rules.
fn parse_format(format: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                lit.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                lit.push('}');
            }
            '{' => {
                let name: String = chars.by_ref().take_while(|c| *c != '}').collect();
                if !lit.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut lit)));
                }
                parts.push(match name.as_str() {
                    "year" => Part::Year,
                    "yy" => Part::Yy,
                    "month" => Part::Month,
                    "day" => Part::Day,
                    "n" => Part::Counter { width: 1 },
                    other => Part::Counter {
                        width: other.trim_start_matches("n:").parse().unwrap_or(1),
                    },
                });
            }
            c => lit.push(c),
        }
    }
    if !lit.is_empty() {
        parts.push(Part::Text(lit));
    }
    parts
}

/// The one row a probe answers, in a transaction rolled back after.
async fn probe_row(db: &Db, item: Fixed) -> Result<Vec<Option<Value>>> {
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(item));
    let (tx, answers) = db.open(TenantId(1), Opening::default(), wave).await?;
    let row = match answers.get(at) {
        Some(Answer::Rows(rows)) => rows.first().cloned().unwrap_or_default(),
        _ => Vec::new(),
    };
    tx.rollback().await?;
    Ok(row)
}

fn cell_text(v: Option<&Option<Value>>) -> String {
    match v {
        Some(Some(Value::Text(t))) => t.clone(),
        other => format!("{other:?}"),
    }
}

#[tokio::test]
async fn the_renderer_and_the_key_builder_pass_the_shared_vectors() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let vectors: Json = serde_json::from_str(include_str!("../../../spec/vectors/sequence.json"))?;
    let run = |item| probe_row(db, item);
    let s = cell_text;
    let mut seen = 0;
    for case in vectors["render"].as_array().into_iter().flatten() {
        let format = case["format"].as_str().unwrap_or_default();
        let n: i64 = case["n"].as_str().unwrap_or("0").parse()?;
        let d = case["date"].as_str().unwrap_or_default();
        let item = sequence::probe(TenantId(1), &parse_format(format), n, d, &[], Reset::Never)?;
        let row = run(item).await?;
        assert_eq!(
            s(row.first()),
            case["text"].as_str().unwrap_or_default(),
            "{case}"
        );
        seen += 1;
    }
    for case in vectors["periods"].as_array().into_iter().flatten() {
        let reset = match case["reset"].as_str() {
            Some("year") => Reset::Year,
            Some("month") => Reset::Month,
            Some("day") => Reset::Day,
            _ => Reset::Never,
        };
        let d = case["date"].as_str().unwrap_or_default();
        let item = sequence::probe(TenantId(1), &[Part::Counter { width: 1 }], 1, d, &[], reset)?;
        let row = run(item).await?;
        assert_eq!(
            s(row.get(2)),
            case["key"].as_str().unwrap_or_default(),
            "{case}"
        );
        seen += 1;
    }
    for case in vectors["scopes"].as_array().into_iter().flatten() {
        let values: Vec<(ScopeKind, Option<String>)> = case["values"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| match v.as_object().and_then(|o| o.iter().next()) {
                Some((k, v)) if k == "ref" || k == "int" => {
                    (ScopeKind::Int, v.as_str().map(str::to_owned))
                }
                Some((_, v)) => (ScopeKind::Text, v.as_str().map(str::to_owned)),
                None => (ScopeKind::Text, None),
            })
            .collect();
        let item = sequence::probe(
            TenantId(1),
            &[Part::Counter { width: 1 }],
            1,
            "2026-01-01",
            &values,
            Reset::Never,
        )?;
        let row = run(item).await?;
        assert_eq!(
            s(row.get(1)),
            case["key"].as_str().unwrap_or_default(),
            "{case}"
        );
        seen += 1;
    }
    assert_eq!(seen, 29, "every render, period and scope vector");
    Ok(())
}

#[tokio::test]
async fn the_widest_values_and_every_valid_date_render_in_postgres() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let vectors: Json = serde_json::from_str(include_str!("../../../spec/vectors/sequence.json"))?;
    let run = |item| probe_row(db, item);
    let s = cell_text;
    let mut seen = 0;
    for case in vectors["widest"].as_array().into_iter().flatten() {
        let format = case["format"].as_str().unwrap_or_default();
        let item = sequence::probe(
            TenantId(1),
            &parse_format(format),
            sequence::COUNTER_MAX,
            "2026-12-31",
            &[],
            Reset::Never,
        )?;
        let row = run(item).await?;
        let chars = case["chars"].as_u64().unwrap_or_default();
        assert_eq!(
            u64::try_from(s(row.first()).chars().count())?,
            chars,
            "{case}"
        );
        seen += 1;
    }
    for case in vectors["dates"].as_array().into_iter().flatten() {
        if case["valid"] != Json::Bool(true) {
            continue;
        }
        let d = case["date"].as_str().unwrap_or_default();
        let item = sequence::probe(
            TenantId(1),
            &[Part::Counter { width: 1 }],
            1,
            d,
            &[],
            Reset::Day,
        )?;
        let row = run(item).await?;
        assert_eq!(s(row.get(2)), d, "{case}");
        seen += 1;
    }
    assert_eq!(seen, 11, "every widest and valid date vector");
    Ok(())
}

#[tokio::test]
async fn a_draw_numbers_in_insert_order_per_series_and_tenant() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let f = doc(Assign::Create);
    for tenant in [1, 2] {
        let tx = db.begin(TenantId(tenant)).await?;
        let ids = insert_docs(
            &tx,
            &[
                (1, Some("2026-12-31"), None),
                (2, Some("2026-12-05"), None),
                (1, Some("2026-12-01"), None),
                (1, Some("2027-01-01"), None),
            ],
            false,
        )
        .await?;
        let mut d = one("seq_doc", &f, ids, vec![]);
        d.tenant = TenantId(tenant);
        assert_eq!(tx.draw(&d).await?, 4);
        tx.commit().await?;
    }
    for tenant in [1, 2] {
        // Two tenants with the same scope values draw independent series from `start`.
        assert_eq!(
            numbers(&docs(db, tenant).await?),
            ["D-2612-001", "D-2612-001", "D-2612-002", "D-2701-001"],
            "tenant {tenant}"
        );
    }
    // The next draw continues each series; a company's own series is apart.
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(
        &tx,
        &[(1, Some("2026-12-15"), None), (2, Some("2026-12-15"), None)],
        false,
    )
    .await?;
    tx.draw(&one("seq_doc", &f, ids, vec![])).await?;
    tx.commit().await?;
    let all = numbers(&docs(db, 1).await?);
    assert_eq!(&all[4..], ["D-2612-003", "D-2612-002"]);
    Ok(())
}

#[tokio::test]
async fn a_rolled_back_draw_leaves_no_gap() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let f = doc(Assign::Create);
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, Some("2026-12-01"), None)], false).await?;
    tx.draw(&one("seq_doc", &f, ids, vec![])).await?;
    tx.rollback().await?;
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, Some("2026-12-01"), None)], false).await?;
    tx.draw(&one("seq_doc", &f, ids, vec![])).await?;
    tx.commit().await?;
    assert_eq!(numbers(&docs(db, 1).await?), ["D-2612-001"]);
    Ok(())
}

#[tokio::test]
async fn kept_numbers_raise_their_series_and_draws_continue_past_them() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let f = doc(Assign::Create);
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(
        &tx,
        &[
            (1, Some("2026-12-03"), Some("D-2612-040")),
            (1, Some("2026-12-04"), None),
            (1, Some("2026-12-05"), None),
            // A value that does not match the format is kept and moves no counter.
            (1, Some("2026-12-06"), Some("legacy-7")),
        ],
        false,
    )
    .await?;
    let kept: Vec<Kept> = sequence::kept(ids[0], &f.parts, "D-2612-040")
        .into_iter()
        .collect();
    assert_eq!(sequence::kept(ids[3], &f.parts, "legacy-7"), None);
    tx.draw(&one("seq_doc", &f, ids, kept)).await?;
    tx.commit().await?;
    assert_eq!(
        numbers(&docs(db, 1).await?),
        ["D-2612-040", "D-2612-041", "D-2612-042", "legacy-7"]
    );
    // The counter ends at 43, whatever it held below 41.
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, Some("2026-12-07"), None)], false).await?;
    tx.draw(&one("seq_doc", &f, ids, vec![])).await?;
    tx.commit().await?;
    assert_eq!(numbers(&docs(db, 1).await?)[4], "D-2612-043");
    // A kept number below the counter does not lower it.
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(
        &tx,
        &[
            (1, Some("2026-12-08"), Some("D-2612-002")),
            (1, Some("2026-12-08"), None),
        ],
        false,
    )
    .await?;
    let kept: Vec<Kept> = sequence::kept(ids[0], &f.parts, "D-2612-002")
        .into_iter()
        .collect();
    tx.draw(&one("seq_doc", &f, ids, kept)).await?;
    tx.commit().await?;
    assert_eq!(
        &numbers(&docs(db, 1).await?)[5..],
        ["D-2612-002", "D-2612-044"]
    );
    Ok(())
}

#[tokio::test]
async fn a_kept_number_of_another_period_and_a_null_date_are_refused_in_sql() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let f = doc(Assign::Create);
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, Some("2027-01-02"), Some("D-2612-040"))], false).await?;
    let kept: Vec<Kept> = sequence::kept(ids[0], &f.parts, "D-2612-040")
        .into_iter()
        .collect();
    let e = tx.draw(&one("seq_doc", &f, ids.clone(), kept)).await.err();
    assert_eq!(
        e,
        Some(DbError::Series {
            rule: sequence::KEPT_PERIOD,
            ids: ids.clone()
        })
    );
    assert_eq!(e.as_ref().map(DbError::code), Some("ZN-S353"));
    drop(tx);
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, None, None)], false).await?;
    let e = tx
        .draw(&one("seq_doc", &f, ids.clone(), vec![]))
        .await
        .err();
    assert_eq!(
        e,
        Some(DbError::Series {
            rule: sequence::DATE_NULL,
            ids
        })
    );
    drop(tx);
    // Nothing was kept of either: the next draw starts the series at 1.
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, Some("2026-12-01"), None)], false).await?;
    tx.draw(&one("seq_doc", &f, ids, vec![])).await?;
    tx.commit().await?;
    assert_eq!(numbers(&docs(db, 1).await?), ["D-2612-001"]);
    Ok(())
}

#[tokio::test]
async fn the_date_fill_writes_the_tenants_today_only_where_null() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let f = doc(Assign::Create);
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, None, None), (1, Some("2026-12-01"), None)], true).await?;
    tx.draw(&one("seq_doc", &f, ids, vec![])).await?;
    tx.commit().await?;
    let rows = docs(db, 1).await?;
    let today = rows[0].3.clone().unwrap_or_default();
    assert_eq!(today.len(), 10, "{rows:?}");
    assert_eq!(rows[1].3.as_deref(), Some("2026-12-01"));
    // The number's period is the filled date's.
    let want = format!("D-{}{}-001", &today[2..4], &today[5..7]);
    assert!(numbers(&rows).contains(&want), "{rows:?}");
    Ok(())
}

#[tokio::test]
async fn a_when_draw_numbers_only_records_at_its_values_and_fills_their_date() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let f = doc(Assign::When {
        column: id("state"),
        values: vec!["confirmed".into()],
    });
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, None, None), (1, None, None)], false).await?;
    tx.commit().await?;
    // Confirm the first: its date is filled by the confirming update, the second keeps its null.
    let tx = db.begin(TenantId(1)).await?;
    let fill = UpdateFill {
        column: id("dated"),
        when: vec![FillWhen {
            number: id("number"),
            enum_column: id("state"),
            values: vec!["confirmed".into()],
        }],
    };
    let update = Update {
        tenant: TenantId(1),
        from: TableRef {
            table: id("seq_doc"),
            alias: id("t0"),
        },
        columns: vec![id("state")],
        computed: vec![],
        rows: vec![
            (ids[0], vec![Some(text("confirmed"))]),
            (ids[1], vec![Some(text("draft"))]),
        ],
        filter: Cond::True,
        old: vec![],
        money: Vec::new(),
    };
    assert_eq!(tx.update_filling(&update, &[fill]).await?, 2);
    tx.draw(&one("seq_doc", &f, ids.clone(), vec![])).await?;
    tx.commit().await?;
    let rows = docs(db, 1).await?;
    assert!(rows[0].1.is_some() && rows[0].3.is_some(), "{rows:?}");
    assert_eq!((rows[1].1.as_deref(), rows[1].3.as_deref()), (None, None));
    // A second draw of the same record finds it numbered and draws nothing: no gap.
    let tx = db.begin(TenantId(1)).await?;
    let e = tx.draw(&one("seq_doc", &f, vec![ids[0]], vec![])).await?;
    assert_eq!(e, 0);
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn parallel_writers_of_one_series_commit_a_contiguous_run() -> Result {
    // Four writers at once, a round at a time, within the tenant's share (`pool` leaves it one
    // below the writers): no writer waits for a connection, so the outcome never depends on the
    // pool's wait and a slow runner (#750); the lane's counters prove it below. The wait is not
    // gone: it moved onto the row lock, the writers of a round queueing on the series' counter
    // row, each bounded by the writers' `lock_timeout` (`WRITE_LOCK`, 2 s); four at once keep
    // that queue short.
    const AT_ONCE: usize = 4;
    let test = migrated().await?;
    let db = Arc::new(pool(&test, AT_ONCE + 1).await?);
    let f = Arc::new(note());
    let n = 40_usize;
    let mut tasks = Vec::new();
    for i in 0..n {
        let db = Arc::clone(&db);
        let f = Arc::clone(&f);
        tasks.push(tokio::spawn(async move {
            let q = Insert {
                tenant: TenantId(1),
                table: id("seq_note"),
                alias: id("seq_note"),
                columns: vec![id("ref")],
                computed: vec![],
                rows: vec![vec![None]],
                returning: vec![id("id")],
                money: Vec::new(),
            };
            // A third of them fail after their draw (rolled back) and then try once more.
            let attempts = if i % 3 == 0 { 2 } else { 1 };
            for attempt in 1..=attempts {
                let tx = db.begin(TenantId(1)).await?;
                let ids: Vec<i64> = tx
                    .insert(&q)
                    .await?
                    .iter()
                    .filter_map(|r| match r.first() {
                        Some(Some(Value::Int(i))) => Some(*i),
                        _ => None,
                    })
                    .collect();
                tx.draw(&one("seq_note", &f, ids, vec![])).await?;
                if attempt < attempts {
                    tx.rollback().await?;
                } else {
                    tx.commit().await?;
                }
            }
            Ok::<(), Box<dyn Error + Send + Sync>>(())
        }));
        if tasks.len() == AT_ONCE || i + 1 == n {
            for task in tasks.drain(..) {
                task.await??;
            }
        }
    }
    let write = db.lanes().write;
    assert_eq!((write.waits, write.busy), (0, 0), "{write:?}");
    let tx = db.begin(TenantId(1)).await?;
    let rows = tx
        .select(&Select {
            tenant: TenantId(1),
            from: TableRef {
                table: id("seq_note"),
                alias: id("n"),
            },
            columns: vec![common::col("n", "ref")],
            filter: Cond::True,
            order: vec![],
            limit: None,
            offset: None,
        })
        .await?;
    tx.rollback().await?;
    let mut got: Vec<i64> = rows
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Text(s))) => s.strip_prefix('N').and_then(|n| n.parse().ok()),
            _ => None,
        })
        .collect();
    got.sort_unstable();
    let want: Vec<i64> = (100..100 + i64::try_from(n)?).collect();
    assert_eq!(got, want);
    Ok(())
}

#[tokio::test]
async fn crossing_writers_of_two_series_or_two_tables_never_deadlock() -> Result {
    let test = migrated().await?;
    let db = Arc::new(pool(&test, 4).await?);
    let (d, n) = (Arc::new(doc(Assign::Create)), Arc::new(note()));
    let rounds = 200;
    let mut tasks = Vec::new();
    for side in 0..2_i64 {
        let (db, d, n) = (Arc::clone(&db), Arc::clone(&d), Arc::clone(&n));
        tasks.push(tokio::spawn(async move {
            for _ in 0..rounds {
                let tx = db.begin(TenantId(1)).await?;
                // Opposite statement order on each side: companies 1 then 2, or 2 then 1; and the
                // note before or after the documents.
                let companies = if side == 0 { [1, 2] } else { [2, 1] };
                let docs = insert_docs(
                    &tx,
                    &[
                        (companies[0], Some("2026-12-01"), None),
                        (companies[1], Some("2026-12-01"), None),
                    ],
                    false,
                )
                .await?;
                let q = Insert {
                    tenant: TenantId(1),
                    table: id("seq_note"),
                    alias: id("seq_note"),
                    columns: vec![id("ref")],
                    computed: vec![],
                    rows: vec![vec![None]],
                    returning: vec![id("id")],
                    money: Vec::new(),
                };
                let notes: Vec<i64> = tx
                    .insert(&q)
                    .await?
                    .iter()
                    .filter_map(|r| match r.first() {
                        Some(Some(Value::Int(i))) => Some(*i),
                        _ => None,
                    })
                    .collect();
                let mut tables = vec![
                    (
                        id("seq_doc"),
                        vec![Target {
                            field: &d,
                            ids: docs,
                            kept: vec![],
                        }],
                    ),
                    (
                        id("seq_note"),
                        vec![Target {
                            field: &n,
                            ids: notes,
                            kept: vec![],
                        }],
                    ),
                ];
                if side == 1 {
                    tables.reverse();
                }
                tx.draw(&Draw {
                    tenant: TenantId(1),
                    tables,
                })
                .await?;
                tx.commit().await?;
            }
            Ok::<(), Box<dyn Error + Send + Sync>>(())
        }));
    }
    for task in tasks {
        task.await??;
    }
    let rows = docs(&db, 1).await?;
    for company in [1, 2] {
        let mut got: Vec<String> = rows
            .iter()
            .filter(|r| r.2 == company)
            .filter_map(|r| r.1.clone())
            .collect();
        got.sort();
        let want: Vec<String> = (1..=2 * rounds).map(|i| format!("D-2612-{i:03}")).collect();
        assert_eq!(got, want, "company {company}");
    }
    Ok(())
}

#[tokio::test]
async fn the_application_role_never_deletes_a_counter_and_cannot_pass_its_maximum() -> Result {
    let test = migrated().await?;
    let db = test.db();
    let mut f = note();
    f.start = sequence::COUNTER_MAX;
    // The first draw takes the maximum as its number and would move `next` past it: refused.
    let tx = db.begin(TenantId(1)).await?;
    let q = Insert {
        tenant: TenantId(1),
        table: id("seq_note"),
        alias: id("seq_note"),
        columns: vec![id("ref")],
        computed: vec![],
        rows: vec![vec![None]],
        returning: vec![id("id")],
        money: Vec::new(),
    };
    let ids: Vec<i64> = tx
        .insert(&q)
        .await?
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect();
    let e = tx.draw(&one("seq_note", &f, ids, vec![])).await.err();
    assert_eq!(e, Some(DbError::CounterMax));
    assert_eq!(e.as_ref().map(DbError::code), Some("ZN-S351"));
    drop(tx);
    // A counter row made, then a delete as the application role: refused by its grants.
    let f = note();
    let tx = db.begin(TenantId(1)).await?;
    let ids: Vec<i64> = tx
        .insert(&q)
        .await?
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect();
    tx.draw(&one("seq_note", &f, ids, vec![])).await?;
    tx.commit().await?;
    let app = raw(test.app_url()).await?;
    let gone = app
        .batch_execute(&format!(
            "BEGIN; SET LOCAL {} = '1'; DELETE FROM {}; COMMIT",
            zn_sql::TENANT_SETTING,
            sequence::TABLE
        ))
        .await
        .err()
        .and_then(|e| e.code().map(|s| s.code().to_owned()));
    assert_eq!(
        gone.as_deref(),
        Some("42501"),
        "no DELETE for the application role"
    );
    // The counter's own updates stay heap-only: its key never changes and fillfactor leaves room.
    let owner = raw(test.owner_url()).await?;
    let fill: Vec<String> = owner
        .query_one(
            "SELECT coalesce(reloptions, '{}') FROM pg_class WHERE relname = $1",
            &[&sequence::TABLE],
        )
        .await?
        .get(0);
    assert_eq!(fill, ["fillfactor=70"]);
    Ok(())
}

// ── The draw's plan at a thousand ids | #594 ──

/// `C{n}`, a second numbered field of the documents, never reset, dated by the tenant's today.
fn code() -> Numbered {
    Numbered {
        model: "demo:1".into(),
        field: "demo:4".into(),
        column: id("code"),
        parts: vec![Part::Text("C".into()), Part::Counter { width: 1 }],
        reset: Reset::Never,
        scope: vec![],
        date: None,
        assign: Assign::Create,
        start: 1,
        kind: zn_sql::sequence::Kind::Gapless,
    }
}

/// The executed plan of `draw` as `zn_app`, rolled back: one line per row.
async fn draw_plan(test: &TestDb, draw: &Draw<'_>) -> Result<String> {
    let st = sequence::draw(draw)?;
    Ok(
        common::executed_plan(test.app_url(), Some(draw.tenant), &st)
            .await?
            .join("\n"),
    )
}

/// The most rows one join of a plan removed by its filter.
fn removed_by_a_join(plan: &str) -> u64 {
    plan.lines()
        .filter_map(|l| l.split("Rows Removed by Join Filter: ").nth(1))
        .filter_map(|n| n.trim().parse::<u64>().ok())
        .max()
        .unwrap_or(0)
}

/// A draw of a thousand records sets their numbers from each record's own row, never a join of
/// one statement part with another that grows with the square of the ids (#594: the self-join
/// removed 999,000 rows and took 302 ms at 1000 ids).
#[tokio::test]
async fn a_draw_of_a_thousand_records_joins_nothing_quadratic() -> Result {
    let test = migrated().await?;
    let db = pool(&test, 2).await?;
    let (number, code) = (doc(Assign::Create), code());
    let tx = db.begin(TenantId(1)).await?;
    let rows: Vec<(i64, Option<&str>, Option<&str>)> = (0..1000)
        .map(|i| (1 + i % 2, Some("2026-12-01"), None))
        .collect();
    let ids = insert_docs(&tx, &rows, false).await?;
    tx.commit().await?;
    // One numbered field, then two on the same table (the second on half the records).
    let half: Vec<i64> = ids.iter().copied().step_by(2).collect();
    let one_field = one("seq_doc", &number, ids.clone(), vec![]);
    let two_fields = Draw {
        tenant: TenantId(1),
        tables: vec![(
            id("seq_doc"),
            vec![
                Target {
                    field: &number,
                    ids: ids.clone(),
                    kept: vec![],
                },
                Target {
                    field: &code,
                    ids: half.clone(),
                    kept: vec![],
                },
            ],
        )],
    };
    for (label, draw) in [("one field", &one_field), ("two fields", &two_fields)] {
        let plan = draw_plan(&test, draw).await?;
        assert!(
            plan.contains("Update on seq_doc"),
            "{label}: no update\n{plan}"
        );
        // Matching each record to its series (two here, a company each) removes at most one row
        // per record and series; the self-join removed each id against every other.
        let removed = removed_by_a_join(&plan);
        assert!(
            removed <= 2 * 1000,
            "{label}: a join removed {removed} rows\n{plan}"
        );
    }
    // The two-field draw numbers each record once per field it draws, and leaves the other alone.
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(tx.draw(&two_fields).await?, 1000);
    tx.commit().await?;
    let rows = docs(&db, 1).await?;
    assert_eq!(rows.iter().filter(|r| r.1.is_some()).count(), 1000);
    let c = raw(test.owner_url()).await?;
    let codes: Vec<(i64, Option<String>)> = c
        .query(
            "SELECT id, code FROM seq_doc WHERE tenant_id = 1 ORDER BY id",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    // Exactly the records of `half` carry a code, numbered C1 to C500 in id order.
    let with_code: Vec<(i64, String)> = codes
        .into_iter()
        .filter_map(|(id, c)| c.map(|c| (id, c)))
        .collect();
    let want: Vec<(i64, String)> = half
        .iter()
        .zip(1..=500)
        .map(|(id, n)| (*id, format!("C{n}")))
        .collect();
    assert_eq!(with_code, want);
    Ok(())
}

// ── A draw over a thousand series | #615 ──

/// The most loops of one scan of a statement part (`CTE Scan on`) in an executed plan: above one,
/// a part is read again for every row of another.
fn most_cte_loops(plan: &str) -> u64 {
    plan.lines()
        .filter(|l| l.contains("CTE Scan on"))
        .filter_map(|l| l.split("loops=").nth(1))
        .filter_map(|n| n.trim_end_matches(')').trim().parse::<u64>().ok())
        .max()
        .unwrap_or(0)
}

/// A draw of a thousand records, each in a series of its own (a company each, a monthly reset),
/// matches each record to its counter once, with new counters and again with counters that exist:
/// no join removes rows by the thousand and no statement part is read once per row of another
/// (#615: the record-to-series-to-counter join removed about 30M rows and took 15.1 s, and the
/// counter upsert read the draw's series once per counter it updated).
#[tokio::test]
async fn a_draw_over_a_thousand_series_matches_each_record_once() -> Result {
    let test = migrated().await?;
    let db = pool(&test, 2).await?;
    let number = doc(Assign::Create);
    for round in ["new counters", "counters that exist"] {
        let tx = db.begin(TenantId(1)).await?;
        let rows: Vec<(i64, Option<&str>, Option<&str>)> =
            (0..1000).map(|c| (c, Some("2026-12-01"), None)).collect();
        let ids = insert_docs(&tx, &rows, false).await?;
        tx.commit().await?;
        let draw = one("seq_doc", &number, ids, vec![]);
        let plan = draw_plan(&test, &draw).await?;
        assert!(
            plan.contains("Update on seq_doc"),
            "{round}: no update\n{plan}"
        );
        let removed = removed_by_a_join(&plan);
        assert!(
            removed < 1000,
            "{round}: a join removed {removed} rows\n{plan}"
        );
        let loops = most_cte_loops(&plan);
        assert!(loops <= 1, "{round}: a part read {loops} times\n{plan}");
        let tx = db.begin(TenantId(1)).await?;
        assert_eq!(tx.draw(&draw).await?, 1000, "{round}");
        tx.commit().await?;
    }
    // Each company's two records, one per round, carry the first two numbers of its series.
    let rows = docs(&db, 1).await?;
    assert_eq!(rows.len(), 2000);
    for company in 0..1000 {
        let mine: Vec<Option<String>> = rows
            .iter()
            .filter(|r| r.2 == company)
            .map(|r| r.1.clone())
            .collect();
        assert_eq!(
            mine,
            [Some("D-2612-001".to_owned()), Some("D-2612-002".to_owned())],
            "company {company}"
        );
    }
    Ok(())
}

// ── The counter upsert's branches and the missed series | #657 ──

/// `T-{n:3}`, never reset, scoped by the text `state`, dated by the tenant's today, numbering
/// `code`.
fn tagged() -> Numbered {
    Numbered {
        model: "demo:7".into(),
        field: "demo:8".into(),
        column: id("code"),
        parts: vec![Part::Text("T-".into()), Part::Counter { width: 3 }],
        reset: Reset::Never,
        scope: vec![id("state")],
        date: None,
        assign: Assign::Create,
        start: 1,
        kind: zn_sql::sequence::Kind::Gapless,
    }
}

/// Inserts one document of `tenant` 1 as the owner, committed; its id.
async fn insert_raw(
    owner: &tokio_postgres::Client,
    state: &str,
    code: Option<&str>,
) -> Result<i64> {
    Ok(owner
        .query_one(
            "INSERT INTO seq_doc (tenant_id, state, code) VALUES (1, $1, $2) RETURNING id",
            &[&state, &code],
        )
        .await?
        .get(0))
}

/// The counter of `model` in tenant 1 under the one-text scope `state`: `next`, `drawn_at` as
/// text, and whether `drawn_at` is after `since`.
async fn tagged_counter(
    owner: &tokio_postgres::Client,
    state: &str,
    since: Option<&str>,
) -> Result<(i64, Option<String>, Option<bool>)> {
    let row = owner
        .query_one(
            "SELECT next, drawn_at::text, drawn_at > $3::text::timestamptz FROM \
             zn_sequence_counter WHERE tenant_id = 1 AND model = $1 AND scope = \
             jsonb_build_array($2::text) AND period = ''",
            &[&"demo:7", &state, &since],
        )
        .await?;
    Ok((row.get(0), row.get(1), row.get(2)))
}

/// A kept number above a counter that exists raises it (`GREATEST` picks the kept value), a write
/// that only keeps leaves the counter's `drawn_at`, and a drawing write moves it, all under a
/// scope text with a quote, double quotes and non-ASCII letters, so the map keys of an existing
/// counter match through `jsonb` escaping.
#[tokio::test]
async fn a_kept_number_raises_a_counter_that_exists_and_only_a_draw_moves_its_drawn_at() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let owner = raw(t.owner_url()).await?;
    let f = tagged();
    let state = "O'Brien \"\u{fc}\" \u{3a9}";
    // A first draw makes the counter: next 2, stamped.
    let first = insert_raw(&owner, state, None).await?;
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(tx.draw(&one("seq_doc", &f, vec![first], vec![])).await?, 1);
    tx.commit().await?;
    let (next, stamped, _) = tagged_counter(&owner, state, None).await?;
    assert_eq!(next, 2);
    let Some(stamped) = stamped else {
        return Err("a drawing write stamps drawn_at".into());
    };
    // A write that only keeps `T-040`: the counter rises above it and keeps its stamp.
    let kept_id = insert_raw(&owner, state, Some("T-040")).await?;
    let kept: Vec<Kept> = sequence::kept(kept_id, &f.parts, "T-040")
        .into_iter()
        .collect();
    assert_eq!(kept.len(), 1);
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(tx.draw(&one("seq_doc", &f, vec![], kept)).await?, 0);
    tx.commit().await?;
    assert_eq!(
        tagged_counter(&owner, state, Some(&stamped)).await?,
        (41, Some(stamped.clone()), Some(false))
    );
    // A drawing write continues past the kept number and stamps the counter again.
    let last = insert_raw(&owner, state, None).await?;
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(tx.draw(&one("seq_doc", &f, vec![last], vec![])).await?, 1);
    tx.commit().await?;
    let (next, _, moved) = tagged_counter(&owner, state, Some(&stamped)).await?;
    assert_eq!((next, moved), (42, Some(true)));
    let codes: Vec<(i64, Option<String>)> = owner
        .query(
            "SELECT id, code FROM seq_doc WHERE tenant_id = 1 ORDER BY id",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        codes,
        [
            (first, Some("T-001".to_owned())),
            (kept_id, Some("T-040".to_owned())),
            (last, Some("T-041".to_owned())),
        ]
    );
    Ok(())
}

/// A dated record whose series key the counter map misses is refused (`ZNV07` rule 2, `ZN-S353`)
/// and its counter rolls back, never left unnumbered while the counter moves. A scope holds only
/// `int8` and `text` values, whose equal keys print the same text, so no manifest reaches it; a
/// `numeric` scope does: `[1.0]` conflicts with the stored `[1.00]` (equal as `jsonb`), whose key
/// text the upsert returns.
#[tokio::test]
async fn a_record_whose_series_the_counter_map_misses_is_refused() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let owner = raw(t.owner_url()).await?;
    let mut f = tagged();
    f.scope = vec![id("amount")];
    owner
        .batch_execute(&format!(
            "INSERT INTO {} (tenant_id, model, field, scope, period, next) VALUES \
             (1, 'demo:7', 'demo:8', '[1.00]', '', 7)",
            sequence::TABLE
        ))
        .await?;
    let doc: i64 = owner
        .query_one(
            "INSERT INTO seq_doc (tenant_id, amount) VALUES (1, 1.0) RETURNING id",
            &[],
        )
        .await?
        .get(0);
    let tx = db.begin(TenantId(1)).await?;
    let e = tx.draw(&one("seq_doc", &f, vec![doc], vec![])).await.err();
    assert_eq!(
        e,
        Some(DbError::Series {
            rule: sequence::SERIES_MISSED,
            ids: vec![doc]
        })
    );
    assert_eq!(e.as_ref().map(DbError::code), Some("ZN-S353"));
    // The transaction cannot commit past the refusal (it rolls back, `25P02`); read on a connection
    // opened after it, nothing moved: the counter holds 7 and the record has no number. With the
    // record skipped instead (before #657), the draw answered and this commit kept the counter at 8.
    let ended = tx.commit().await.err();
    assert!(
        matches!(&ended, Some(DbError::Query { sqlstate: Some(s), .. }) if s == "25P02"),
        "{ended:?}"
    );
    drop(owner);
    let fresh = raw(t.owner_url()).await?;
    let row = fresh
        .query_one(
            "SELECT (SELECT next FROM zn_sequence_counter WHERE tenant_id = 1 AND model = \
             'demo:7'), (SELECT code FROM seq_doc WHERE tenant_id = 1 AND id = $1)",
            &[&doc],
        )
        .await?;
    assert_eq!(
        (row.get::<_, i64>(0), row.get::<_, Option<String>>(1)),
        (7, None)
    );
    Ok(())
}

// ── draw counts | #557 ──

/// Sends `draw` alone and commits: what it answered.
async fn drawn_by(db: &Db, draw: &Draw<'_>) -> Result<sequence::Drawn> {
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(sequence::draw_item(draw)?));
    let (tx, answers) = db.open(TenantId(1), Opening::default(), wave).await?;
    let drawn = match answers.get(at) {
        Some(Answer::Rows(rows)) => sequence::drawn(rows)?,
        other => return Err(format!("the draw answered {other:?}").into()),
    };
    tx.commit().await?;
    Ok(drawn)
}

/// [`code`] as a fast field.
fn fast_code() -> Numbered {
    Numbered {
        kind: sequence::Kind::Fast,
        ..code()
    }
}

#[tokio::test]
async fn a_draw_counts_its_records_once_and_its_numbers_per_kind() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let (gapless, fast) = (doc(Assign::Create), fast_code());
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, Some("2026-12-03"), None); 6], false).await?;
    tx.commit().await?;
    // Three records draw a gapless number, two others a fast one.
    let five = Draw {
        tenant: TenantId(1),
        tables: vec![(
            id("seq_doc"),
            vec![
                Target {
                    field: &gapless,
                    ids: ids[..3].to_vec(),
                    kept: vec![],
                },
                Target {
                    field: &fast,
                    ids: ids[3..5].to_vec(),
                    kept: vec![],
                },
            ],
        )],
    };
    let want = sequence::Drawn {
        numbered: 5,
        gapless: 3,
        fast: 2,
    };
    assert_eq!(drawn_by(db, &five).await?, want);
    // One record drawing both fields: one record, two numbers.
    let both = Draw {
        tenant: TenantId(1),
        tables: vec![(
            id("seq_doc"),
            vec![
                Target {
                    field: &gapless,
                    ids: vec![ids[5]],
                    kept: vec![],
                },
                Target {
                    field: &fast,
                    ids: vec![ids[5]],
                    kept: vec![],
                },
            ],
        )],
    };
    let want = sequence::Drawn {
        numbered: 1,
        gapless: 1,
        fast: 1,
    };
    assert_eq!(drawn_by(db, &both).await?, want);
    Ok(())
}

#[tokio::test]
async fn a_when_draw_counts_only_the_records_it_numbers() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let owner = raw(t.owner_url()).await?;
    let f = doc(Assign::When {
        column: id("state"),
        values: vec!["confirmed".into()],
    });
    let mut ids = Vec::new();
    for (state, number) in [
        ("confirmed", Some("D-2612-007")),
        ("confirmed", None),
        ("confirmed", None),
        ("draft", None),
    ] {
        let row = owner
            .query_one(
                "INSERT INTO seq_doc (tenant_id, company, dated, state, number) \
                 VALUES (1, 1, '2026-12-03', $1, $2) RETURNING id",
                &[&state, &number],
            )
            .await?;
        ids.push(row.get::<_, i64>(0));
    }
    // The first holds a number already and the last is not at the value: two are numbered.
    let want = sequence::Drawn {
        numbered: 2,
        gapless: 2,
        fast: 0,
    };
    assert_eq!(
        drawn_by(db, &one("seq_doc", &f, ids.clone(), vec![])).await?,
        want
    );
    // Again: nothing is due.
    assert_eq!(
        drawn_by(db, &one("seq_doc", &f, ids, vec![])).await?,
        sequence::Drawn::default()
    );
    Ok(())
}

#[tokio::test]
async fn a_draw_that_only_keeps_numbers_counts_none() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let f = doc(Assign::Create);
    let tx = db.begin(TenantId(1)).await?;
    let ids = insert_docs(&tx, &[(1, Some("2026-12-03"), Some("D-2612-040"))], false).await?;
    tx.commit().await?;
    let kept: Vec<Kept> = sequence::kept(ids[0], &f.parts, "D-2612-040")
        .into_iter()
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        drawn_by(db, &one("seq_doc", &f, ids, kept)).await?,
        sequence::Drawn::default()
    );
    Ok(())
}

/// The day read ahead of an insert is the one its fill writes, in the same transaction (#1010).
#[tokio::test]
async fn the_day_read_ahead_is_the_one_the_fill_writes() -> Result {
    let test = migrated().await?;
    let tx = test.db().begin(TenantId(1)).await?;
    let day = tx.today().await?;
    insert_docs(&tx, &[(1, None, None)], true).await?;
    tx.commit().await?;
    let rows = docs(test.db(), 1).await?;
    assert_eq!(rows[0].3.clone().map(Value::Date), Some(day));
    Ok(())
}

// ── The two-digit year and a kept number's own date | #1011 ──

/// The calendar year of the day the transaction's draw takes as today.
async fn this_year(tx: &Tx) -> Result<i32> {
    match tx.today().await? {
        Value::Date(day) => Ok(day.get(..4).unwrap_or_default().parse()?),
        other => Err(format!("{other:?}").into()),
    }
}

/// Draws for one document of company 1 dated 3 December of `year`, its number drawn or, with
/// `given`, kept; its text, or the draw's refusal. Rolled back after.
async fn dated_draw(
    db: &Db,
    f: &Numbered,
    year: impl Fn(i32) -> i32,
    given: bool,
) -> Result<std::result::Result<String, DbError>> {
    let tx = db.begin(TenantId(1)).await?;
    let year = year(this_year(&tx).await?);
    let day = format!("{year:04}-12-03");
    let text = format!("D-{:02}12-007", year % 100);
    let number = given.then_some(text.as_str());
    let ids = insert_docs(&tx, &[(1, Some(&day), number)], false).await?;
    let kept: Vec<Kept> = number
        .and_then(|n| sequence::kept(ids[0], &f.parts, n))
        .into_iter()
        .collect();
    assert_eq!(kept.len(), usize::from(given), "{text}");
    let drawing = if given { vec![] } else { ids.clone() };
    let drawn = tx.draw(&one("seq_doc", f, drawing, kept)).await;
    Ok(match drawn {
        Ok(_) => {
            let rows = tx
                .select(&Select {
                    tenant: TenantId(1),
                    from: TableRef {
                        table: id("seq_doc"),
                        alias: id("d"),
                    },
                    columns: vec![common::col("d", "number")],
                    filter: Cond::True,
                    order: vec![],
                    limit: None,
                    offset: None,
                })
                .await?;
            tx.rollback().await?;
            Ok(cell_text(rows.first().and_then(|r| r.first())))
        }
        Err(e) => {
            if let DbError::Series { ids: named, .. } = &e {
                assert_eq!(*named, ids, "the refusal names the record");
            }
            Err(e)
        }
    })
}

/// A format with `{yy}` and no `{year}` numbers exactly the 100 years from 50 back to 49 ahead,
/// drawn and given; 51 back and 50 ahead share their text with a year inside and are refused.
#[tokio::test]
async fn a_two_digit_year_numbers_only_the_hundred_years_around_today() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let f = doc(Assign::Create);
    for given in [false, true] {
        for off in [-50, 0, 49] {
            let got = dated_draw(db, &f, |y| y + off, given).await?;
            assert!(got.is_ok(), "{off}, given {given}: {got:?}");
        }
        for off in [-51, 50, -2000] {
            let got = dated_draw(db, &f, |y| (y + off).max(1), given).await?;
            assert!(
                matches!(
                    got,
                    Err(DbError::Series {
                        rule: sequence::YEAR_OUTSIDE,
                        ..
                    })
                ),
                "{off}, given {given}: {got:?}"
            );
        }
    }
    Ok(())
}

/// Year 26 stays free where no two centuries share a text: the format shows the whole year, or one
/// counter serves every year.
#[tokio::test]
async fn any_year_is_numbered_where_no_two_centuries_share_a_text() -> Result {
    let t = migrated().await?;
    let db = t.db();
    for (format, reset, want) in [
        ("D-{year}-{n:3}", Reset::Year, "D-0026-001"),
        ("D-{year}{yy}-{n:3}", Reset::Year, "D-002626-001"),
        ("D-{yy}-{n:3}", Reset::Never, "D-26-001"),
    ] {
        let mut f = doc(Assign::Create);
        f.parts = parse_format(format);
        f.reset = reset;
        let got = dated_draw(db, &f, |_| 26, false).await?;
        assert_eq!(got, Ok(want.to_owned()), "{format}");
    }
    Ok(())
}

/// A number of `format` without a date field, on `seq_doc.code`.
fn undated(format: &str, reset: Reset) -> Numbered {
    Numbered {
        parts: parse_format(format),
        reset,
        scope: vec![],
        ..tagged()
    }
}

/// Keeps `text` as a new document's number of `f`, committed; the draw's refusal otherwise.
async fn keep(
    db: &Db,
    owner: &tokio_postgres::Client,
    f: &Numbered,
    text: &str,
) -> Result<std::result::Result<(), DbError>> {
    let doc = insert_raw(owner, "kept", Some(text)).await?;
    let kept: Vec<Kept> = sequence::kept(doc, &f.parts, text).into_iter().collect();
    assert_eq!(kept.len(), 1, "{text} matches the format");
    let tx = db.begin(TenantId(1)).await?;
    if let Err(e) = tx.draw(&one("seq_doc", f, vec![], kept)).await {
        return Ok(Err(e));
    }
    tx.commit().await?;
    Ok(Ok(()))
}

/// `(period, next)` of every counter of tenant 1, by period.
async fn counters(owner: &tokio_postgres::Client) -> Result<Vec<(String, i64)>> {
    Ok(owner
        .query(
            "SELECT period, next FROM zn_sequence_counter WHERE tenant_id = 1 ORDER BY period",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// Without a date field a given number names its own period: last year's raises last year's
/// counter and leaves today's series alone, for each reset, and a `{yy}` resolves to the year of
/// its text inside the 100 years.
#[tokio::test]
async fn a_given_number_without_a_date_field_names_its_own_period() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let owner = raw(t.owner_url()).await?;
    let y = this_year(&db.begin(TenantId(1)).await?).await?;
    for (format, reset, text, period) in [
        (
            "Y{year}-{n:3}",
            Reset::Year,
            format!("Y{}-040", y - 1),
            format!("{}", y - 1),
        ),
        (
            "M{year}{month}-{n:3}",
            Reset::Month,
            format!("M{}07-040", y - 1),
            format!("{}-07", y - 1),
        ),
        (
            "D{yy}{month}{day}-{n:3}",
            Reset::Day,
            format!("D{:02}0731-040", (y - 1) % 100),
            format!("{}-07-31", y - 1),
        ),
        (
            "B{yy}-{n:3}",
            Reset::Year,
            format!("B{:02}-040", (y - 50) % 100),
            format!("{}", y - 50),
        ),
        (
            "A{yy}-{n:3}",
            Reset::Year,
            format!("A{:02}-040", (y + 49) % 100),
            format!("{}", y + 49),
        ),
        (
            "Z{year}-{n:3}",
            Reset::Year,
            "Z0026-040".to_owned(),
            "0026".to_owned(),
        ),
        (
            "N{year}-{n:3}",
            Reset::Never,
            format!("N{}-040", y - 1),
            String::new(),
        ),
    ] {
        owner
            .batch_execute("DELETE FROM zn_sequence_counter")
            .await?;
        let f = undated(format, reset);
        assert_eq!(keep(db, &owner, &f, &text).await?, Ok(()), "{text}");
        assert_eq!(counters(&owner).await?, [(period, 41)], "{text}");
    }
    // The period of a given number is the draw's own key: a number given for this month is
    // followed by the next one drawn in it.
    owner
        .batch_execute("DELETE FROM zn_sequence_counter")
        .await?;
    let f = undated("M{yy}{month}-{n:3}", Reset::Month);
    let tx = db.begin(TenantId(1)).await?;
    let Value::Date(day) = tx.today().await? else {
        return Err("no day".into());
    };
    let text = format!("M{}{}-040", &day[2..4], &day[5..7]);
    let given = insert_raw(&owner, "kept", Some(&text)).await?;
    let next = insert_raw(&owner, "open", None).await?;
    let kept: Vec<Kept> = sequence::kept(given, &f.parts, &text).into_iter().collect();
    tx.draw(&one("seq_doc", &f, vec![next], kept)).await?;
    tx.commit().await?;
    assert_eq!(
        counters(&owner).await?,
        [(day.get(..7).unwrap_or_default().to_owned(), 42)]
    );
    Ok(())
}

/// Without a date field a given number is refused only when it shows no real date: a day past its
/// month's end, or a `{year}` and a `{yy}` that disagree. Nothing of it is kept.
#[tokio::test]
async fn a_given_number_that_shows_no_real_date_is_refused() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let owner = raw(t.owner_url()).await?;
    let day = || undated("D{year}{month}{day}-{n:3}", Reset::Day);
    let both = || undated("B{year}/{yy}-{n:3}", Reset::Year);
    let yearless = || undated("M{month}{day}-{n:3}", Reset::Never);
    for (f, text) in [
        (day(), "D20260231-001"),
        (day(), "D20250229-001"),
        (day(), "D19000229-001"),
        (day(), "D20260431-001"),
        (both(), "B2026/25-001"),
        (yearless(), "M0230-001"),
    ] {
        let got = keep(db, &owner, &f, text).await?;
        assert!(
            matches!(
                got,
                Err(DbError::Series {
                    rule: sequence::KEPT_PARTS,
                    ..
                })
            ),
            "{text}: {got:?}"
        );
    }
    assert!(counters(&owner).await?.is_empty(), "nothing was kept");
    for (f, text) in [
        (day(), "D20240229-001"),
        (day(), "D20000229-001"),
        (day(), "D99991231-001"),
        (both(), "B2026/26-001"),
        (yearless(), "M0229-001"),
    ] {
        assert_eq!(keep(db, &owner, &f, text).await?, Ok(()), "{text}");
    }
    Ok(())
}

/// One draw that breaks every rule answers them one at a time, in this order as each is mended:
/// the null date, the year outside, the other period, the unreal date, the missed series.
#[tokio::test]
async fn a_draw_that_breaks_several_rules_answers_them_in_order() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let owner = raw(t.owner_url()).await?;
    // A scope no manifest declares, so the counter map misses its series (#657).
    let mut missed = tagged();
    missed.scope = vec![id("amount")];
    owner
        .batch_execute(&format!(
            "INSERT INTO {} (tenant_id, model, field, scope, period, next) VALUES \
             (1, 'demo:7', 'demo:8', '[1.00]', '', 7)",
            sequence::TABLE
        ))
        .await?;
    let amount: i64 = owner
        .query_one(
            "INSERT INTO seq_doc (tenant_id, amount) VALUES (1, 1.0) RETURNING id",
            &[],
        )
        .await?
        .get(0);
    let unreal = insert_raw(&owner, "kept", Some("D20260231-001")).await?;
    let (f, mut days) = (
        doc(Assign::Create),
        undated("D{year}{month}{day}-{n:3}", Reset::Day),
    );
    days.field = "demo:9".into();
    let order = [
        sequence::DATE_NULL,
        sequence::YEAR_OUTSIDE,
        sequence::KEPT_PERIOD,
        sequence::KEPT_PARTS,
        sequence::SERIES_MISSED,
    ];
    for (mended, rule) in order.into_iter().enumerate() {
        let tx = db.begin(TenantId(1)).await?;
        let y = this_year(&tx).await?;
        let (day, other) = (format!("{y}-12-03"), format!("D-{:02}11-004", y % 100));
        let ids = insert_docs(
            &tx,
            &[
                (1, (mended > 0).then_some(day.as_str()), None),
                (1, Some(if mended > 1 { &day } else { "0026-12-03" }), None),
                (1, Some(&day), Some(&other)),
            ],
            false,
        )
        .await?;
        let of = |n: &Numbered, doc: i64, text: &str| sequence::kept(doc, &n.parts, text);
        let kept = if mended > 2 {
            None
        } else {
            of(&f, ids[2], &other)
        };
        let shown = if mended > 3 {
            None
        } else {
            of(&days, unreal, "D20260231-001")
        };
        let broken = [ids[0], ids[1], ids[2], unreal, amount][mended];
        let e = tx
            .draw(&Draw {
                tenant: TenantId(1),
                tables: vec![(
                    id("seq_doc"),
                    vec![
                        Target {
                            field: &missed,
                            ids: vec![amount],
                            kept: vec![],
                        },
                        Target {
                            field: &days,
                            ids: vec![],
                            kept: shown.into_iter().collect(),
                        },
                        Target {
                            field: &f,
                            ids: ids[..2].to_vec(),
                            kept: kept.into_iter().collect(),
                        },
                    ],
                )],
            })
            .await
            .err();
        assert_eq!(
            e,
            Some(DbError::Series {
                rule,
                ids: vec![broken]
            }),
            "{mended} mended"
        );
    }
    Ok(())
}

/// A year outside is refused before the counters move: with the series' counter held by another
/// transaction, the answer is the rule's, never the lock wait's.
#[tokio::test]
async fn a_year_outside_is_refused_without_waiting_for_a_counter() -> Result {
    let t = migrated().await?;
    let db = t.db();
    let f = doc(Assign::Create);
    let tx = db.begin(TenantId(1)).await?;
    let day = format!("{}-12-03", this_year(&tx).await?);
    let ids = insert_docs(&tx, &[(1, Some(&day), None)], false).await?;
    tx.draw(&one("seq_doc", &f, ids, vec![])).await?;
    tx.commit().await?;
    let owner = raw(t.owner_url()).await?;
    owner
        .batch_execute("BEGIN; SELECT 1 FROM zn_sequence_counter FOR UPDATE")
        .await?;
    let mut answers = Vec::new();
    for second in ["0026-12-03", &day] {
        let tx = db.begin(TenantId(1)).await?;
        let ids = insert_docs(
            &tx,
            &[(1, Some(&day), None), (1, Some(second), None)],
            false,
        )
        .await?;
        answers.push((
            tx.draw(&one("seq_doc", &f, ids.clone(), vec![]))
                .await
                .err(),
            ids[1],
        ));
    }
    owner.batch_execute("ROLLBACK").await?;
    let (held, outside) = (answers.pop(), answers.pop());
    assert!(
        matches!(&outside, Some((Some(DbError::Series { rule: sequence::YEAR_OUTSIDE, ids }), doc))
            if ids == &[*doc]),
        "{outside:?}"
    );
    assert!(
        matches!(&held, Some((Some(e), _)) if e.sqlstate() == Some("55P03")),
        "the counter was held: {held:?}"
    );
    Ok(())
}
