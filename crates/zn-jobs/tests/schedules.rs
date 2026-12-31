//! The cron tick against Postgres as `zn_app` (docs/decisions.md 2.3): a new schedule waits for its
//! next firing, a due one enqueues its job once per firing, one tick runs per tenant at a time, a
//! changed cron is recomputed, a firing is skipped while its kind still has a job pending, a failing
//! tick never holds back due jobs, a suspended tenant gets framework work only, and the worker's serve
//! loop runs what the tick enqueued and lets running jobs finish within the grace at shutdown.

mod common;

use std::time::Duration;

use common::{Act, Recorder, T1, T2, database, nothing, quick, row, sample};
use zn_engine::cron::Cron;
use zn_jobs::{
    Admit, Due, DuePage, DueTenant, Handlers, NewJob, Outcome, RunAs, Schedule, Tenants, Worker,
    firing_key, tick,
};
use zn_sql::admin::Admin;
use zn_sql::query::TenantId;
use zn_sql::{DbError, queue};

fn every(cron: &str) -> Schedule {
    Schedule {
        name: "sales:nightly".into(),
        cron_text: cron.into(),
        cron: Cron::parse(cron).unwrap_or_else(|e| panic!("{e}")),
        job: NewJob::new(
            "sales:nightly",
            serde_json::json!({"schedule": "sales:nightly"}),
            RunAs::Role("sales:manager".into()),
        ),
    }
}

/// Sets the tenant's schedule state to a fixed past firing (`minutes` before 2026), as the owner.
async fn overdue(owner: &Admin, tenant: TenantId, minutes: u32) -> common::Result {
    owner
        .script(&format!(
            "UPDATE zn_job_schedule SET next_at = timestamptz '2026-01-01 00:00:00+00' - interval '{minutes} minutes' \
             WHERE tenant_id = {}",
            tenant.0
        ))
        .await?;
    Ok(())
}

async fn state(db: &zn_sql::Db, tenant: TenantId) -> common::Result<Vec<queue::ScheduleState>> {
    let tx = db.begin(tenant).await?;
    let states = queue::schedules(&tx).await?;
    tx.rollback().await?;
    Ok(states)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tick_fires_each_due_schedule_once() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let schedules = [every("* * * * *")];
    let first = tick(t.db(), T1, &schedules).await?;
    assert!(
        first.ran && first.enqueued.is_empty(),
        "a new schedule never fires for the past"
    );
    let states = state(t.db(), T1).await?;
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].cron, "* * * * *");
    // Five minutes late (no worker ran): it fires once, not five times.
    overdue(&owner, T1, 5).await?;
    let due = tick(t.db(), T1, &schedules).await?;
    assert_eq!(due.enqueued.len(), 1);
    let id = due.enqueued[0];
    let (st, attempts, _) = row(t.db(), T1, id).await?;
    assert_eq!((st.as_str(), attempts), ("ready", 0));
    assert!(
        tick(t.db(), T1, &schedules).await?.enqueued.is_empty(),
        "next firing is ahead"
    );
    // The same firing again (a tick whose commit raced another): the key keeps it to one job.
    overdue(&owner, T1, 5).await?;
    assert_eq!(tick(t.db(), T1, &schedules).await?.enqueued.len(), 0);
    // Another tenant has its own state and jobs.
    assert_eq!(state(t.db(), T2).await?.len(), 0);
    assert_eq!(firing_key("sales:nightly", 120), "schedule:sales:nightly:2");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn one_tick_runs_per_tenant_and_a_changed_cron_is_recomputed() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let schedules = [every("* * * * *")];
    let holder = t.db().begin(T1).await?;
    assert!(queue::try_tick(&holder).await?.is_some());
    let busy = tick(t.db(), T1, &schedules).await?;
    assert!(!busy.ran, "another tick holds the tenant's lock");
    assert!(
        tick(t.db(), T2, &schedules).await?.ran,
        "other tenants tick meanwhile"
    );
    holder.rollback().await?;
    assert!(tick(t.db(), T1, &schedules).await?.ran);
    // An upgrade changes the cron while a firing is overdue: recomputed, not fired.
    overdue(&owner, T1, 5).await?;
    let changed = [every("0 3 * * *")];
    assert_eq!(tick(t.db(), T1, &changed).await?.enqueued.len(), 0);
    let states = state(t.db(), T1).await?;
    assert_eq!(states[0].cron, "0 3 * * *");
    assert_eq!(states[0].next_at % 86_400, 3 * 3600, "the next 03:00 UTC");
    Ok(())
}

