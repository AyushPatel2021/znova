//! Measures the read and write paths of the `Db` handle and the cost of a test clone.
//!
//! ```text
//! cargo run -p zn-sql --release --example measure -j 2
//! ```
//!
//! Reads: the one-statement scoped read (B) against the same read inside an explicit transaction (A:
//! `BEGIN` + `set_config`, `SELECT`, `COMMIT`). Writes: BEGIN + one insert + COMMIT. Sequential latency and
//! concurrent throughput, as `zn_app` with row-level security forced.

use std::error::Error;
use std::time::{Duration, Instant};

use tokio::task::JoinSet;
use zn_sql::admin::{Admin, CopyStrategy};
use zn_sql::query::{CmpOp, Col, Cond, Dir, Insert, OrderBy, Select, TableRef, TenantId, Value};
use zn_sql::{Db, DbConfig, Ident};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

const SETUP: &str = r"
CREATE TABLE bench_item (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  name text NOT NULL,
  amount numeric(14,2),
  PRIMARY KEY (tenant_id, id)
);
ALTER TABLE bench_item ENABLE ROW LEVEL SECURITY;
ALTER TABLE bench_item FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON bench_item USING ({policy}) WITH CHECK ({policy});
INSERT INTO bench_item (tenant_id, name, amount)
  SELECT 1 + g % 10, 'item ' || g, g / 7.0 FROM generate_series(1, 20000) g;
ANALYZE bench_item;
";

const SEQUENTIAL: u32 = 2000;
const TASKS: u32 = 32;
const PER_TASK: u32 = 200;

fn ident(s: &str) -> Result<Ident> {
    Ok(Ident::new(s)?)
}

fn page(tenant: i64) -> Result<Select> {
    let col = |c: &str| -> Result<Col> {
        Ok(Col {
            alias: ident("b")?,
            column: ident(c)?,
        })
    };
    Ok(Select {
        tenant: TenantId(tenant),
        from: TableRef {
            table: ident("bench_item")?,
            alias: ident("b")?,
        },
        columns: vec![col("id")?, col("name")?, col("amount")?],
        filter: Cond::Cmp {
            col: col("amount")?,
            op: CmpOp::Gt,
            value: Value::Decimal("10".into()),
        },
        order: vec![OrderBy {
            col: col("id")?,
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit: Some(20),
        offset: None,
    })
}

fn insert(tenant: i64, n: u32) -> Result<Insert> {
    Ok(Insert {
        tenant: TenantId(tenant),
        table: ident("bench_item")?,
        alias: ident("bench_item")?,
        columns: vec![ident("name")?, ident("amount")?],
        computed: Vec::new(),
        rows: vec![vec![
            Some(Value::Text(format!("new {n}"))),
            Some(Value::Decimal("1.25".into())),
        ]],
        returning: vec![ident("id")?],
        money: Vec::new(),
    })
}

async fn read_b(db: &Db, tenant: i64) -> Result {
    db.select(&page(tenant)?).await?;
    Ok(())
}

async fn read_a(db: &Db, tenant: i64) -> Result {
    let tx = db.begin(TenantId(tenant)).await?;
    tx.select(&page(tenant)?).await?;
    tx.commit().await?;
    Ok(())
}

async fn write(db: &Db, tenant: i64, n: u32) -> Result {
    let tx = db.begin(TenantId(tenant)).await?;
    tx.insert(&insert(tenant, n)?).await?;
    tx.commit().await?;
    Ok(())
}

fn report(label: &str, ops: u32, took: Duration) {
    let us = took.as_secs_f64() * 1e6 / f64::from(ops);
    let per_sec = f64::from(ops) / took.as_secs_f64();
    eprintln!("{label:<44} {us:>9.1} us/op {per_sec:>10.0} ops/s");
}

#[derive(Clone, Copy)]
enum Path {
    ReadB,
    ReadA,
    Write,
}

async fn op(db: &Db, path: Path, i: u32) -> Result {
    let tenant = 1 + i64::from(i % 10);
    match path {
        Path::ReadB => read_b(db, tenant).await,
        Path::ReadA => read_a(db, tenant).await,
        Path::Write => write(db, tenant, i).await,
    }
}

async fn sequential(db: &Db, path: Path, label: &str) -> Result {
    for i in 0..100 {
        op(db, path, i).await?;
    }
    let start = Instant::now();
    for i in 0..SEQUENTIAL {
        op(db, path, i).await?;
    }
    report(label, SEQUENTIAL, start.elapsed());
    Ok(())
}

async fn concurrent(db: &Db, path: Path, label: &str) -> Result {
    let start = Instant::now();
    let mut set = JoinSet::new();
    for t in 0..TASKS {
        let db = db.clone();
        set.spawn(async move {
            for i in 0..PER_TASK {
                op(&db, path, t * PER_TASK + i)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Ok::<(), String>(())
        });
    }
    while let Some(done) = set.join_next().await {
        done??;
    }
    report(label, TASKS * PER_TASK, start.elapsed());
    Ok(())
}

async fn clones(t: &TestDb, strategy: CopyStrategy, label: &str) -> Result {
    let admin = Admin::connect(&t.owner_url().replace(t.name(), "postgres")).await?;
    let source = ident(t.name())?;
    let n = 10;
    let mut took = Duration::ZERO;
    for i in 0..n {
        let name = ident(&format!("zn_t_bench_{}_{}", std::process::id(), 1000 + i))?;
        let start = Instant::now();
        admin
            .create_database(&name, Some((&source, strategy)))
            .await?;
        took += start.elapsed();
        admin.drop_database(&name).await?;
    }
    report(label, n, took);
    Ok(())
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result {
    let t = TestDb::new(
        "bench",
        &SETUP.replace("{policy}", zn_sql::TENANT_POLICY_EXPR),
    )
    .await?;
    let mut config = DbConfig::new(t.app_url());
    config.readers = 2;
    config.writers = 4;
    let db = Db::connect(&config).await?;
    eprintln!(
        "{SEQUENTIAL} sequential ops, {TASKS} tasks x {PER_TASK} concurrent; readers 2, writers 4"
    );
    let baseline = Admin::connect(t.app_url()).await?;
    let start = Instant::now();
    for _ in 0..SEQUENTIAL {
        baseline.script("SELECT 1").await?;
    }
    report(
        "baseline: one round trip (SELECT 1)",
        SEQUENTIAL,
        start.elapsed(),
    );
    drop(baseline);
    sequential(&db, Path::ReadB, "read B: one scoped statement, sequential").await?;
    sequential(&db, Path::ReadA, "read A: BEGIN/SELECT/COMMIT, sequential").await?;
    sequential(&db, Path::Write, "write: BEGIN/INSERT/COMMIT, sequential").await?;
    concurrent(&db, Path::ReadB, "read B: one scoped statement, concurrent").await?;
    concurrent(&db, Path::ReadA, "read A: BEGIN/SELECT/COMMIT, concurrent").await?;
    concurrent(&db, Path::Write, "write: BEGIN/INSERT/COMMIT, concurrent").await?;
    db.check_no_session_tenant().await?;
    drop(db);
    // Clones need a source nobody is connected to.
    Admin::connect(&t.owner_url().replace(t.name(), "postgres"))
        .await?
        .end_sessions(&ident(t.name())?)
        .await?;
    clones(&t, CopyStrategy::WalLog, "clone 20k-row database: WAL_LOG").await?;
    clones(
        &t,
        CopyStrategy::FileCopy,
        "clone 20k-row database: FILE_COPY",
    )
    .await?;
    Ok(())
}
