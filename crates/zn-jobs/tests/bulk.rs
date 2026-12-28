//! Bulk jobs against Postgres as `zn_app` (docs/decisions.md 2.3 "Bulk jobs", #833 step 5a): pages
//! commit one by one inside one lease, a lost lease rolls the page back and stops the next one, a
//! spent slice and a long pause give the job back with the attempt not counted, a short pause holds
//! no transaction and no row lock, a wait keeps the page, a held tenant never runs one, a cut at
//! shutdown keeps every committed page, and a page costs one guard statement more than its own.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{T1, database, nothing, quick, row, runs, sample, write_run};
use zn_jobs::{
    Admit, BulkHandler, Config, Due, DuePage, DueTenant, Failure, Handlers, Job, MAX_LATER,
    MIN_LATER, NewJob, Outcome, Pace, Paging, RunAs, Step, Worker, enqueue,
};
use zn_sql::admin::Admin;
use zn_sql::{Db, DbError, Tx};
use zn_testkit::{Budget, measure};

const KIND: &str = "zn.test.bulk";

/// What one page does after writing its `job_run` row.
#[derive(Debug, Clone, Copy)]
enum Page {
    More,
    Wait(Duration),
    Done,
    /// Fails worth a retry.
    Retry,
    /// Takes the job's lease away (another worker's lease), then goes on.
    Steal,
    /// Waits 30 s: cut at shutdown or at the lease's end.
    Hang,
    /// Says it started (after its write), then waits until the test opens the gate.
    Gated,
}

/// A bulk handler that plays `script`, one entry per page (`Done` past its end), counting pages.
#[derive(Clone)]
struct Pager {
    script: Arc<Vec<Page>>,
    pages: Arc<AtomicUsize>,
    owner: String,
    /// Told when a [`Page::Gated`] page started.
    started: Arc<tokio::sync::Notify>,
    /// Opened by the test to let a [`Page::Gated`] page go on.
    gate: Arc<tokio::sync::Notify>,
}

impl Pager {
    fn new(script: &[Page], owner: &str) -> Self {
        Self {
            script: Arc::new(script.to_vec()),
            pages: Arc::new(AtomicUsize::new(0)),
            owner: owner.to_owned(),
            started: Arc::new(tokio::sync::Notify::new()),
            gate: Arc::new(tokio::sync::Notify::new()),
        }
    }

    fn pages(&self) -> usize {
        self.pages.load(Ordering::SeqCst)
    }
}

impl BulkHandler for Pager {
    fn page<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Paging<'a> {
        Box::pin(async move {
            let n = self.pages.fetch_add(1, Ordering::SeqCst);
            write_run(tx, job).await?;
            match self.script.get(n).copied().unwrap_or(Page::Done) {
                Page::More => Ok(Step::More),
                Page::Wait(wait) => Ok(Step::Wait(wait)),
                Page::Done => Ok(Step::Done),
                Page::Retry => Err(Failure::Retry(format!("page {} failed", n + 1))),
                Page::Steal => {
                    let owner = Admin::connect(&self.owner).await?;
                    owner
                        .script(&format!(
                            "UPDATE zn_job SET lease_token = 'stolen' WHERE id = {}",
                            job.id
                        ))
                        .await?;
                    Ok(Step::More)
                }
                Page::Hang => {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok(Step::More)
                }
                Page::Gated => {
                    self.started.notify_one();
                    self.gate.notified().await;
                    Ok(Step::More)
                }
            }
        })
    }
}

fn worker(db: &Db, pager: &Pager, pace: Pace, config: Config) -> common::Result<Worker> {
    let handlers = Handlers::new().with_bulk(KIND, pager.clone(), pace);
    Ok(Worker::new(db.clone(), handlers, vec![], config)?)
}

/// A slice of 30 s with no pause.
fn steady() -> Pace {
    Pace::new(Duration::from_secs(30), Duration::ZERO)
}

async fn add(db: &Db) -> common::Result<i64> {
    let tx = db.begin(T1).await?;
    let id = enqueue(&tx, &NewJob::new(KIND, nothing(), RunAs::Framework)).await?;
    tx.commit().await?;
    id.ok_or_else(|| "the key was taken".into())
}

