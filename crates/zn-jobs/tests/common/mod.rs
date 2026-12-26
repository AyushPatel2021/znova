//! Shared setup: a fresh database with the queue tables (applied as the owner, one op per script like
//! the server's runner) and a `job_run` table handlers write to, plus readers of a job's row as
//! `zn_app`.
#![allow(dead_code, reason = "each test file uses a different subset")]

use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use zn_jobs::{Config, Failure, Handler, Job, Running, framework_migrations};
use zn_sql::admin::Admin;
use zn_sql::ddl::AppRole;
use zn_sql::query::{CmpOp, Col, Cond, Insert, Select, TableRef, TenantId, Update, Value};
use zn_sql::{Db, Ident, Tx};
use zn_testkit::TestDb;

pub type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

pub const T1: TenantId = TenantId(1);
pub const T2: TenantId = TenantId(2);

/// Every committed run of a job: the effect that must happen exactly once per success.
pub const SETUP: &str = "CREATE TABLE job_run (id bigint GENERATED ALWAYS AS IDENTITY, \
     tenant_id bigint NOT NULL, job bigint NOT NULL, PRIMARY KEY (tenant_id, id))";

pub async fn database() -> Result<TestDb> {
    let t = TestDb::new("jobs", SETUP).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let role = AppRole::new(Ident::new("zn_app")?)?;
    for migration in framework_migrations(&role)? {
        for op in &migration.ops {
            owner.script(&op.unit()).await?;
        }
    }
    // `zn_guard`, which a job's completion calls to fail its transaction on a lost lease (the
    // server applies it at start, `sql-0002-guard`).
    for migration in zn_sql::wave::framework_migrations(&role)? {
        for op in &migration.ops {
            owner.script(&op.unit()).await?;
        }
    }
    Ok(t)
}

/// No waiting between retries, short leases.
pub fn quick() -> Config {
    Config {
        poll: Duration::from_millis(50),
        per_tenant: None,
        lease: Duration::from_secs(2),
        first_retry: Duration::ZERO,
        max_retry: Duration::ZERO,
        grace: Duration::from_secs(5),
        visit: Duration::from_secs(5),
        spread: Duration::ZERO,
        due_scan_max: zn_sql::across::MAX_DUE_SCAN,
        due_page: zn_jobs::DUE_PAGE,
        effects: zn_jobs::DEFAULT_EFFECTS,
        effects_per_tenant: None,
        metric_kinds: zn_jobs::DEFAULT_METRIC_KINDS,
        bury_page: zn_jobs::BURY_PAGE,
        sweep: zn_jobs::SweepConfig::default(),
        unhandled_grace: zn_jobs::UNHANDLED_GRACE,
        barren_max: zn_jobs::BARREN_SKIP,
    }
}

fn ident(name: &str) -> Ident {
    Ident::new(name).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn col(name: &str) -> Col {
    Col {
        alias: ident("j"),
        column: ident(name),
    }
}

/// `state`, `attempts` and `last_error` of job `id`, read as `zn_app`.
pub async fn row(db: &Db, tenant: TenantId, id: i64) -> Result<(String, i64, Option<String>)> {
    let rows = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: ident("zn_job"),
                alias: ident("j"),
            },
            columns: vec![col("state"), col("attempts"), col("last_error")],
            filter: Cond::Cmp {
                col: col("id"),
                op: CmpOp::Eq,
                value: Value::Int(id),
            },
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    match rows.first().map(Vec::as_slice) {
        Some([Some(Value::Text(s)), Some(Value::Int(a)), e]) => Ok((
            s.clone(),
            *a,
            match e {
                Some(Value::Text(t)) => Some(t.clone()),
                _ => None,
            },
        )),
        other => Err(format!("job {id}: {other:?}").into()),
    }
}

/// The job ids of every committed run in `tenant`, sorted.
pub async fn runs(db: &Db, tenant: TenantId) -> Result<Vec<i64>> {
    let rows = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: ident("job_run"),
                alias: ident("j"),
            },
            columns: vec![col("job")],
            filter: Cond::True,
            order: vec![],
            limit: Some(10_000),
            offset: None,
        })
        .await?;
    let mut ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

/// What a test handler does on each run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// Writes its run and succeeds.
    Succeed,
    /// Writes its run, then fails worth a retry.
    Retry,
    /// Fails for good.
    Never,
    /// Writes its run, waits this long, then succeeds.
    Slow(Duration),
    /// Writes its run, then panics.
    Panic,
    /// Updates `job_run` row 1, waiting for as long as another transaction holds it.
    Locked,
    /// Writes its run, then asks to wait this long (`Failure::Later`, #703).
    Later(Duration),
}

/// A handler that records every run it starts and writes a `job_run` row in the job's transaction.
#[derive(Debug, Clone)]
pub struct Recorder {
    pub act: Act,
    pub started: Arc<Mutex<Vec<i64>>>,
}

