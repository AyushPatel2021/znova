//! Measures the bulk insert of one page against the other write forms (docs/decisions.md 7.26 part
//! 6, DD3, B5), as `zn_app` with row-level security forced, on a test database it drops after:
//!
//! ```text
//! cargo run -p zn-sql --release --example bulk_measure -j 2
//! ```
//!
//! - **A** `Tx::bulk_insert`: one `MERGE` over `unnest` per model in one statement, the id runs
//!   returned.
//! - **A'** the same rows by `INSERT ... SELECT` over the same `unnest`, no ids (root only; a
//!   reference: what returning the ids costs).
//! - **B** today's write path ([`zn_sql::render::insert`]): the heads by numbered `MERGE ... VALUES`
//!   with `returning id`, the lines by `INSERT ... VALUES` after their heads' ids came back, each
//!   split under 65,535 parameters.
//!
//! The `COPY` form (C) is measured with `psql` only and never built (B5). Per page size (1 to
//! 50,000 heads, alone or with 4 lines each): 2 warm-ups, then the median and the spread of 7 runs
//! of the page's transaction (`BEGIN` to `COMMIT`), its rows per second, its statements and round
//! trips (`zn_sql::meter`), the server's execution and planning time (`pg_stat_statements` of this
//! database), its WAL bytes (the insert position before and after; other databases' writes on the
//! same server add noise, the median keeps it out) and the client's render time. The tables are
//! emptied before each run.

use std::error::Error;
use std::time::{Duration, Instant};

use tokio_postgres::{Client, NoTls};
use zn_sql::bulk::{Bulk, BulkModel, Kind, Parent};
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::query::{CurrencyTable, Fit, Insert, TenantId, Value};
use zn_sql::render::{MAX_PARAMS, bulk_insert, insert};
use zn_sql::{Db, DbConfig, Ident, Row, Tx};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// Heads of 10 columns (a unique code, two more indexes, money fitted to its currency) and lines of
/// 6 under a composite foreign key, both FORCE row-level security. Auto-vacuum is off on both: the
/// tables are emptied before every run, and an auto-analyze landing while a run's heads are still
/// uncommitted records `bulk_head` as empty, which flips the foreign key check of B's later line
/// statements to a scan (seen: one 9,362-row statement past 120 s at 50,000 heads, every time).
/// Tables that are not emptied before each write do not hit this; the measurement keeps it out.
const SETUP: &str = r"
CREATE EXTENSION IF NOT EXISTS pg_stat_statements;
CREATE TABLE mcur (
  tenant_id bigint NOT NULL, id bigint NOT NULL, decimals bigint, PRIMARY KEY (tenant_id, id));
INSERT INTO mcur VALUES (1, 7, 2);
CREATE TABLE bulk_head (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  num int8,
  name text,
  amount numeric(14,2),
  price numeric,
  currency bigint,
  due date,
  seen timestamptz,
  active bool,
  data jsonb,
  code text,
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, code)
) WITH (autovacuum_enabled = off);
CREATE INDEX bulk_head_due ON bulk_head (tenant_id, due);
CREATE INDEX bulk_head_name ON bulk_head (tenant_id, name);
CREATE TABLE bulk_line (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  head bigint NOT NULL,
  seq int8,
  label text,
  qty numeric(10,3),
  done bool,
  note text,
  PRIMARY KEY (tenant_id, id),
  FOREIGN KEY (tenant_id, head) REFERENCES bulk_head (tenant_id, id)
) WITH (autovacuum_enabled = off);
CREATE INDEX bulk_line_head ON bulk_line (tenant_id, head);
ALTER TABLE mcur ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcur FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON mcur USING ({policy}) WITH CHECK ({policy});
ALTER TABLE bulk_head ENABLE ROW LEVEL SECURITY;
ALTER TABLE bulk_head FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON bulk_head USING ({policy}) WITH CHECK ({policy});
ALTER TABLE bulk_line ENABLE ROW LEVEL SECURITY;
ALTER TABLE bulk_line FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON bulk_line USING ({policy}) WITH CHECK ({policy});
";

const SIZES: [usize; 5] = [1, 100, 1_000, 10_000, 50_000];
const WARM: usize = 2;
const RUNS: usize = 7;
const HEAD: [&str; 10] = [
    "num", "name", "amount", "price", "currency", "due", "seen", "active", "data", "code",
];
const HEAD_KINDS: [Kind; 10] = [
    Kind::Int,
    Kind::Text,
    Kind::Decimal,
    Kind::Decimal,
    Kind::Int,
    Kind::Date,
    Kind::Timestamp,
    Kind::Bool,
    Kind::Json,
    Kind::Text,
];
const LINE: [&str; 5] = ["seq", "label", "qty", "done", "note"];
const LINE_KINDS: [Kind; 5] = [Kind::Int, Kind::Text, Kind::Decimal, Kind::Bool, Kind::Text];