/// Job `id` is due now again (a yield or a pause leaves it due a second later).
async fn due_now(owner: &Admin, id: i64) -> common::Result {
    owner
        .script(&format!("UPDATE zn_job SET run_at = now() WHERE id = {id}"))
        .await?;
    Ok(())
}

/// Fails unless job `id` is due after `low` and at most `high` seconds from the database's now.
async fn due_within(owner: &Admin, id: i64, low: u32, high: u32) -> common::Result {
    owner
        .script(&format!(
            "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM zn_job WHERE id = {id} \
             AND run_at > now() + interval '{low} seconds' \
             AND run_at <= now() + interval '{high} seconds') \
             THEN RAISE EXCEPTION 'job {id} is not due within {low} to {high} s'; END IF; END $$"
        ))
        .await
        .map_err(|e| format!("{e}").into())
}

#[tokio::test]
async fn bulk_pages_commit_one_by_one() -> common::Result {
    let t = database().await?;
    let pager = Pager::new(&[Page::More, Page::More, Page::Retry], t.owner_url());
    let w = worker(t.db(), &pager, steady(), quick())?;
    let id = add(t.db()).await?;
    let pass = w.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Retried)]);
    assert_eq!(pager.pages(), 3);
    assert_eq!(
        runs(t.db(), T1).await?,
        [id, id],
        "pages 1 and 2 committed, page 3 rolled back"
    );
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("ready", 1));
    assert_eq!(error.as_deref(), Some("ZN-J703: page 3 failed"));
    Ok(())
}

#[tokio::test]
async fn bulk_done_completes_with_its_last_page() -> common::Result {
    let t = database().await?;
    let pager = Pager::new(&[Page::More, Page::More, Page::Done], t.owner_url());
    let w = worker(t.db(), &pager, steady(), quick())?;
    let id = add(t.db()).await?;
    let pass = w.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Done)]);
    assert_eq!(pager.pages(), 3, "one lease ran every page");
    assert_eq!(runs(t.db(), T1).await?, [id, id, id]);
    assert_eq!(row(t.db(), T1, id).await?, ("done".to_owned(), 1, None));
    let series = format!("zn_job_bulk_pages_total{{kind=\"{KIND}\"}}");
    assert!((sample(&w, &series) - 3.0).abs() < f64::EPSILON, "{series}");
    Ok(())
}

#[tokio::test]
async fn bulk_yields_after_its_slice_and_gives_the_attempt_back() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let pager = Pager::new(&[Page::More, Page::More, Page::Done], t.owner_url());
    // A slice spent at once: every page that goes on ends the run.
    let w = worker(
        t.db(),
        &pager,
        Pace::new(Duration::ZERO, Duration::ZERO),
        quick(),
    )?;
    let id = add(t.db()).await?;
    for page in 1..=2 {
        let pass = w.pass(T1).await?;
        assert_eq!(pass.outcomes, [(id, Outcome::Later)], "page {page}");
        assert_eq!(pager.pages(), page, "one page per slice");
        let (state, attempts, _) = row(t.db(), T1, id).await?;
        assert_eq!(
            (state.as_str(), attempts),
            ("ready", 0),
            "the yield gave back the attempt of page {page}"
        );
        due_within(&owner, id, 0, 1).await?;
        assert!(
            w.pass(T1).await?.outcomes.is_empty(),
            "not due before its wait"
        );
        due_now(&owner, id).await?;
    }
    let series = format!("zn_job_bulk_yields_total{{kind=\"{KIND}\"}}");
    assert!((sample(&w, &series) - 2.0).abs() < f64::EPSILON, "{series}");
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Done)]);
    assert_eq!(row(t.db(), T1, id).await?, ("done".to_owned(), 1, None));
    assert_eq!(runs(t.db(), T1).await?, [id, id, id]);
    Ok(())
}

