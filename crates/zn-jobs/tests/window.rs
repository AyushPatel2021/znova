//! The due listing's schedule half reads only the oldest `scan` due rows (docs/decisions.md 7.1), so
//! a row left overdue would hide every tenant behind it. Every visit moves its tenant's due rows past
//! now (2.3): rows of schedules this worker does not run are deferred, a failed tick defers its rows,
//! and a cron with no next firing is parked. Here more than `scan` stuck rows sit in front of a
//! later tenant, and the later tenant's schedule still fires.

mod common;

use std::time::{Duration, Instant};

use common::{Act, Recorder, T1, database, quick};
use zn_engine::cron::Cron;
use zn_jobs::{Admit, Due, DuePage, DueTenant, Handlers, NewJob, Resume, RunAs, Schedule, Worker};
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::query::TenantId;
use zn_sql::{Db, DbError, Ident, queue};

/// The window this test gives the listing: fewer rows than the stuck ones.
const SCAN: u32 = 5;
/// Tenants holding a stuck row each (more than `SCAN`).
const STUCK: i64 = 12;

/// The real cross-tenant listing with a small window; every tenant admitted.
struct Listing(Db);

impl Due for Listing {
    async fn due(&self, after: Resume, limit: u32) -> Result<DuePage, DbError> {
        let due = self.0.due_tenants(after, limit, SCAN).await?;
        Ok(DuePage {
            tenants: due
                .tenants
                .iter()
                .map(|d| DueTenant {
                    tenant: d.tenant,
                    admit: Admit::All,
                    ready: d.ready,
                    schedules: d.schedules,
                })
                .collect(),
            resume: due.resume,
        })
    }
}

fn nightly() -> Schedule {
    Schedule {
        name: "sales:nightly".into(),
        cron_text: "* * * * *".into(),
        cron: Cron::parse("* * * * *").unwrap_or_else(|e| panic!("{e}")),
        job: NewJob::new(
            "sales:nightly",
            serde_json::json!({}),
            RunAs::Role("sales:manager".into()),
        ),
    }
}

async fn state(db: &Db, tenant: TenantId, name: &str, cron: &str, at: i64) -> common::Result {
    let tx = db.begin(tenant).await?;
    let st = queue::ScheduleState {
        name: name.into(),
        cron: cron.into(),
        next_at: at,
        missed: false,
    };
    queue::set_schedules(&tx, &[st]).await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn more_stuck_rows_than_the_window_never_hide_a_later_tenant() -> common::Result {
    let t = database().await?;
    let across = AppRole::new(Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let app = AppRole::new(Ident::new("zn_app")?)?;
    for migration in zn_sql::across::framework_migrations(&app, &across)? {
        m.apply(&migration).await?;
    }
    m.unlock().await?;
    // Twelve tenants with a row of a schedule no worker here runs, the oldest rows of all.
    let old = 1_767_225_600 - 86_400; // 2025-12-31
    for tenant in 100..100 + STUCK {
        state(
            t.db(),
            TenantId(tenant),
            "gone:old",
            "* * * * *",
            old + tenant,
        )
        .await?;
    }
    // A later tenant whose schedule this worker runs, due behind them.
    state(t.db(), T1, "sales:nightly", "* * * * *", old + 10_000).await?;
    let recorder = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("sales:nightly", recorder.clone()),
        vec![nightly()],
        quick(),
    )?;
    let listing = Listing(t.db().clone());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    // Stop once the later tenant fired AND no row is overdue any more. Stopping at the first firing
    // raced the round: the later tenant (id 1) is visited before the last stuck ones of the same page
    // (ids 110, 111), and the stop came between their visits (CI, #54).
    let watch = async {
        let started = Instant::now();
        let mut clear = false;
        while started.elapsed() < Duration::from_secs(10) {
            if !recorder.started().is_empty() && !overdue(t.db()).await? {
                clear = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = stop.send(());
        Ok::<bool, Box<dyn std::error::Error>>(clear)
    };
    let serving = worker.serve(&listing, async {
        drop(stopped.await);
    });
    let (watched, ()) = tokio::join!(watch, serving);
    // The later tenant's schedule fired behind the stuck rows (once, or again if a minute boundary
    // passed: its cron is every minute), and every stuck row was moved past now.
    assert!(
        !recorder.started().is_empty(),
        "the later tenant's schedule fired behind {STUCK} stuck rows and a window of {SCAN}"
    );
    assert!(watched?, "rows left overdue after the later tenant fired");
    Ok(())
}

/// Whether any tenant still has a due schedule row (a window wide enough to see them all).
async fn overdue(db: &Db) -> common::Result<bool> {
    let due = db.due_tenants(Resume::default(), 100, 100).await?;
    Ok(due.tenants.iter().any(|d| d.schedules > 0))
}

/// The real listing that counts its polls.
struct Counted(Db, std::sync::atomic::AtomicU32);

impl Due for Counted {
    async fn due(&self, after: Resume, limit: u32) -> Result<DuePage, DbError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Listing(self.0.clone()).due(after, limit).await
    }
}

/// Rule 18 (nothing O(tenants) per request): among 1,000 tenants holding work that is not due yet,
/// one tenant's due job runs within two polls of the listing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn among_a_thousand_tenants_a_due_job_runs_within_two_polls() -> common::Result {
    let t = database().await?;
    let across = AppRole::new(Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let app = AppRole::new(Ident::new("zn_app")?)?;
    for migration in zn_sql::across::framework_migrations(&app, &across)? {
        m.apply(&migration).await?;
    }
    m.unlock().await?;
    zn_sql::admin::Admin::connect(t.owner_url())
        .await?
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
             SELECT g, 'work', '{}', 3, now() + interval '1 hour' \
             FROM generate_series(1001::int8, 2000::int8) AS g",
        )
        .await?;
    let tx = t.db().begin(T1).await?;
    zn_jobs::enqueue(
        &tx,
        &NewJob::new(
            "work",
            serde_json::json!({}),
            RunAs::Role("test:worker".into()),
        ),
    )
    .await?;
    tx.commit().await?;
    let recorder = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", recorder.clone()),
        vec![],
        quick(),
    )?;
    let listing = Counted(t.db().clone(), std::sync::atomic::AtomicU32::new(0));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let watch = async {
        let started = Instant::now();
        while recorder.started().is_empty() && started.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The polls the job took, read before the loop polls again.
        let polls = listing.1.load(std::sync::atomic::Ordering::SeqCst);
        let _ = stop.send(());
        polls
    };
    let serving = worker.serve(&listing, async {
        drop(stopped.await);
    });
    let (polls, ()) = tokio::join!(watch, serving);
    assert_eq!(recorder.started().len(), 1, "the due job ran");
    assert!(polls <= 2, "the due job took {polls} polls");
    Ok(())
}