fn ident(s: &str) -> Result<Ident> {
    Ok(Ident::new(s)?)
}

fn idents(names: &[&str]) -> Result<Vec<Ident>> {
    names.iter().map(|n| ident(n)).collect()
}

fn int(i: usize) -> Value {
    Value::Int(i64::try_from(i).unwrap_or(i64::MAX))
}

fn heads(n: usize) -> Vec<Vec<Option<Value>>> {
    (0..n)
        .map(|i| {
            vec![
                Some(int(i)),
                Some(Value::Text(format!("head {}", i % 977))),
                Some(Value::Decimal(format!("{}.{:02}", i % 10_000, i % 100))),
                Some(Value::Decimal(format!("{}.5", i % 1_000))),
                Some(Value::Int(7)),
                Some(Value::Date(format!(
                    "2026-{:02}-{:02}",
                    i % 12 + 1,
                    i % 28 + 1
                ))),
                Some(Value::Timestamp(format!(
                    "2026-01-01T{:02}:{:02}:00Z",
                    i % 24,
                    i % 60
                ))),
                Some(Value::Bool(i % 2 == 0)),
                (i % 3 != 0).then(|| Value::Json(serde_json::json!({"n": i, "tag": "x"}))),
                Some(Value::Text(format!("c{i}"))),
            ]
        })
        .collect()
}

fn lines(n: usize) -> Vec<Vec<Option<Value>>> {
    (0..n)
        .map(|i| {
            vec![
                Some(int(i % 4)),
                Some(Value::Text(format!("line {i}"))),
                Some(Value::Decimal(format!("{}.125", i % 50))),
                Some(Value::Bool(i % 5 == 0)),
                (i % 2 == 0).then(|| Value::Text("note".into())),
            ]
        })
        .collect()
}

fn fit() -> Result<Fit> {
    Ok(Fit {
        column: ident("price")?,
        currency: ident("currency")?,
        table: CurrencyTable {
            table: ident("mcur")?,
            decimals: ident("decimals")?,
        },
        at: 3,
    })
}

fn insert_of(table: &str, columns: &[&str], rows: Vec<Vec<Option<Value>>>) -> Result<Insert> {
    Ok(Insert {
        tenant: TenantId(1),
        table: ident(table)?,
        alias: ident("t0")?,
        columns: idents(columns)?,
        computed: vec![],
        rows,
        returning: vec![],
        money: if table == "bulk_head" {
            vec![fit()?]
        } else {
            vec![]
        },
    })
}

/// One page: `n` heads, with 4 lines each when `with_lines`.
struct Page {
    heads: Vec<Vec<Option<Value>>>,
    lines: Vec<Vec<Option<Value>>>,
}

impl Page {
    fn new(n: usize, with_lines: bool) -> Self {
        Self {
            heads: heads(n),
            lines: if with_lines { lines(4 * n) } else { vec![] },
        }
    }

    fn rows(&self) -> usize {
        self.heads.len() + self.lines.len()
    }