#[tokio::test]
async fn bulk_pause_of_a_second_releases_the_slot() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let pager = Pager::new(&[Page::More, Page::More, Page::More], t.owner_url());
    let mut config = quick();
    config.per_tenant = Some(1);
    let w = worker(
        t.db(),
        &pager,
        Pace::new(Duration::from_secs(30), MIN_LATER),
        config,
    )?;
    let first = add(t.db()).await?;
    let second = add(t.db()).await?;
    // One slot: the first job's pause gives it back, so the next pass runs the second job.
    assert_eq!(w.pass(T1).await?.outcomes, [(first, Outcome::Later)]);
    assert_eq!(w.slots().in_use, 0);
    assert_eq!(w.pass(T1).await?.outcomes, [(second, Outcome::Later)]);
    assert_eq!(pager.pages(), 2, "one page each, then the pause");
    for id in [first, second] {
        let (state, attempts, _) = row(t.db(), T1, id).await?;
        assert_eq!((state.as_str(), attempts), ("ready", 0), "job {id}");
        due_within(&owner, id, 0, 1).await?;
    }
    assert!(w.pass(T1).await?.outcomes.is_empty(), "both still pausing");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_short_pause_holds_no_transaction_and_no_row_lock() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let pager = Pager::new(&[Page::More, Page::Gated, Page::Done], t.owner_url());
    let mut config = quick();
    config.lease = Duration::from_secs(10);
    let w = worker(
        t.db(),
        &pager,
        Pace::new(Duration::from_secs(30), Duration::from_millis(50)),
        config,
    )?;
    let id = add(t.db()).await?;
    let pass = tokio::spawn({
        let w = w.clone();
        async move { w.pass(T1).await }
    });
    // Page 2 wrote its row and waits: page 1 committed and paused before it, holding nothing it
    // still holds now. Nothing here depends on how long the pause lasts.
    pager.started.notified().await;
    assert_eq!(
        runs(t.db(), T1).await?,
        [id],
        "page 1 committed, page 2 not yet"
    );
    owner.script(ONE_OPEN_TRANSACTION).await?;
    owner
        .script(&format!(
            "SELECT 1 FROM zn_job WHERE id = {id} FOR UPDATE NOWAIT"
        ))
        .await?;
    assert_eq!(w.slots().in_use, 1, "one writer slot for the run");
    pager.gate.notify_one();
    assert_eq!(pass.await??.outcomes, [(id, Outcome::Done)]);
    assert_eq!(pager.pages(), 3);
    assert_eq!(runs(t.db(), T1).await?, [id, id, id]);
    Ok(())
}

/// Fails unless exactly one session of the application role in this database is in a transaction:
/// the page in flight (idle in it while it waits), never the one before it.
const ONE_OPEN_TRANSACTION: &str = "DO $$ BEGIN IF (SELECT count(*) FROM pg_stat_activity \
     WHERE datname = current_database() AND usename <> current_user \
     AND state LIKE 'idle in transaction%') <> 1 \
     THEN RAISE EXCEPTION 'not one transaction open'; END IF; END $$";

#[tokio::test]
async fn bulk_wait_keeps_the_page_and_releases_later() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let pager = Pager::new(&[Page::Wait(Duration::from_secs(60))], t.owner_url());
    let w = worker(t.db(), &pager, steady(), quick())?;
    let id = add(t.db()).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Later)]);
    assert_eq!(runs(t.db(), T1).await?, [id], "the page that waits is kept");
    let (state, attempts, _) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("ready", 0));
    // The wait counts from the page's own transaction time, on the database's clock.
    due_within(&owner, id, 30, 60).await?;
    Ok(())
}

#[tokio::test]
async fn bulk_wait_past_the_longest_rolls_back_and_buries() -> common::Result {
    let t = database().await?;
    let wait = MAX_LATER + Duration::from_secs(1);
    let pager = Pager::new(&[Page::Wait(wait)], t.owner_url());
    let w = worker(t.db(), &pager, steady(), quick())?;
    let id = add(t.db()).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Buried)]);
    assert!(runs(t.db(), T1).await?.is_empty(), "the page rolled back");
    let (state, _, error) = row(t.db(), T1, id).await?;
    assert_eq!(state, "dead");
    let error = error.unwrap_or_default();
    assert!(error.starts_with("ZN-J713"), "{error}");
    Ok(())
}