impl Recorder {
    pub fn new(act: Act) -> Self {
        Self {
            act,
            started: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn started(&self) -> Vec<i64> {
        let mut v = self
            .started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        v.sort_unstable();
        v
    }
}

pub async fn write_run(tx: &Tx, job: &Job) -> std::result::Result<(), Failure> {
    tx.insert(&Insert {
        tenant: job.tenant,
        table: ident("job_run"),
        alias: ident("job_run"),
        columns: vec![ident("job")],
        computed: Vec::new(),
        rows: vec![vec![Some(Value::Int(job.id))]],
        returning: vec![],
    })
    .await?;
    Ok(())
}

impl Handler for Recorder {
    fn run<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Running<'a> {
        Box::pin(async move {
            self.started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(job.id);
            match self.act {
                Act::Never => return Err(Failure::Never(format!("job {} cannot run", job.id))),
                Act::Succeed => write_run(tx, job).await?,
                Act::Retry => {
                    write_run(tx, job).await?;
                    return Err(Failure::Retry(format!("attempt {} failed", job.attempt)));
                }
                Act::Slow(d) => {
                    write_run(tx, job).await?;
                    tokio::time::sleep(d).await;
                }
                Act::Panic => {
                    write_run(tx, job).await?;
                    panic!("job {} panicked", job.id);
                }
                Act::Locked => {
                    touch_first_run(tx, job.tenant, job.id).await?;
                }
                Act::Later(wait) => {
                    write_run(tx, job).await?;
                    return Err(Failure::Later(wait));
                }
            }
            Ok(())
        })
    }
}

/// An empty payload.
pub fn nothing() -> serde_json::Value {
    json!({})
}

/// Points `job_run` row 1 at `job`: waits while another transaction holds that row.
pub async fn touch_first_run(
    tx: &Tx,
    tenant: TenantId,
    job: i64,
) -> std::result::Result<(), zn_sql::DbError> {
    tx.update(&Update {
        tenant,
        from: TableRef {
            table: ident("job_run"),
            alias: ident("j"),
        },
        columns: vec![ident("job")],
        computed: Vec::new(),
        rows: vec![(1, vec![Some(Value::Int(job))])],
        filter: Cond::True,
        old: Vec::new(),
    })
    .await?;
    Ok(())
}

/// A handler that counts how many of its runs are under way at once, each holding for `hold`, how
/// many started and how many held to the end (a run stopped mid-way never counts in `held`).
#[derive(Debug, Clone)]
pub struct Gauge {
    pub hold: Duration,
    pub running: Arc<AtomicUsize>,
    pub most: Arc<AtomicUsize>,
    pub starts: Arc<AtomicUsize>,
    pub held: Arc<AtomicUsize>,
}

/// Counts a run down when it ends, also when it is stopped mid-way.
struct RunGuard(Arc<AtomicUsize>);

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gauge {
    pub fn new(hold: Duration) -> Self {
        Self {
            hold,
            running: Arc::new(AtomicUsize::new(0)),
            most: Arc::new(AtomicUsize::new(0)),
            starts: Arc::new(AtomicUsize::new(0)),
            held: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl Handler for Gauge {
    fn run<'a>(&'a self, _job: &'a Job, _tx: &'a Tx) -> Running<'a> {
        Box::pin(async move {
            self.starts.fetch_add(1, Ordering::SeqCst);
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            let _guard = RunGuard(self.running.clone());
            self.most.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(self.hold).await;
            self.held.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

pub mod effect;

// ── a queue with the audit log | requeue of a dead job (#660) ──

/// A database as [`database`] makes it, plus the tenant tables with tenants 1 and 2 and the audit
/// log (its writer role made for this database and dropped after `test`, also when it fails), so an
/// action that appends a record runs.
pub async fn with_audit(test: impl AsyncFnOnce(&TestDb) -> Result) -> Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let audit = format!("{}_au", t.name());
    owner
        .script(&format!(
            "CREATE ROLE \"{audit}\" NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE"
        ))
        .await?;
    let ran = async {
        let app = AppRole::new(Ident::new("zn_app")?)?;
        for op in zn_sql::control::tenant_tables(None)? {
            owner.script(&op.unit()).await?;
        }
        owner
            .script("INSERT INTO zn_tenant (name) VALUES ('one'), ('two')")
            .await?;
        let role = AppRole::new(Ident::new(&audit)?)?;
        let now = zn_sql::partition::Month::now();
        for migration in zn_sql::audit::framework_migrations(&app, &role, now)? {
            for op in &migration.ops {
                owner.script(&op.unit()).await?;
            }
        }
        test(&t).await
    }
    .await;
    let dropped = owner
        .script(&format!("DROP OWNED BY \"{audit}\"; DROP ROLE \"{audit}\""))
        .await;
    ran?;
    Ok(dropped?)
}