    fn bulk(&self) -> Result<Bulk> {
        let mut models = vec![BulkModel {
            insert: insert_of("bulk_head", &HEAD, self.heads.clone())?,
            kinds: HEAD_KINDS.to_vec(),
            fill: vec![],
            guard: vec![],
            parent: None,
            runs: None,
        }];
        if !self.lines.is_empty() {
            let positions = (0..self.lines.len())
                .map(|i| i64::try_from(i / 4 + 1))
                .collect::<std::result::Result<_, _>>()?;
            models.push(BulkModel {
                insert: insert_of("bulk_line", &LINE, self.lines.clone())?,
                kinds: LINE_KINDS.to_vec(),
                fill: vec![],
                guard: vec![],
                parent: Some(Parent {
                    model: 0,
                    column: ident("head")?,
                    positions,
                }),
                runs: None,
            });
        }
        Ok(Bulk {
            tenant: TenantId(1),
            models,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    A,
    APrime,
    B,
}

impl Variant {
    fn label(self) -> &'static str {
        match self {
            Self::A => "A  bulk MERGE over unnest, runs",
            Self::APrime => "A' INSERT ... SELECT unnest, no ids",
            Self::B => "B  today's ... VALUES, split",
        }
    }
}

/// What one run cost.
#[derive(Clone, Copy, Default)]
struct Run {
    wall: Duration,
    render: Duration,
    statements: u32,
    round_trips: u32,
    server_ms: f64,
    wal: i64,
}

/// A' from A's own text: the root's `MERGE ... USING (<src>) AS "zn$rows" ... INSERT (<cols>)
/// VALUES (<vals>) RETURNING ...` as `INSERT INTO <t> (<cols>) SELECT <vals> FROM (<src>) AS
/// "zn$rows"`, with the same parameters.
fn a_prime(sql: &str) -> Result<String> {
    let cut = |s: &str, from: &str, to: &str| -> Result<String> {
        let start = s.find(from).ok_or("A' marker missing")? + from.len();
        let end = s[start..].find(to).ok_or("A' marker missing")? + start;
        Ok(s[start..end].to_owned())
    };
    let src = cut(sql, "USING (", ") AS \"zn$rows\" ON FALSE")?;
    let cols = cut(sql, "THEN INSERT (", ") VALUES (")?;
    let vals = cut(sql, ") VALUES (", ") RETURNING ")?;
    Ok(format!(
        "INSERT INTO \"bulk_head\" ({cols}) SELECT {vals} FROM ({src}) AS \"zn$rows\""
    ))
}

/// B: the heads in numbered `MERGE ... VALUES` statements under the parameter limit, then the lines
/// with their heads' ids in `INSERT ... VALUES` statements, as today's write path sends them.
async fn page_b(tx: &Tx, page: &Page, render: &mut Duration) -> Result {
    let per = |columns: usize| (MAX_PARAMS - 1) / columns;
    let mut ids: Vec<i64> = Vec::with_capacity(page.heads.len());
    for chunk in page.heads.chunks(per(HEAD.len())) {
        let mut q = insert_of("bulk_head", &HEAD, chunk.to_vec())?;
        q.returning = vec![ident("id")?];
        let start = Instant::now();
        drop(insert(&q)?);
        *render += start.elapsed();
        for row in tx.insert(&q).await? {
            match row.as_slice() {
                [Some(Value::Int(id))] => ids.push(*id),
                _ => return Err("B: a head without its id".into()),
            }
        }
    }
    let mut columns = LINE.to_vec();
    columns.push("head");
    for (c, chunk) in page.lines.chunks(per(columns.len())).enumerate() {
        let first = c * per(columns.len());
        let rows: Vec<Row> = chunk
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let mut r = r.clone();
                r.push(Some(Value::Int(ids[(first + i) / 4])));
                r
            })
            .collect();
        let q = insert_of("bulk_line", &columns, rows)?;
        let start = Instant::now();
        drop(insert(&q)?);
        *render += start.elapsed();
        tx.insert(&q).await?;
    }
    Ok(())
}

