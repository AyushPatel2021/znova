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

/// Every committed run of a job: the effect that must happen exactly once per success, with its
/// transaction's time (`at`), which a release in the same transaction counts from.
pub const SETUP: &str = "CREATE TABLE job_run (id bigint GENERATED ALWAYS AS IDENTITY, \
     tenant_id bigint NOT NULL, job bigint NOT NULL, at timestamptz NOT NULL DEFAULT now(), \
     PRIMARY KEY (tenant_id, id))";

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
        relist_max: zn_jobs::RELIST_MAX,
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
        money: Vec::new(),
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
        money: Vec::new(),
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

// ── the real due listing, admission switched, for the barren skip's tests (#732) ──

/// Applies the cross-tenant listings (`zn_due_tenants`, owned by the across role) to `t`, as the
/// server's migrator does at start.
pub async fn across(t: &TestDb) -> Result {
    let across = AppRole::new(Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let app = AppRole::new(Ident::new("zn_app")?)?;
    for migration in zn_sql::across::framework_migrations(&app, &across)? {
        m.apply(&migration).await?;
    }
    m.unlock().await?;
    Ok(())
}

/// The real due listing (`zn_due_tenants`, its full window), every tenant under framework work only
/// while `held` is set (as the server answers for a held or suspended tenant, or for every tenant
/// while its admission view is stale), counting its listings.
pub struct Listing {
    db: Db,
    pub held: std::sync::atomic::AtomicBool,
    pub listings: AtomicUsize,
    /// Every tenant suspended on a fresh view (`Admit::Suspended`, #753), over `held`.
    pub suspend: std::sync::atomic::AtomicBool,
}

impl Listing {
    pub fn new(db: &Db, held: bool) -> Self {
        Self {
            db: db.clone(),
            held: std::sync::atomic::AtomicBool::new(held),
            listings: AtomicUsize::new(0),
            suspend: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl zn_jobs::Due for Listing {
    async fn due(
        &self,
        after: zn_jobs::Resume,
        limit: u32,
    ) -> std::result::Result<zn_jobs::DuePage, zn_sql::DbError> {
        self.listings.fetch_add(1, Ordering::SeqCst);
        let admit = if self.suspend.load(Ordering::SeqCst) {
            zn_jobs::Admit::Suspended
        } else if self.held.load(Ordering::SeqCst) {
            zn_jobs::Admit::FrameworkOnly
        } else {
            zn_jobs::Admit::All
        };
        let due = self
            .db
            .due_tenants(after, limit, zn_sql::across::MAX_DUE_SCAN)
            .await?;
        Ok(zn_jobs::DuePage {
            tenants: due
                .tenants
                .iter()
                .map(|d| zn_jobs::DueTenant {
                    tenant: d.tenant,
                    admit,
                    ready: d.ready,
                    schedules: d.schedules,
                })
                .collect(),
            resume: due.resume,
        })
    }
}

/// The value of the series `series` of `worker` (0 when absent).
pub fn sample(worker: &zn_jobs::Worker, series: &str) -> f64 {
    let mut out = String::new();
    zn_obs::text::render(worker.registry(), &[], &mut out);
    out.lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' '))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0)
}

/// Wakes the loop of `worker` until `listings` reaches `n`; a hang guard of 2,000 tries.
pub async fn rounds(worker: &zn_jobs::Worker, listings: &AtomicUsize, n: usize) -> Result {
    for _ in 0..2000 {
        if listings.load(Ordering::SeqCst) >= n {
            return Ok(());
        }
        worker.wake();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Err(format!("only {} listings of {n}", listings.load(Ordering::SeqCst)).into())
}

/// Wakes the loop of `worker` until job `id` of `tenant` is done; a hang guard of 2,000 tries.
pub async fn done(worker: &zn_jobs::Worker, db: &Db, tenant: TenantId, id: i64) -> Result {
    for _ in 0..2000 {
        if row(db, tenant, id).await?.0 == "done" {
            return Ok(());
        }
        worker.wake();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Err(format!("job {id} never ran: {:?}", row(db, tenant, id).await?).into())
}

/// Serves `due` with `worker`, counting what the loop's own task sends, while `drive` runs; then
/// stops.
pub async fn serve_while(
    worker: &zn_jobs::Worker,
    due: &impl zn_jobs::Due,
    drive: impl Future<Output = Result>,
) -> Result<zn_testkit::Counts> {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let driving = async {
        let driven = drive.await;
        let _ = stop.send(());
        driven
    };
    let serving = zn_testkit::measure(worker.serve(due, async {
        drop(stopped.await);
    }));
    let (driven, ((), sent)) = tokio::join!(driving, serving);
    driven.map(|()| sent)
}

/// Wakes the loop of `worker` until it skipped a barren tenant's visit `n` times in all; a hang
/// guard of 2,000 tries.
pub async fn skips(worker: &zn_jobs::Worker, n: f64) -> Result {
    let skipped = || sample(worker, "zn_jobs_visits_skipped_total");
    for _ in 0..2000 {
        if skipped() >= n {
            return Ok(());
        }
        worker.wake();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Err(format!("only {} skipped visits of {n}", skipped()).into())
}
