//! Bulk jobs against Postgres as `zn_app` (docs/decisions.md 2.3 "Bulk jobs", #833 step 5a): pages
//! commit one by one inside one lease, a lost lease rolls the page back and stops the next one, a
//! spent slice and a long pause give the job back with the attempt not counted, a short pause holds
//! no transaction and no row lock, a wait keeps the page, a held tenant never runs one, a cut at
//! shutdown keeps every committed page, and a page costs one guard statement more than its own.
//! The hardening of #898: a failure after a committed page gives the attempt back, a stopping
//! worker gives the job back with the page's commit or between pages, a slice spent keeps a long
//! pause, no page starts that would not fit in the lease left, and admission is asked again before
//! every page.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::{T1, database, nothing, quick, row, runs, sample, write_run};
use zn_jobs::{
    Admit, BulkHandler, Config, Due, DuePage, DueTenant, Failure, Handlers, Job, MAX_BULK_RUN,
    MAX_LATER, MIN_BULK_RUN, MIN_LATER, NewJob, Outcome, Pace, Paging, RunAs, Step, Worker,
    enqueue,
};
use zn_sql::admin::Admin;
use zn_sql::query::TenantId;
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
    /// Takes this long, then goes on.
    Slow(Duration),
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
                Page::Slow(took) => {
                    tokio::time::sleep(took).await;
                    Ok(Step::More)
                }
            }
        })
    }
}

fn worker(db: &Db, pager: &Pager, pace: Pace, config: Config) -> common::Result<Worker> {
    admitted_worker(db, pager, pace, config, Arc::new(AtomicBool::new(false)))
}