struct Only(Vec<(TenantId, Admit)>);

impl Tenants for Only {
    fn tenants(&self) -> impl Future<Output = Result<Vec<(TenantId, Admit)>, DbError>> + Send {
        std::future::ready(Ok(self.0.clone()))
    }
}

/// Every listed tenant as due, each round: a stand-in for the cross-tenant listing.
impl Due for Only {
    fn due(
        &self,
        _after: zn_jobs::Resume,
        _limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        let tenants = self
            .0
            .iter()
            .map(|&(tenant, admit)| DueTenant {
                tenant,
                admit,
                ready: 1,
                schedules: 1,
            })
            .collect();
        std::future::ready(Ok(DuePage {
            tenants,
            resume: zn_jobs::Resume::default(),
        }))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_serve_loop_runs_fired_jobs_until_shut_down() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let schedules = vec![every("* * * * *")];
    tick(t.db(), T1, &schedules).await?;
    overdue(&owner, T1, 1).await?;
    let recorder = Recorder::new(Act::Succeed);
    let handlers = Handlers::new().with("sales:nightly", recorder.clone());
    let mut config = quick();
    config.poll = Duration::from_secs(60);
    let worker = Worker::new(t.db().clone(), handlers, schedules, config)?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = {
        let worker = worker.clone();
        tokio::spawn(async move {
            let only = Only(vec![(T1, Admit::All)]);
            worker
                .serve(&only, async {
                    drop(stopped.await);
                })
                .await;
        })
    };
    // The first pass ticks and runs the fired job; then the loop sleeps a minute.
    let mut waited = 0;
    while recorder.started().is_empty() && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    assert_eq!(recorder.started().len(), 1);
    // A job enqueued now waits for the poll unless the worker is woken.
    let tx = t.db().begin(T1).await?;
    let id = zn_jobs::enqueue(
        &tx,
        &NewJob::new(
            "sales:nightly",
            nothing(),
            RunAs::Role("sales:manager".into()),
        ),
    )
    .await?;
    tx.commit().await?;
    worker.wake();
    let mut waited = 0;
    while recorder.started().len() < 2 && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    assert_eq!(
        recorder.started().len(),
        2,
        "woken before the minute's poll"
    );
    // The handler has started; wait for its pass to commit before stopping, or the stop would drop
    // the pass mid-run and leave the job `running`.
    let id = id.ok_or("no id")?;
    let mut waited = 0;
    while row(t.db(), T1, id).await?.0 != "done" && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    stop.send(()).map_err(|()| "the serve loop ended early")?;
    tokio::time::timeout(Duration::from_secs(5), serving).await??;
    assert_eq!(row(t.db(), T1, id).await?.0, "done");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_tick_is_reported_and_due_jobs_still_run() -> common::Result {
    let t = database().await?;
    // A name longer than the state column allows: the tick's write fails and nothing of it is kept.
    let mut broken = every("* * * * *");
    broken.name = format!("sales:{}", "x".repeat(200));
    let recorder = Recorder::new(Act::Succeed);
    let handlers = Handlers::new().with("sales:nightly", recorder.clone());
    let worker = Worker::new(t.db().clone(), handlers, vec![broken], quick())?;
    let tx = t.db().begin(T1).await?;
    let id = zn_jobs::enqueue(
        &tx,
        &NewJob::new(
            "sales:nightly",
            nothing(),
            RunAs::Role("sales:manager".into()),
        ),
    )
    .await?
    .ok_or("no id")?;
    tx.commit().await?;
    let pass = worker.pass(T1).await?;
    let error = pass.tick_error.as_ref().map(ToString::to_string);
    assert!(
        error.as_deref().is_some_and(|e| e.starts_with("ZN-J701: ")),
        "{error:?}"
    );
    assert!(!pass.ticked.ran);
    assert_eq!(pass.outcomes, [(id, Outcome::Done)]);
    assert!(
        state(t.db(), T1).await?.is_empty(),
        "the failed tick kept nothing"
    );
    Ok(())
}

fn sweep_like() -> Schedule {
    Schedule {
        name: "zn:tidy".into(),
        cron_text: "* * * * *".into(),
        cron: Cron::parse("* * * * *").unwrap_or_else(|e| panic!("{e}")),
        job: NewJob::new("zn.tidy", nothing(), RunAs::Framework),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_firing_is_skipped_while_a_job_of_its_kind_is_pending() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let schedules = [every("* * * * *")];
    tick(t.db(), T1, &schedules).await?;
    let tx = t.db().begin(T1).await?;
    zn_jobs::enqueue(
        &tx,
        &NewJob::new(
            "sales:nightly",
            nothing(),
            RunAs::Role("sales:manager".into()),
        ),
    )
    .await?;
    tx.commit().await?;
    overdue(&owner, T1, 1).await?;
    let ticked = tick(t.db(), T1, &schedules).await?;
    assert!(ticked.enqueued.is_empty(), "{ticked:?}");
    assert_eq!(ticked.skipped, ["sales:nightly"]);
    let next = state(t.db(), T1).await?[0].next_at;
    assert!(
        next > 1_767_225_600,
        "moved on to the next firing after now"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_suspended_tenant_gets_framework_work_only() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let module = Recorder::new(Act::Succeed);
    let framework = Recorder::new(Act::Succeed);
    let handlers = Handlers::new()
        .with("sales:nightly", module.clone())
        .with("zn.tidy", framework.clone());
    let worker = Worker::new(
        t.db().clone(),
        handlers,
        vec![every("* * * * *"), sweep_like()],
        quick(),
    )?;
    worker.pass_admitted(T1, Admit::FrameworkOnly).await?;
    // Both get a state (the module one a first firing, never run while suspended).
    assert_eq!(state(t.db(), T1).await?.len(), 2);
    overdue(&owner, T1, 1).await?;
    let tx = t.db().begin(T1).await?;
    let waiting = zn_jobs::enqueue(
        &tx,
        &NewJob::new(
            "sales:nightly",
            nothing(),
            RunAs::Role("sales:manager".into()),
        ),
    )
    .await?
    .ok_or("no id")?;
    tx.commit().await?;
    let pass = worker.pass_admitted(T1, Admit::FrameworkOnly).await?;
    let [fired] = pass.ticked.enqueued.as_slice() else {
        return Err(format!("the framework schedule fires: {pass:?}").into());
    };
    assert_eq!(pass.outcomes, [(*fired, Outcome::Done)]);
    assert!(
        module.started().is_empty(),
        "no module work for a suspended tenant"
    );
    assert_eq!(
        row(t.db(), T1, waiting).await?.0,
        "ready",
        "kept for when it is active again"
    );
    let active = worker.pass_admitted(T1, Admit::All).await?;
    assert!(
        active.outcomes.contains(&(waiting, Outcome::Done)),
        "{active:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn at_shutdown_running_jobs_finish_within_the_grace_then_are_released() -> common::Result {
    let t = database().await?;
    for (hold, grace, finished) in [
        (Duration::from_millis(600), Duration::from_secs(5), true),
        (Duration::from_secs(5), Duration::from_millis(200), false),
    ] {
        let tx = t.db().begin(T1).await?;
        let id = zn_jobs::enqueue(
            &tx,
            &NewJob::new(
                "sales:nightly",
                nothing(),
                RunAs::Role("sales:manager".into()),
            ),
        )
        .await?
        .ok_or("no id")?;
        tx.commit().await?;
        let recorder = Recorder::new(Act::Slow(hold));
        let config = zn_jobs::Config {
            grace,
            lease: Duration::from_secs(20),
            ..quick()
        };
        let worker = Worker::new(
            t.db().clone(),
            Handlers::new().with("sales:nightly", recorder.clone()),
            vec![],
            config,
        )?;
        let started = recorder.clone();
        let stop = async move {
            while started.started().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let began = std::time::Instant::now();
        let only = Only(vec![(T1, Admit::All)]);
        tokio::time::timeout(Duration::from_secs(10), worker.serve(&only, stop)).await?;
        let state = row(t.db(), T1, id).await?.0;
        if finished {
            assert_eq!(state, "done", "finished within the grace");
        } else {
            // Cut after the grace and given back at once, not left to its lease (20 s).
            assert_eq!(state, "ready", "cut and given back");
            assert!(
                began.elapsed() < Duration::from_secs(3),
                "{:?}",
                began.elapsed()
            );
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn missed_firings_run_once_when_a_held_tenant_is_released() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let recorder = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("sales:nightly", recorder.clone()),
        vec![every("* * * * *")],
        quick(),
    )?;
    let nightly = |states: Vec<queue::ScheduleState>| {
        states
            .into_iter()
            .find(|s| s.name == "sales:nightly")
            .ok_or("no state")
    };
    for tenant in [T1, T2] {
        worker.pass_admitted(tenant, Admit::All).await?;
    }
    // T1 is held across two firings: neither runs, the state moves on and is marked.
    for _ in 0..2 {
        overdue(&owner, T1, 1).await?;
        let pass = worker.pass_admitted(T1, Admit::FrameworkOnly).await?;
        assert!(pass.ticked.enqueued.is_empty(), "{pass:?}");
        assert_eq!(pass.ticked.skipped, ["sales:nightly"]);
        let st = nightly(state(t.db(), T1).await?)?;
        assert!(st.missed && st.next_at > 1_767_225_600, "{st:?}");
    }
    assert!(recorder.started().is_empty(), "nothing ran while held");
    // Released (what the install executor does with the hold): due now, so the next pass runs it
    // once for both missed firings, and clears the mark.
    let tx = t.db().begin(T1).await?;
    assert_eq!(queue::wake_missed(&tx).await?, 1);
    tx.commit().await?;
    let released = worker.pass_admitted(T1, Admit::All).await?;
    assert_eq!(released.ticked.enqueued.len(), 1, "{released:?}");
    assert_eq!(released.outcomes.len(), 1);
    assert_eq!(
        recorder.started().len(),
        1,
        "one run for the missed firings"
    );
    assert!(!nightly(state(t.db(), T1).await?)?.missed);
    let again = worker.pass_admitted(T1, Admit::All).await?;
    assert!(again.ticked.enqueued.is_empty(), "no second run: {again:?}");
    // A wake with nothing missed changes nothing.
    let tx = t.db().begin(T1).await?;
    assert_eq!(queue::wake_missed(&tx).await?, 0);
    tx.commit().await?;
    // T2, never held, behaves as before: an overdue firing fires once, unmarked.
    overdue(&owner, T2, 1).await?;
    let pass = worker.pass_admitted(T2, Admit::All).await?;
    assert_eq!(pass.ticked.enqueued.len(), 1, "{pass:?}");
    assert!(!nightly(state(t.db(), T2).await?)?.missed);
    assert_eq!(recorder.started().len(), 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_schedule_row_fails_the_tick_fast_and_the_next_tenant_goes_on() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let schedules = vec![every("* * * * *"), sweep_like()];
    for tenant in [T1, T2] {
        tick(t.db(), tenant, &schedules).await?;
        overdue(&owner, tenant, 1).await?;
    }
    // Another transaction holds T1's row of `zn:tidy`; T1's `sales:nightly` row is free.
    let holder = Admin::connect(t.owner_url()).await?;
    holder
        .script(
            "BEGIN; SELECT set_config('zn.tenant_id', '1', true); \
             SELECT 1 FROM zn_job_schedule WHERE tenant_id = 1 AND name = 'zn:tidy' FOR UPDATE",
        )
        .await?;
    let nightly = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new()
            .with("sales:nightly", nightly.clone())
            .with("zn.tidy", Recorder::new(Act::Succeed)),
        schedules,
        quick(),
    )?;
    // T1 is visited first: its tick waits at most `TICK_LOCK_WAIT` (2 s), fails, and its free rows
    // move `TICK_RETRY` ahead; then T2's schedule fires.
    let only = Only(vec![(T1, Admit::All), (T2, Admit::All)]);
    let started = std::time::Instant::now();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let watch = async {
        while nightly.started().is_empty() && started.elapsed() < Duration::from_secs(12) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let took = started.elapsed();
        let _ = stop.send(());
        took
    };
    let serving = worker.serve(&only, async {
        drop(stopped.await);
    });
    let (took, ()) = tokio::join!(watch, serving);
    holder.script("ROLLBACK").await?;
    assert_eq!(
        nightly.started().len(),
        1,
        "T2's schedule fired (T1's rolled back)"
    );
    assert!(
        took < Duration::from_millis(4500),
        "T2 waited {took:?}: more than the tick's lock wait, near a lane or visit bound"
    );
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs(),
    )?;
    let t1 = state(t.db(), T1).await?;
    let moved = t1
        .iter()
        .find(|s| s.name == "sales:nightly")
        .ok_or("no state")?;
    let retry = i64::try_from(zn_jobs::TICK_RETRY.as_secs())?;
    assert!(
        moved.next_at >= now + retry - 15,
        "T1's free row moved TICK_RETRY ahead: {moved:?} at {now}"
    );
    Ok(())
}

// ── a refusal on an old view puts the firing off | #994 ──

/// `sales:nightly` once a month, so its next regular firing is never within the minute a put-off
/// firing waits.
fn monthly() -> Schedule {
    every("0 3 1 * *")
}

/// Seconds from the database's now to the state's next firing, and its mark, after one pass under
/// `admit` over the overdue schedule.
async fn after_refusal(
    t: &zn_testkit::TestDb,
    owner: &Admin,
    worker: &Worker,
    admit: Admit,
) -> common::Result<(i64, bool)> {
    overdue(owner, T1, 1).await?;
    let (pass, sent) = zn_testkit::measure(worker.pass_admitted(T1, admit)).await;
    let pass = pass?;
    assert_eq!(pass.tick_error, None);
    assert_eq!(pass.ticked.skipped, ["sales:nightly"], "{admit:?}");
    assert!(pass.ticked.enqueued.is_empty(), "{admit:?}");
    // The same under every refusal, since the hold is read with the states. The tick is 6 in 2: BEGIN
    // and the tenant with the lock wait, the tick lock and the states, then the new state and COMMIT
    // (a due tick that fires sends one more, the firings: `budget.rs`, 7 in 2). The lease that follows
    // is the 4 in 2 of an idle visit: BEGIN, the tenant and the lease, then COMMIT.
    zn_testkit::Budget {
        statements: 10,
        round_trips: 4,
    }
    .check(&format!("a refused firing under {admit:?}"), sent)?;
    let tx = t.db().begin(T1).await?;
    let now = queue::try_tick(&tx).await?.ok_or("the tick lock is free")?;
    let states = queue::schedules(&tx).await?;
    tx.rollback().await?;
    let st = states.first().ok_or("no state")?;
    Ok((st.next_at - now, st.missed))
}

/// Under `Unknown`, and under `Held` once the hold is gone, a refused firing waits 30 to 60 s with its
/// mark as it was; a hold that is there, and a plain refusal, miss it until the next regular firing.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_on_an_old_view_puts_the_firing_off() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    // The install executor's table, as far as the tick reads it.
    owner
        .script("CREATE TABLE zn_tenant_hold (tenant_id bigint PRIMARY KEY)")
        .await?;
    let recorder = Recorder::new(Act::Succeed);
    let handlers = Handlers::new().with("sales:nightly", recorder.clone());
    let worker = Worker::new(t.db().clone(), handlers, vec![monthly()], quick())?;
    worker.pass_admitted(T1, Admit::All).await?;
    let retry = i64::try_from(zn_jobs::VIEW_RETRY.as_secs())?;
    let soon = |s: i64| (retry - 2..=2 * retry).contains(&s);
    let far = |s: i64| s > 2 * retry;

    let (wait, missed) = after_refusal(&t, &owner, &worker, Admit::Unknown).await?;
    assert!(soon(wait) && !missed, "stale: {wait} {missed}");
    // Another tenant's hold is not this one's.
    owner
        .script("INSERT INTO zn_tenant_hold VALUES (2)")
        .await?;
    let (wait, missed) = after_refusal(&t, &owner, &worker, Admit::Held).await?;
    assert!(soon(wait) && !missed, "released: {wait} {missed}");
    owner
        .script("INSERT INTO zn_tenant_hold VALUES (1)")
        .await?;
    let (wait, missed) = after_refusal(&t, &owner, &worker, Admit::Held).await?;
    assert!(far(wait) && missed, "held: {wait} {missed}");
    // Put off with the mark set: it stays set, so a wake still finds it.
    let (wait, missed) = after_refusal(&t, &owner, &worker, Admit::Unknown).await?;
    assert!(soon(wait) && missed, "stale after a miss: {wait} {missed}");
    let (wait, missed) = after_refusal(&t, &owner, &worker, Admit::FrameworkOnly).await?;
    assert!(far(wait) && missed, "refused: {wait} {missed}");
    let deferred = |reason: &str| {
        sample(
            &worker,
            &format!("zn_jobs_firings_deferred_total{{reason=\"{reason}\"}}"),
        )
    };
    assert!((deferred("stale") - 2.0).abs() < 0.5);
    assert!((deferred("released") - 1.0).abs() < 0.5);

    // Admitted: the one run, and the mark cleared.
    overdue(&owner, T1, 1).await?;
    let pass = worker.pass_admitted(T1, Admit::All).await?;
    assert_eq!(pass.outcomes.len(), 1, "{pass:?}");
    assert_eq!(recorder.started().len(), 1);
    assert!(state(t.db(), T1).await?.iter().all(|s| !s.missed));
    Ok(())
}

// ── a firing missed under an old cron is not made up | #994 ──

/// The one state of `T1`.
async fn only_state(db: &zn_sql::Db) -> common::Result<queue::ScheduleState> {
    Ok(state(db, T1).await?.pop().ok_or("no state")?)
}

/// The state of `T1` marked missed under a cron that says 03:00, its next firing far away.
async fn missed_at_three(db: &zn_sql::Db) -> common::Result {
    let tx = db.begin(T1).await?;
    let now = queue::try_tick(&tx).await?.ok_or("the tick lock is free")?;
    let marked = queue::ScheduleState {
        name: "sales:nightly".into(),
        cron: "0 3 * * *".into(),
        next_at: now + 1_000_000,
        missed: true,
    };
    queue::set_schedules(&tx, &[marked]).await?;
    tx.commit().await?;
    Ok(())
}

/// How many schedules a release or an unpark page would make due now.
async fn wakes(db: &zn_sql::Db) -> common::Result<u64> {
    let tx = db.begin(T1).await?;
    let woken = queue::wake_missed(&tx).await?;
    tx.rollback().await?;
    Ok(woken)
}

/// Both places that find a changed cron clear the mark, so no later wake fires at once for a time of
/// the old cron. A cron that did not change keeps it.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_cron_forgets_the_firing_missed_under_the_old_one() -> common::Result {
    let t = database().await?;
    let installed = async |cron: &str| -> common::Result<u64> {
        let tx = t.db().begin(T1).await?;
        let listed = [("sales:nightly".to_owned(), cron.to_owned())];
        let pending = queue::schedule_state(&tx, &listed).await?;
        tx.commit().await?;
        Ok(pending)
    };
    // The tick of a worker that already has the new cron, before the install step or without it.
    missed_at_three(t.db()).await?;
    tick(t.db(), T1, &[every("0 3 * * *")]).await?;
    assert_eq!(wakes(t.db()).await?, 1, "the same cron keeps the mark");
    let changed = tick(t.db(), T1, &[every("0 4 * * *")]).await?;
    assert_eq!(changed.enqueued, Vec::<i64>::new());
    let st = only_state(t.db()).await?;
    assert_eq!((st.cron.as_str(), st.missed), ("0 4 * * *", false));
    assert_eq!(wakes(t.db()).await?, 0, "the tick forgot it");

    // The install step.
    missed_at_three(t.db()).await?;
    assert_eq!(installed("0 3 * * *").await?, 0);
    assert_eq!(wakes(t.db()).await?, 1, "the same cron keeps the mark");
    assert_eq!(installed("0 4 * * *").await?, 1);
    let st = only_state(t.db()).await?;
    assert_eq!((st.cron.as_str(), st.missed), ("", false), "pending");
    Ok(())
}