#[tokio::test]
async fn bulk_lost_lease_rolls_back_the_page() -> common::Result {
    let t = database().await?;
    let pager = Pager::new(&[Page::More, Page::Steal, Page::More], t.owner_url());
    let w = worker(t.db(), &pager, steady(), quick())?;
    let id = add(t.db()).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::LeaseLost)]);
    assert_eq!(pager.pages(), 2, "no page after the lost lease");
    assert_eq!(runs(t.db(), T1).await?, [id], "page 2 rolled back");
    let (state, attempts, _) = row(t.db(), T1, id).await?;
    assert_eq!(
        (state.as_str(), attempts),
        ("running", 1),
        "left to the lease's holder"
    );
    Ok(())
}

#[tokio::test]
async fn bulk_kind_is_never_leased_for_a_held_tenant() -> common::Result {
    let t = database().await?;
    let pager = Pager::new(&[Page::Done], t.owner_url());
    let w = worker(t.db(), &pager, steady(), quick())?;
    let id = add(t.db()).await?;
    assert!(
        w.pass_admitted(T1, Admit::FrameworkOnly)
            .await?
            .outcomes
            .is_empty(),
        "framework work only: the bulk kind is tenant work"
    );
    assert_eq!(pager.pages(), 0);
    assert_eq!(row(t.db(), T1, id).await?.0, "ready");
    // Admitted again, it runs.
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Done)]);
    Ok(())
}

/// Lists tenant 1 with work, every time.
struct One;

impl Due for One {
    fn due(
        &self,
        _after: zn_jobs::Resume,
        _limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        std::future::ready(Ok(DuePage {
            tenants: vec![DueTenant {
                tenant: T1,
                admit: Admit::All,
                ready: 1,
                schedules: 0,
            }],
            resume: zn_jobs::Resume::default(),
        }))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_cut_at_shutdown_keeps_committed_pages() -> common::Result {
    let t = database().await?;
    let pager = Pager::new(&[Page::More, Page::More, Page::Hang], t.owner_url());
    let mut config = quick();
    config.lease = Duration::from_secs(30);
    config.grace = Duration::from_millis(100);
    let w = worker(t.db(), &pager, steady(), config)?;
    let id = add(t.db()).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let watch = async {
        for _ in 0..2000 {
            if pager.pages() == 3 {
                break;
            }
            w.wake();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _ = stop.send(());
    };
    let serving = w.serve(&One, async {
        drop(stopped.await);
    });
    tokio::join!(watch, serving);
    assert_eq!(pager.pages(), 3, "page 3 was in flight at the stop");
    assert_eq!(
        runs(t.db(), T1).await?,
        [id, id],
        "the pages before the cut stay"
    );
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("ready", 0));
    let error = error.unwrap_or_default();
    assert!(error.starts_with("ZN-J705: "), "{error}");
    Ok(())
}

/// A visit with nothing to run (`budget.rs` `IDLE`): 9 statements in 4 round trips.
const IDLE: Budget = Budget {
    statements: 9,
    round_trips: 4,
};

/// What a page adds, as one plain job (`budget.rs` `PER_JOB`): BEGIN with the tenant and the
/// opening, the handler's write, the guard (the lease check, or the completion of the last page)
/// with COMMIT in one round trip.
const PER_PAGE: Budget = Budget {
    statements: 5,
    round_trips: 3,
};

#[tokio::test]
async fn bulk_page_costs_one_guard_statement() -> common::Result {
    let t = database().await?;
    let pager = Pager::new(
        &[Page::More, Page::Done, Page::More, Page::More, Page::Done],
        t.owner_url(),
    );
    let w = worker(t.db(), &pager, steady(), quick())?;
    // Warm the statement caches with a job of two pages.
    add(t.db()).await?;
    w.pass(T1).await?;
    add(t.db()).await?;
    let (pass, sent) = measure(w.pass(T1)).await;
    assert_eq!(pass?.outcomes.len(), 1);
    assert_eq!(pager.pages(), 5);
    Budget {
        statements: IDLE.statements + 3 * PER_PAGE.statements,
        round_trips: IDLE.round_trips + 3 * PER_PAGE.round_trips,
    }
    .check("a visit with one bulk job of three pages", sent)?;
    Ok(())
}