/// [`worker`] whose admission check refuses tenant 1 while `held` is set.
fn admitted_worker(
    db: &Db,
    pager: &Pager,
    pace: Pace,
    config: Config,
    held: Arc<AtomicBool>,
) -> common::Result<Worker> {
    let handlers = Handlers::new()
        .with_bulk(KIND, pager.clone(), pace)
        .with_admission(move |_| {
            if held.load(Ordering::SeqCst) {
                Admit::FrameworkOnly
            } else {
                Admit::All
            }
        });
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

/// Fails unless job `id` is due exactly `wait` after its last page's transaction time. The page's
/// `job_run` row (`at`) and the release that gave the job back with its commit read the same
/// transaction's `now()`, so the check holds however late it runs.
async fn due_after_page(owner: &Admin, id: i64, wait: Duration) -> common::Result {
    let ms = wait.as_millis();
    owner
        .script(&format!(
            "DO $$ DECLARE d interval; BEGIN \
             SELECT run_at - (SELECT max(at) FROM job_run WHERE job = {id}) INTO d \
             FROM zn_job WHERE id = {id}; \
             IF d IS DISTINCT FROM interval '{ms} milliseconds' THEN \
             RAISE EXCEPTION 'job {id} is due % after its last page, not {ms} ms', d; END IF; END $$"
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
    assert_eq!(
        (state.as_str(), attempts),
        ("ready", 0),
        "the run committed pages first: the attempt is given back"
    );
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
    // Pages of at least 0.6 s in a slice of 1 s: a second page would pass it, so every page that
    // goes on ends the run.
    let slow = Page::Slow(Duration::from_millis(600));
    let pager = Pager::new(&[slow, slow, Page::Done], t.owner_url());
    let w = worker(
        t.db(),
        &pager,
        Pace::new(MIN_BULK_RUN, Duration::ZERO),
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
        due_after_page(&owner, id, MIN_LATER).await?;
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
        due_after_page(&owner, id, MIN_LATER).await?;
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
    due_after_page(&owner, id, Duration::from_secs(60)).await?;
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

// ── the hardening of the bulk runner | #898 ──

/// A job of [`KIND`] that is leased at most `max_attempts` times.
async fn add_tries(db: &Db, max_attempts: u32) -> common::Result<i64> {
    let tx = db.begin(T1).await?;
    let job = NewJob {
        max_attempts,
        ..NewJob::new(KIND, nothing(), RunAs::Framework)
    };
    let id = enqueue(&tx, &job).await?;
    tx.commit().await?;
    id.ok_or_else(|| "the key was taken".into())
}

/// Fails unless job `id` is due already on the database's clock.
async fn due_already(owner: &Admin, id: i64) -> common::Result {
    owner
        .script(&format!(
            "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM zn_job WHERE id = {id} \
             AND run_at <= now()) THEN RAISE EXCEPTION 'job {id} is not due yet'; END IF; END $$"
        ))
        .await
        .map_err(|e| format!("{e}").into())
}

/// Whether the worker was told to stop (its shutdown began).
fn stopping(w: &Worker) -> bool {
    format!("{w:?}").contains("stopping: true")
}

#[tokio::test]
async fn bulk_failure_before_any_page_spends_the_attempt() -> common::Result {
    let t = database().await?;
    let pager = Pager::new(&[Page::Retry], t.owner_url());
    let w = worker(t.db(), &pager, steady(), quick())?;
    let id = add_tries(t.db(), 1).await?;
    // Nothing committed: the failure spends the attempt, and the last one buries.
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Buried)]);
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("dead", 1));
    assert_eq!(error.as_deref(), Some("ZN-J703: page 1 failed"));
    Ok(())
}

#[tokio::test]
async fn bulk_failure_after_progress_retries_even_the_last_attempt() -> common::Result {
    let t = database().await?;
    let pager = Pager::new(&[Page::More, Page::Retry, Page::Done], t.owner_url());
    let w = worker(t.db(), &pager, steady(), quick())?;
    let id = add_tries(t.db(), 1).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Retried)]);
    assert_eq!(
        runs(t.db(), T1).await?,
        [id],
        "page 1 kept, page 2 rolled back"
    );
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!(
        (state.as_str(), attempts),
        ("ready", 0),
        "the attempt given back"
    );
    assert_eq!(error.as_deref(), Some("ZN-J703: page 2 failed"));
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Done)]);
    assert_eq!(runs(t.db(), T1).await?, [id, id]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_stopping_worker_gives_the_job_back_with_the_page_commit() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let script = [Page::More, Page::Gated, Page::More, Page::More, Page::Done];
    let pager = Pager::new(&script, t.owner_url());
    let mut config = quick();
    config.lease = Duration::from_secs(30);
    config.grace = Duration::from_secs(30);
    let w = worker(t.db(), &pager, steady(), config)?;
    let id = add(t.db()).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let watch = async {
        // Page 2 is in flight when the shutdown begins; it is let go only once the worker stops.
        pager.started.notified().await;
        let _ = stop.send(());
        for _ in 0..2000 {
            if stopping(&w) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        pager.gate.notify_one();
    };
    let serving = w.serve(&One, async {
        drop(stopped.await);
    });
    tokio::join!(watch, serving);
    assert!(stopping(&w));
    assert_eq!(pager.pages(), 2, "no page after the stop");
    assert_eq!(runs(t.db(), T1).await?, [id, id], "page 2 committed");
    assert_eq!(
        row(t.db(), T1, id).await?,
        ("ready".to_owned(), 0, None),
        "given back with its commit: no cut, no attempt spent"
    );
    due_already(&owner, id).await?;
    Ok(())
}

/// Where a test keeps its worker for [`stopper`] (taken out at the end: the worker's handlers hold
/// the check that holds it).
type Slot = Arc<std::sync::Mutex<Option<Worker>>>;

/// An admission check that admits every tenant and, on its `nth` call, first tells the worker in
/// `slot` to stop ([`Worker::stop_leasing`]): a stop that lands exactly where the test says, never
/// raced against a timer. A run asks it before each page (after the stopping flag, so a stop it
/// makes is seen from the next ask on) and again when a page goes on.
fn stopper(nth: usize, slot: Slot) -> impl Fn(TenantId) -> Admit + Send + Sync + 'static {
    let calls = AtomicUsize::new(0);
    move |_| {
        if calls.fetch_add(1, Ordering::SeqCst) + 1 == nth {
            let w = slot.lock().ok().and_then(|held| held.clone());
            if let Some(w) = w {
                w.stop_leasing();
            }
        }
        Admit::All
    }
}

/// A worker for `pager` whose admission check stops it on its `nth` call ([`stopper`]).
fn stopped_worker(
    db: &Db,
    pager: &Pager,
    pace: Pace,
    nth: usize,
) -> common::Result<(Worker, Slot)> {
    let slot: Slot = Arc::default();
    let handlers = Handlers::new()
        .with_bulk(KIND, pager.clone(), pace)
        .with_admission(stopper(nth, slot.clone()));
    let w = Worker::new(db.clone(), handlers, vec![], quick())?;
    if let Ok(mut held) = slot.lock() {
        *held = Some(w.clone());
    }
    Ok((w, slot))
}