async fn connect(url: &str) -> Result<Client> {
    let (c, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(c)
}

/// The server's execution and planning milliseconds of this database's statements since the last
/// reset.
async fn server_ms(owner: &Client) -> Result<f64> {
    let row = owner
        .query_one(
            "SELECT coalesce(sum(total_exec_time + total_plan_time), 0)::float8 FROM \
             pg_stat_statements WHERE dbid = (SELECT oid FROM pg_database WHERE datname = \
             current_database())",
            &[],
        )
        .await?;
    Ok(row.get(0))
}

async fn wal_lsn(owner: &Client) -> Result<i64> {
    let row = owner
        .query_one(
            "SELECT (pg_current_wal_insert_lsn() - '0/0'::pg_lsn)::int8",
            &[],
        )
        .await?;
    Ok(row.get(0))
}

async fn run(db: &Db, app: &Client, owner: &Client, variant: Variant, page: &Page) -> Result<Run> {
    owner
        .batch_execute(
            "TRUNCATE bulk_line, bulk_head RESTART IDENTITY; SELECT pg_stat_statements_reset(0, \
             (SELECT oid FROM pg_database WHERE datname = current_database()), 0);",
        )
        .await?;
    let bulk = page.bulk()?;
    let mut out = Run::default();
    let wal = wal_lsn(owner).await?;
    match variant {
        Variant::A => {
            let start = Instant::now();
            drop(bulk_insert(&bulk)?);
            out.render = start.elapsed();
            let start = Instant::now();
            let (done, counts) = zn_sql::meter::measure(async {
                let tx = db.begin(TenantId(1)).await?;
                tx.bulk_insert(&bulk).await?;
                tx.commit().await?;
                Ok::<(), Box<dyn Error + Send + Sync>>(())
            })
            .await;
            done?;
            out.wall = start.elapsed();
            out.statements = counts.statements;
            out.round_trips = counts.round_trips;
        }
        Variant::APrime => {
            let start = Instant::now();
            let st = bulk_insert(&bulk)?;
            let sql = a_prime(&st.sql)?;
            out.render = start.elapsed();
            let texts = zn_sql::param::texts(&st.params);
            let params = zn_sql::param::typed(&texts, &sql);
            let start = Instant::now();
            app.batch_execute("BEGIN; SELECT set_config('zn.tenant_id', '1', true);")
                .await?;
            app.query_typed(&sql, &params).await?;
            app.batch_execute("COMMIT").await?;
            out.wall = start.elapsed();
            out.statements = 4;
            out.round_trips = 3;
        }
        Variant::B => {
            let start = Instant::now();
            let mut render = Duration::ZERO;
            let (done, counts) = zn_sql::meter::measure(async {
                let tx = db.begin(TenantId(1)).await?;
                page_b(&tx, page, &mut render).await?;
                tx.commit().await?;
                Ok::<(), Box<dyn Error + Send + Sync>>(())
            })
            .await;
            done?;
            out.wall = start.elapsed().saturating_sub(render);
            out.render = render;
            out.statements = counts.statements;
            out.round_trips = counts.round_trips;
        }
    }
    out.wal = wal_lsn(owner).await? - wal;
    out.server_ms = server_ms(owner).await?;
    Ok(out)
}

fn median(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(f64::total_cmp);
    let mid = v[v.len() / 2];
    let spread = v[v.len() - 1] - v[0];
    (mid, spread)
}

async fn measure(db: &Db, app: &Client, owner: &Client, variant: Variant, page: &Page) -> Result {
    for _ in 0..WARM {
        run(db, app, owner, variant, page).await?;
    }
    let mut runs = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        runs.push(run(db, app, owner, variant, page).await?);
    }
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let (wall, spread) = median(runs.iter().map(|r| ms(r.wall)).collect());
    let (render, _) = median(runs.iter().map(|r| ms(r.render)).collect());
    let (server, _) = median(runs.iter().map(|r| r.server_ms).collect());
    #[allow(clippy::cast_precision_loss)]
    let (wal, _) = median(runs.iter().map(|r| r.wal as f64).collect());
    #[allow(clippy::cast_precision_loss)]
    let per_sec = page.rows() as f64 / (wall / 1e3);
    let first = runs.first().copied().unwrap_or_default();
    eprintln!(
        "{:<36} {:>7} {:>9.1} ms +-{:<7.1} {:>10.0} rows/s {:>3} st {:>3} rt {:>9.1} srv ms {:>12.0} WAL B {:>8.1} render ms",
        variant.label(),
        page.rows(),
        wall,
        spread,
        per_sec,
        first.statements,
        first.round_trips,
        server,
        wal,
        render
    );
    Ok(())
}

/// The money functions migrated into the database, as the server's start runs them.
async fn money_functions(t: &TestDb) -> Result {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let app = AppRole::new(ident(&app)?)?;
    for entry in zn_sql::money::framework_migrations(&app)? {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    Ok(())
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result {
    let t = TestDb::new(
        "bulk",
        &SETUP.replace("{policy}", zn_sql::TENANT_POLICY_EXPR),
    )
    .await?;
    money_functions(&t).await?;
    // The largest page (250,000 rows) runs past the lane's default statement bound; the page bound
    // is the caller's (DD5), so the measurement lifts it.
    let mut config = DbConfig::new(t.app_url());
    config.write.statement = Duration::from_secs(120);
    config.write.transaction = config.write.transaction.map(|_| Duration::from_secs(300));
    let db = Db::connect(&config).await?;
    let app = connect(t.app_url()).await?;
    let owner = connect(t.owner_url()).await?;
    eprintln!("{WARM} warm-ups, median of {RUNS}; rows are heads plus lines");
    // `bulk_measure [heads|tree] [n ...]`: one shape and some sizes only.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let shapes: Vec<bool> = match args.first().map(String::as_str) {
        Some("heads") => vec![false],
        Some("tree") => vec![true],
        _ => vec![false, true],
    };
    let sizes: Vec<usize> = args
        .iter()
        .skip(1)
        .map(|a| a.parse())
        .collect::<std::result::Result<_, _>>()?;
    let sizes = if sizes.is_empty() {
        SIZES.to_vec()
    } else {
        sizes
    };
    for with_lines in shapes {
        eprintln!(
            "-- {}",
            if with_lines {
                "1 head to 4 lines"
            } else {
                "heads only"
            }
        );
        for &n in &sizes {
            let page = Page::new(n, with_lines);
            for variant in [Variant::A, Variant::APrime, Variant::B] {
                if variant == Variant::APrime && with_lines {
                    continue;
                }
                measure(&db, &app, &owner, variant, &page)
                    .await
                    .map_err(|e| format!("{} at {} rows: {e}", variant.label(), page.rows()))?;
            }
        }
    }
    Ok(())
}