#[tokio::test]
async fn bulk_stop_during_a_page_gives_the_job_back_in_its_own_commit() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let pager = Pager::new(&[Page::More, Page::More, Page::Done], t.owner_url());
    // Warm the statement caches with the same run once, then drop its job.
    let (warm, slot) = stopped_worker(t.db(), &pager, steady(), 1)?;
    let first = add(t.db()).await?;
    assert_eq!(warm.pass(T1).await?.outcomes, [(first, Outcome::Later)]);
    drop(slot.lock().map(|mut held| held.take()));
    owner
        .script(&format!("DELETE FROM zn_job WHERE id = {first}"))
        .await?;
    // The stop lands when page 1 is asked for, after the flag was read: page 1 runs, and its own
    // commit gives the job back, with no statement more than a page that goes on.
    let pager = Pager::new(&[Page::More, Page::More, Page::Done], t.owner_url());
    let (w, slot) = stopped_worker(t.db(), &pager, steady(), 1)?;
    let id = add(t.db()).await?;
    let (pass, sent) = measure(w.pass(T1)).await;
    drop(slot.lock().map(|mut held| held.take()));
    assert_eq!(pass?.outcomes, [(id, Outcome::Later)]);
    assert_eq!(pager.pages(), 1, "no page after the stop");
    Budget {
        statements: IDLE.statements + PER_PAGE.statements,
        round_trips: IDLE.round_trips + PER_PAGE.round_trips,
    }
    .check(
        "a visit whose one bulk page gives the job back at the stop",
        sent,
    )?;
    assert_eq!(row(t.db(), T1, id).await?, ("ready".to_owned(), 0, None));
    due_already(&owner, id).await?;
    Ok(())
}

/// The release that gives a job back between pages, in a transaction of its own sent as one wave
/// (`BEGIN` with the tenant, the release guarded by the lease token, `COMMIT`; `budget.rs`
/// `PER_FAILED_JOB` less the failed transaction).
const RELEASE_WRITE: Budget = Budget {
    statements: 4,
    round_trips: 1,
};

#[tokio::test]
async fn bulk_stop_during_a_pause_writes_no_page_more() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let pace = Pace::new(MAX_BULK_RUN, Duration::from_millis(50));
    // Warm the statement caches with the same run once, then drop its job.
    let pager = Pager::new(&[Page::More, Page::More, Page::Done], t.owner_url());
    let (warm, slot) = stopped_worker(t.db(), &pager, pace, 2)?;
    let first = add(t.db()).await?;
    assert_eq!(warm.pass(T1).await?.outcomes, [(first, Outcome::Later)]);
    drop(slot.lock().map(|mut held| held.take()));
    owner
        .script(&format!("DELETE FROM zn_job WHERE id = {first}"))
        .await?;
    owner.script("DELETE FROM job_run").await?;
    // The stop lands when page 1 goes on, after the flag was read: page 1 commits with the lease
    // check and pauses, and the run gives the job back before page 2, in the one write more.
    let pager = Pager::new(&[Page::More, Page::More, Page::Done], t.owner_url());
    let (w, slot) = stopped_worker(t.db(), &pager, pace, 2)?;
    let id = add(t.db()).await?;
    let (pass, sent) = measure(w.pass(T1)).await;
    drop(slot.lock().map(|mut held| held.take()));
    assert_eq!(pass?.outcomes, [(id, Outcome::Later)]);
    assert_eq!(pager.pages(), 1, "the pause ended in the stop");
    Budget {
        statements: IDLE.statements + PER_PAGE.statements + RELEASE_WRITE.statements,
        round_trips: IDLE.round_trips + PER_PAGE.round_trips + RELEASE_WRITE.round_trips,
    }
    .check(
        "a visit whose bulk run gives the job back in its pause at the stop",
        sent,
    )?;
    assert_eq!(runs(t.db(), T1).await?, [id]);
    assert_eq!(row(t.db(), T1, id).await?, ("ready".to_owned(), 0, None));
    due_already(&owner, id).await?;
    Ok(())
}

#[tokio::test]
async fn bulk_slice_spent_keeps_a_pause_longer_than_the_shortest_wait() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let pager = Pager::new(&[Page::More, Page::More], t.owner_url());
    let pause = Duration::from_secs(5);
    let w = worker(t.db(), &pager, Pace::new(MIN_BULK_RUN, pause), quick())?;
    let id = add(t.db()).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Later)]);
    assert_eq!(pager.pages(), 1);
    // The pause passes the slice: the job waits the pause, not the shortest wait.
    due_after_page(&owner, id, pause).await?;
    Ok(())
}

#[tokio::test]
async fn bulk_never_starts_a_page_that_would_pass_the_lease() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    // A lease of 3 s ends the run at 2.7 s; pages of at least 1 s: page 3 could not end in time.
    let slow = Page::Slow(Duration::from_secs(1));
    let pager = Pager::new(&[slow, slow, slow, Page::Done], t.owner_url());
    let mut config = quick();
    config.lease = Duration::from_secs(3);
    let w = worker(
        t.db(),
        &pager,
        Pace::new(MAX_BULK_RUN, Duration::ZERO),
        config,
    )?;
    let id = add(t.db()).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Later)]);
    assert_eq!(pager.pages(), 2, "page 3 never started");
    assert_eq!(runs(t.db(), T1).await?, [id, id]);
    // Given back with page 2's commit, not cut at the lease's end: no attempt spent, no `ZN-J705`,
    // due the shortest wait after page 2's transaction time.
    assert_eq!(row(t.db(), T1, id).await?, ("ready".to_owned(), 0, None));
    due_after_page(&owner, id, MIN_LATER).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_admission_is_asked_before_every_page() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let held = Arc::new(AtomicBool::new(false));
    let script = [Page::More, Page::Gated, Page::More, Page::Done];
    let pager = Pager::new(&script, t.owner_url());
    let w = admitted_worker(t.db(), &pager, steady(), quick(), held.clone())?;
    let id = add(t.db()).await?;
    let pass = tokio::spawn({
        let w = w.clone();
        async move { w.pass(T1).await }
    });
    // Held while page 2 runs: page 2 commits and gives the job back, page 3 waits for the release.
    pager.started.notified().await;
    held.store(true, Ordering::SeqCst);
    pager.gate.notify_one();
    assert_eq!(pass.await??.outcomes, [(id, Outcome::Later)]);
    assert_eq!(pager.pages(), 2);
    assert_eq!(runs(t.db(), T1).await?, [id, id]);
    assert_eq!(row(t.db(), T1, id).await?, ("ready".to_owned(), 0, None));
    due_after_page(&owner, id, MIN_LATER).await?;
    // Still held: given back before its first page, nothing written.
    due_now(&owner, id).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Later)]);
    assert_eq!(pager.pages(), 2, "no page while held");
    assert_eq!(row(t.db(), T1, id).await?, ("ready".to_owned(), 0, None));
    let series = format!("zn_job_bulk_yields_total{{kind=\"{KIND}\"}}");
    assert!((sample(&w, &series) - 2.0).abs() < f64::EPSILON, "{series}");
    // Released: it goes on where it stopped.
    held.store(false, Ordering::SeqCst);
    due_now(&owner, id).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Done)]);
    assert_eq!(pager.pages(), 4);
    assert_eq!(runs(t.db(), T1).await?, [id, id, id, id]);
    Ok(())
}

#[tokio::test]
async fn bulk_page_that_fails_again_where_it_resumes_spends_the_attempt() -> common::Result {
    let t = database().await?;
    // Page 2 fails after page 1 committed: the attempt is given back. The handler resumes at the
    // page that failed, which fails again before any progress: that run spends the attempt, so a
    // page that keeps failing is buried after `max_attempts` runs past the last progress.
    let pager = Pager::new(&[Page::More, Page::Retry, Page::Retry], t.owner_url());
    let w = worker(t.db(), &pager, steady(), quick())?;
    let id = add_tries(t.db(), 1).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Retried)]);
    assert_eq!(row(t.db(), T1, id).await?.1, 0, "the attempt given back");
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Buried)]);
    assert_eq!(pager.pages(), 3, "two runs: pages 1 and 2, then page 3");
    assert_eq!(runs(t.db(), T1).await?, [id], "only page 1 kept");
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("dead", 1));
    assert_eq!(error.as_deref(), Some("ZN-J703: page 3 failed"));
    Ok(())
}
