//! Effect jobs (docs/decisions.md 2.3 "Effect jobs", mail design 2.6) with a fake handler in
//! process: no transaction is open while an effect performs; a hard stop records every unit that
//! finished; `Later` costs no attempt; a lost lease makes the record skip rows another run claimed;
//! a crash, a failed or a panicking record runs the units again with the same keys, each unit its own;
//! on the last attempt the units stay the handler's; a claim with no writer slot costs no attempt;
//! an effect phase pays its tenant's owed tick; effects are bounded across tenants and per tenant;
//! held tenants run none; a caller who can no longer act buries the job; outcome text never reaches
//! a log.

mod common;

use std::collections::HashMap;
use std::fmt::{Debug, Write as _};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use common::effect::{
    Active, Phase, Plan, Sent, Units, add_units, claimed_units, done_units, units_table,
};
use common::{Recorder, T1, T2, database, nothing, quick, row};
use tokio::sync::Notify;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};
use zn_jobs::{
    Admit, Config, Due, DuePage, DueTenant, Handler, Handlers, Job, MIN_LATER, NewJob, Outcome,
    RunAs, Running, Schedule, Worker, enqueue, enqueue_caller,
};
use zn_sql::DbError;
use zn_sql::admin::Admin;
use zn_sql::query::TenantId;
use zn_testkit::TestDb;

const KIND: &str = "test:send";

async fn setup() -> common::Result<TestDb> {
    let t = database().await?;
    units_table(t.owner_url()).await?;
    Ok(t)
}

/// Enqueues one `KIND` job in `tenant` with `n` units (ids from `first`); its id.
async fn job_with_units(t: &TestDb, tenant: TenantId, first: i64, n: i64) -> common::Result<i64> {
    let tx = t.db().begin(tenant).await?;
    let job = NewJob::new(KIND, nothing(), RunAs::Role("test:sender".into()));
    let id = enqueue(&tx, &job).await?.ok_or("the key was taken")?;
    tx.commit().await?;
    add_units(t.owner_url(), tenant, id, first, n).await?;
    Ok(id)
}

fn worker(t: &TestDb, units: &Units, config: Config) -> common::Result<Worker> {
    let handlers = Handlers::new()
        .with_effect_keys(common::effect::keyer())
        .with_effect(KIND, units.clone());
    Ok(Worker::new(t.db().clone(), handlers, vec![], config)?)
}

/// Every distinct unit had its own key, and a unit sent more than once kept its key. Each key is
/// `zn-` and 32 hex digits of a keyed digest: no tenant id, job id or unit id a receiver could read.
fn keys_are_stable(sent: &[Sent]) -> common::Result {
    let mut by_unit: HashMap<i64, &str> = HashMap::new();
    let mut by_key: HashMap<&str, i64> = HashMap::new();
    for s in sent {
        let digest = s.key.strip_prefix("zn-").unwrap_or_default();
        if digest.len() != 32
            || !digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(format!("key {} is not zn- and a keyed digest", s.key).into());
        }
        if *by_unit.entry(s.unit).or_insert(&s.key) != s.key {
            return Err(format!("unit {} changed its key: {sent:?}", s.unit).into());
        }
        if *by_key.entry(&s.key).or_insert(s.unit) != s.unit {
            return Err(format!("key {} went to two units: {sent:?}", s.key).into());
        }
    }
    Ok(())
}

/// Fails unless no session of the application role in this database is idle in a transaction.
const NO_OPEN_TRANSACTION: &str = "DO $$ BEGIN IF EXISTS (SELECT 1 FROM pg_stat_activity \
     WHERE datname = current_database() AND usename <> current_user \
     AND state LIKE 'idle in transaction%') THEN RAISE EXCEPTION 'a transaction is open'; END IF; END $$";

#[tokio::test(flavor = "multi_thread")]
async fn no_transaction_is_open_while_an_effect_performs() -> common::Result {
    let t = setup().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let units = Units::new(Plan {
        claim_hold: Duration::from_millis(700),
        per_unit: Duration::from_millis(1000),
        ..Plan::default()
    });
    let mut config = quick();
    config.lease = Duration::from_secs(10);
    let w = worker(&t, &units, config)?;
    let id = job_with_units(&t, T1, 1, 2).await?;
    let pass = tokio::spawn({
        let w = w.clone();
        async move { w.pass(T1).await }
    });
    // The probe sees a claim transaction held open: it would see one during the perform too.
    units.reached(Phase::Claiming).await?;
    assert!(
        owner.script(NO_OPEN_TRANSACTION).await.is_err(),
        "the probe must see the claim's open transaction"
    );
    // A 2 s perform: probed while it runs, no transaction is open.
    units.reached(Phase::Performing).await?;
    assert_eq!(units.performing.load(Ordering::SeqCst), 1);
    owner.script(NO_OPEN_TRANSACTION).await?;
    assert_eq!(w.effects().in_use, 1, "the perform holds its effect slot");
    assert_eq!(w.slots().in_use, 0, "and no writer slot");
    let pass = pass.await??;
    assert_eq!(pass.outcomes, [(id, Outcome::Done)]);
    assert_eq!(done_units(t.db(), T1).await?, [1, 2]);
    assert_eq!(row(t.db(), T1, id).await?.0, "done");
    assert_eq!(w.effects().in_use, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hard_stop_records_every_unit_that_finished() -> common::Result {
    let t = setup().await?;
    // Lease 2 s: the hard stop at 1.8 s, each unit 500 ms, the soft deadline ignored.
    let units = Units::new(Plan {
        per_unit: Duration::from_millis(500),
        ignore_soft: true,
        ..Plan::default()
    });
    let w = worker(&t, &units, quick())?;
    let id = job_with_units(&t, T1, 1, 10).await?;
    let started = Instant::now();
    let pass = w.pass(T1).await?;
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "stopped at its deadline"
    );
    // Units that finished before the stop are recorded; the rest wait (`Later`, not counted).
    let sent: Vec<i64> = units.sent().iter().map(|s| s.unit).collect();
    assert!((2..=4).contains(&sent.len()), "{sent:?}");
    assert_eq!(done_units(t.db(), T1).await?, sent);
    assert_eq!(pass.outcomes, [(id, Outcome::Later)]);
    let (state, attempts, _) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("ready", 0));
    // A second pass, once the wait is over, claims the units left: its claim starts at another
    // unit, yet each unit keeps its own key and no two units share one (a key from the claim's
    // position would hand the first unit's key to another, which a deduplicating receiver drops).
    tokio::time::sleep(MIN_LATER + Duration::from_millis(100)).await;
    let pass = w.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Later)]);
    let all = units.sent();
    assert!(all.len() > sent.len(), "{all:?}");
    assert!(
        all[sent.len()..].iter().all(|s| !sent.contains(&s.unit)),
        "the second pass took the units left: {all:?}"
    );
    keys_are_stable(&all)?;
    let mut done: Vec<i64> = all.iter().map(|s| s.unit).collect();
    done.sort_unstable();
    assert_eq!(done_units(t.db(), T1).await?, done);
    // A perform that keeps to its soft deadline stops itself before the hard one.
    let polite = Units::new(Plan {
        per_unit: Duration::from_millis(500),
        ..Plan::default()
    });
    let w2 = worker(&t, &polite, quick())?;
    let id2 = job_with_units(&t, T2, 100, 10).await?;
    let pass = w2.pass(T2).await?;
    assert_eq!(pass.outcomes, [(id2, Outcome::Later)]);
    let polite_sent: Vec<i64> = polite.sent().iter().map(|s| s.unit).collect();
    assert_eq!(done_units(t.db(), T2).await?, polite_sent);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn later_costs_no_attempt() -> common::Result {
    let t = setup().await?;
    let units = Units::new(Plan {
        laters: 5,
        ..Plan::default()
    });
    let w = worker(&t, &units, quick())?;
    let id = job_with_units(&t, T1, 1, 3).await?;
    for n in 0..5 {
        let pass = w.pass(T1).await?;
        assert_eq!(pass.outcomes, [(id, Outcome::Later)], "later {n}");
        let (state, attempts, _) = row(t.db(), T1, id).await?;
        assert_eq!((state.as_str(), attempts), ("ready", 0), "later {n}");
        // The handler asked for no wait: it is raised to the shortest, so it never spins.
        assert!(
            w.pass(T1).await?.outcomes.is_empty(),
            "later {n} waits {MIN_LATER:?}"
        );
        tokio::time::sleep(MIN_LATER + Duration::from_millis(100)).await;
    }
    let pass = w.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Done)]);
    let (state, attempts, _) = row(t.db(), T1, id).await?;
    assert_eq!(
        (state.as_str(), attempts),
        ("done", 1),
        "five waits and a success spent one attempt"
    );
    // A wait lands in the future: the job is not leased before it.
    let waiting = Units::new(Plan {
        wait: Some(Duration::from_secs(60)),
        ..Plan::default()
    });
    let w = worker(&t, &waiting, quick())?;
    let id = job_with_units(&t, T2, 100, 1).await?;
    assert_eq!(w.pass(T2).await?.outcomes, [(id, Outcome::Later)]);
    assert!(
        w.pass(T2).await?.outcomes.is_empty(),
        "not due for a minute"
    );
    // A wait beyond a week is a handler bug: the outcomes are kept, the job buried.
    let greedy = Units::new(Plan {
        wait: Some(zn_jobs::MAX_LATER + Duration::from_secs(1)),
        ..Plan::default()
    });
    let w = worker(&t, &greedy, quick())?;
    let tenant = TenantId(3);
    let id = job_with_units(&t, tenant, 200, 2).await?;
    assert_eq!(w.pass(tenant).await?.outcomes, [(id, Outcome::Buried)]);
    assert_eq!(done_units(t.db(), tenant).await?, [200, 201]);
    let (state, _, error) = row(t.db(), tenant, id).await?;
    assert_eq!(state, "dead");
    assert!(error.is_some_and(|e| e.starts_with("ZN-J713: ")));
    // At exactly a week it waits.
    let week = Units::new(Plan {
        wait: Some(zn_jobs::MAX_LATER),
        ..Plan::default()
    });
    let w = worker(&t, &week, quick())?;
    let tenant = TenantId(4);
    let id = job_with_units(&t, tenant, 300, 1).await?;
    assert_eq!(w.pass(tenant).await?.outcomes, [(id, Outcome::Later)]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_lease_makes_the_record_skip_rows_another_run_claimed() -> common::Result {
    let t = setup().await?;
    let gate = Arc::new(Notify::new());
    let units = Units::new(Plan {
        record_gate: Some(gate.clone()),
        ..Plan::default()
    });
    let first = worker(&t, &units, quick())?;
    let second = worker(&t, &units, quick())?;
    let id = job_with_units(&t, T1, 1, 3).await?;
    let late = tokio::spawn({
        let first = first.clone();
        async move { first.pass(T1).await }
    });
    // Attempt 1 performed every unit and waits in its record past the lease (2 s).
    units.reached(Phase::Recording).await?;
    tokio::time::sleep(Duration::from_millis(2300)).await;
    // Attempt 2 leases the expired job, claims every unit with its own token and records them.
    let pass = second.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Done)]);
    gate.notify_one();
    let pass = late.await??;
    assert_eq!(pass.outcomes, [(id, Outcome::LeaseLost)]);
    // Attempt 2 matched all three under its token; attempt 1's record matched none.
    let recorded = units.recorded();
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert!(
        recorded.contains(&3) && recorded.contains(&0),
        "{recorded:?}"
    );
    let (state, attempts, _) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("done", 2));
    assert_eq!(done_units(t.db(), T1).await?, [1, 2, 3]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_between_perform_and_record_runs_the_units_again_with_the_same_keys()
-> common::Result {
    let t = setup().await?;
    let crashing = Units::new(Plan {
        hang: true,
        ..Plan::default()
    });
    let w = worker(&t, &crashing, quick())?;
    let id = job_with_units(&t, T1, 1, 3).await?;
    let run = tokio::spawn({
        let w = w.clone();
        async move { w.pass(T1).await }
    });
    crashing.reached(Phase::Performed).await?;
    // The process dies after the perform, before the record.
    run.abort();
    let _ = run.await;
    assert_eq!(done_units(t.db(), T1).await?, Vec::<i64>::new());
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let rerun = Units::new(Plan::default());
    let w = worker(&t, &rerun, quick())?;
    let pass = w.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Done)]);
    // At least once, counted: the same units again, with the same keys.
    let keys = |u: &Units| -> Vec<(i64, String)> {
        u.sent().into_iter().map(|s| (s.unit, s.key)).collect()
    };
    assert_eq!(keys(&crashing), keys(&rerun));
    assert_eq!(keys(&rerun).len(), 3);
    let mut both = crashing.sent();
    both.extend(rerun.sent());
    keys_are_stable(&both)?;
    let (state, attempts, _) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("done", 2));
    assert_eq!(done_units(t.db(), T1).await?, [1, 2, 3]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_record_runs_the_units_again_with_the_same_keys() -> common::Result {
    let t = setup().await?;
    let units = Units::new(Plan {
        failing_record: Some(1),
        ..Plan::default()
    });
    let w = worker(&t, &units, quick())?;
    let id = job_with_units(&t, T1, 1, 2).await?;
    let pass = w.pass(T1).await?;
    // Three record tries failed: `ZN-J714`, the job left to its lease.
    assert_eq!(pass.outcomes, [(id, Outcome::Abandoned)]);
    assert_eq!(units.records.load(Ordering::SeqCst), 0);
    assert_eq!(done_units(t.db(), T1).await?, Vec::<i64>::new());
    assert_eq!(row(t.db(), T1, id).await?.0, "running");
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let pass = w.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Done)]);
    let sent = units.sent();
    assert_eq!(sent.len(), 4, "each unit twice: {sent:?}");
    assert_eq!(sent[0..2], sent[2..4], "the re-run hands the same keys");
    keys_are_stable(&sent)?;
    assert_eq!(done_units(t.db(), T1).await?, [1, 2]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_record_on_the_last_attempt_leaves_its_units_to_the_handler() -> common::Result {
    let t = setup().await?;
    let units = Units::new(Plan {
        failing_record: Some(1),
        ..Plan::default()
    });
    let w = worker(&t, &units, quick())?;
    let tx = t.db().begin(T1).await?;
    let mut job = NewJob::new(KIND, nothing(), RunAs::Role("test:sender".into()));
    job.max_attempts = 1;
    let id = enqueue(&tx, &job).await?.ok_or("the key was taken")?;
    tx.commit().await?;
    add_units(t.owner_url(), T1, id, 1, 2).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Abandoned)]);
    tokio::time::sleep(Duration::from_millis(2200)).await;
    // Its lease ran out on its last attempt: buried, not run again.
    let pass = w.pass(T1).await?;
    assert_eq!((pass.expired, pass.outcomes.len()), (1, 0));
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("dead", 1));
    assert!(
        error.as_deref().is_some_and(|e| e.starts_with("ZN-J704: ")),
        "{error:?}"
    );
    // The units it performed stay claimed under its token, not done: the handler's own claim
    // expiry hands them to a later claim (decisions 2.3 "Effect jobs").
    assert_eq!(units.sent().len(), 2);
    assert_eq!(done_units(t.db(), T1).await?, Vec::<i64>::new());
    assert_eq!(claimed_units(t.db(), T1, &format!("{id}-1")).await?, [1, 2]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panicking_record_is_tried_again() -> common::Result {
    let t = setup().await?;
    let units = Units::new(Plan {
        panicking_records: 1,
        ..Plan::default()
    });
    let w = worker(&t, &units, quick())?;
    let id = job_with_units(&t, T1, 1, 2).await?;
    // The first record panicked; the second recorded and finished the job.
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Done)]);
    assert_eq!(units.record_calls.load(Ordering::SeqCst), 2);
    assert_eq!(units.records.load(Ordering::SeqCst), 1);
    assert_eq!(done_units(t.db(), T1).await?, [1, 2]);
    assert_eq!(row(t.db(), T1, id).await?, ("done".to_owned(), 1, None));
    assert_eq!(w.slots().in_use, 0, "the panicked try gave its slot back");
    // Panicking on every try: `ZN-J714` and the job left to its lease, like a failed record.
    let always = Units::new(Plan {
        panicking_records: usize::MAX,
        ..Plan::default()
    });
    let w = worker(&t, &always, quick())?;
    let id = job_with_units(&t, T2, 100, 1).await?;
    assert_eq!(w.pass(T2).await?.outcomes, [(id, Outcome::Abandoned)]);
    assert_eq!(
        always.record_calls.load(Ordering::SeqCst),
        usize::try_from(zn_jobs::RECORD_TRIES)?
    );
    assert_eq!(row(t.db(), T2, id).await?.0, "running");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_that_gets_no_writer_slot_puts_the_job_back_without_its_attempt() -> common::Result
{
    let t = setup().await?;
    let units = Units::new(Plan::default());
    let held = Held::default();
    let mut config = quick();
    config.lease = Duration::from_secs(10);
    config.per_tenant = Some(1);
    config.visit = Duration::from_millis(300);
    let handlers = Handlers::new()
        .with_effect_keys(common::effect::keyer())
        .with_effect(KIND, units.clone())
        .with("work", held.clone());
    let w = Worker::new(t.db().clone(), handlers, vec![], config)?;
    let id = job_with_units(&t, T1, 1, 1).await?;
    let tx = t.db().begin(T1).await?;
    let plain = NewJob::new("work", nothing(), RunAs::Role("test:worker".into()));
    let work = enqueue(&tx, &plain).await?.ok_or("the key was taken")?;
    tx.commit().await?;
    // The plain job holds T1's only writer slot until the claim has given up on it and put its
    // job back: proved by the job's row, never by how long either takes.
    let pass = tokio::spawn({
        let w = w.clone();
        async move { w.pass(T1).await }
    });
    held.started.notified().await;
    let mut state = String::new();
    for _ in 0..1500 {
        state = row(t.db(), T1, id).await?.0;
        if state == "ready" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        state, "ready",
        "the claim put its job back while the slot was held"
    );
    held.release.notify_one();
    let pass = pass.await??;
    assert_eq!(pass.outcomes, [(work, Outcome::Done), (id, Outcome::Later)]);
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!(
        (state.as_str(), attempts, error),
        ("ready", 0, None),
        "the attempt given back"
    );
    assert_eq!(units.sent(), Vec::new(), "nothing was performed");
    // It comes back within twice the shortest wait (counted from the put-back, which came before
    // the plain job ended; a sleep only ever lasts longer), and runs.
    tokio::time::sleep(MIN_LATER * 2 + Duration::from_millis(100)).await;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Done)]);
    assert_eq!(row(t.db(), T1, id).await?.1, 1);
    Ok(())
}

/// Lists T1 by phase: 0 with one ready job, 1 with a due schedule only, 2 not at all.
struct Phased(Arc<AtomicU8>);

impl Due for Phased {
    fn due(
        &self,
        _after: zn_jobs::Resume,
        _limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        let (ready, schedules) = match self.0.load(Ordering::SeqCst) {
            0 => (1, 0),
            1 => (0, 1),
            _ => (0, 0),
        };
        let tenants = if ready + schedules == 0 {
            Vec::new()
        } else {
            vec![DueTenant {
                tenant: T1,
                admit: Admit::All,
                ready,
                schedules,
            }]
        };
        std::future::ready(Ok(DuePage {
            tenants,
            resume: zn_jobs::Resume::default(),
        }))
    }
}

/// Whether every schedule state of T1 is due by more than 30 s (`overdue`) or not (`!overdue`).
async fn schedules_overdue(db: &zn_sql::Db, overdue: bool) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let Ok(tx) = db.begin(T1).await else {
        return false;
    };
    let states = zn_sql::queue::schedules(&tx).await;
    drop(tx.rollback().await);
    states.is_ok_and(|s| !s.is_empty() && s.iter().all(|st| (st.next_at < now - 30) == overdue))
}

/// T1's effect job records on T1's only writer slot (held there by the record gate); meanwhile its
/// schedule falls due, so the listing finds T1 at its share and owes it the tick. Then the listing
/// stops naming T1: only the record's end can tick it, on the slot it frees.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_effect_phase_pays_the_tick_owed_to_its_tenant() -> common::Result {
    let t = setup().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let schedules = vec![Schedule {
        name: "test:nightly".into(),
        cron_text: "* * * * *".into(),
        cron: zn_engine::cron::Cron::parse("* * * * *")?,
        job: NewJob::new("test:nightly", nothing(), RunAs::Role("test:sender".into())),
    }];
    // The schedule's state exists, its first firing ahead.
    zn_jobs::tick(t.db(), T1, &schedules).await?;
    let gate = Arc::new(Notify::new());
    let units = Units::new(Plan {
        record_gate: Some(gate.clone()),
        ..Plan::default()
    });
    let mut config = quick();
    config.lease = Duration::from_secs(30);
    config.visit = Duration::from_secs(10);
    config.per_tenant = Some(1);
    let handlers = Handlers::new()
        .with_effect_keys(common::effect::keyer())
        .with_effect(KIND, units.clone());
    let w = Worker::new(t.db().clone(), handlers, schedules, config)?;
    let id = job_with_units(&t, T1, 1, 2).await?;
    let phase = Arc::new(AtomicU8::new(0));
    let listing = Phased(phase.clone());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = w.serve(&listing, async {
        drop(stopped.await);
    });
    let watch = async {
        let mut stage = 0;
        let mut owed_while_recording = false;
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            match stage {
                // The record holds T1's only writer slot: its schedule falls due.
                0 if *units.phase.borrow() == Phase::Recording => {
                    let overdue = owner
                        .script(&format!(
                            "UPDATE zn_job_schedule SET next_at = now() - interval '1 minute'                              WHERE tenant_id = {}",
                            T1.0
                        ))
                        .await;
                    if overdue.is_ok() {
                        phase.store(1, Ordering::SeqCst);
                        stage = 1;
                    }
                }
                // Listed at its share: the tick is owed, and nothing ticked it yet.
                1 if w.owed_ticks() == 1 => {
                    owed_while_recording = schedules_overdue(t.db(), true).await;
                    phase.store(2, Ordering::SeqCst);
                    stage = 2;
                    gate.notify_one();
                }
                // The record ended: it ran the tick and nothing is owed.
                2 if w.owed_ticks() == 0 && schedules_overdue(t.db(), false).await => {
                    stage = 3;
                    break;
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = stop.send(());
        (stage, owed_while_recording)
    };
    let ((stage, owed_while_recording), ()) = tokio::join!(watch, serving);
    assert!(owed_while_recording, "the tick waited for the record");
    assert_eq!(stage, 3, "the record's end ran the owed tick");
    assert_eq!(w.owed_ticks(), 0);
    assert_eq!(row(t.db(), T1, id).await?.0, "done");
    assert_eq!(done_units(t.db(), T1).await?, [1, 2]);
    // The firing was enqueued by that tick.
    let tx = t.db().begin(T1).await?;
    let busy = zn_sql::queue::busy_kinds(&tx, &["test:nightly".to_owned()]).await?;
    tx.rollback().await?;
    assert_eq!(busy, ["test:nightly"]);
    Ok(())
}

/// Lists its tenants as due on every round.
struct Listed(Vec<TenantId>);

impl Due for Listed {
    fn due(
        &self,
        _after: zn_jobs::Resume,
        _limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send {
        let tenants = self
            .0
            .iter()
            .map(|&tenant| DueTenant {
                tenant,
                admit: Admit::All,
                ready: 20,
                schedules: 0,
            })
            .collect();
        std::future::ready(Ok(DuePage {
            tenants,
            resume: zn_jobs::Resume::default(),
        }))
    }
}

/// Waits until `check` holds, at most 20 s.
async fn until(what: &str, check: impl Fn() -> bool) -> common::Result {
    let started = Instant::now();
    while !check() {
        if started.elapsed() > Duration::from_secs(20) {
            return Err(format!("timed out: {what}").into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn sixty_four_effects_perform_at_once_and_the_sixty_fifth_waits() -> common::Result {
    let t = setup().await?;
    let gate = Arc::new(Notify::new());
    let units = Units::new(Plan {
        gate: Some(gate.clone()),
        ..Plan::default()
    });
    let mut config = quick();
    config.lease = Duration::from_secs(30);
    assert_eq!(config.effects, 64);
    let w = worker(&t, &units, config)?;
    // Five tenants with 13 jobs each: 65, below each tenant's share of 16.
    let tenants: Vec<TenantId> = (1..=5).map(TenantId).collect();
    let mut ids = Vec::new();
    for (i, &tenant) in (0_i64..).zip(&tenants) {
        for j in 0..13 {
            ids.push(job_with_units(&t, tenant, i * 100 + j, 1).await?);
        }
    }
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let serving = tokio::spawn({
        let w = w.clone();
        async move {
            let mut stopped = stopped;
            w.serve(&Listed(tenants), async move {
                let _ = stopped.wait_for(|s| *s).await;
            })
            .await;
        }
    });
    // Every perform waits on the gate before counting itself: the slots in use count them.
    until("64 effect slots taken", || w.effects().in_use == 64).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(w.effects().in_use, 64, "the 65th waits");
    assert_eq!(w.effects().total, 64);
    // The gate opens for every perform waiting on it, again until the 65th has run too.
    until("every job recorded", || {
        gate.notify_waiters();
        units.records.load(Ordering::SeqCst) == 65
    })
    .await?;
    stop.send_replace(true);
    serving.await?;
    assert!(units.most.load(Ordering::SeqCst) <= 64);
    for (tenant, id) in (1..=5)
        .flat_map(|t| std::iter::repeat_n(TenantId(t), 13))
        .zip(ids)
    {
        assert_eq!(row(t.db(), tenant, id).await?.0, "done", "job {id}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tenant_at_its_effects_share_does_not_delay_another() -> common::Result {
    let t = setup().await?;
    let units = Units::new(Plan {
        per_unit: Duration::from_millis(800),
        ..Plan::default()
    });
    let mut config = quick();
    config.lease = Duration::from_secs(30);
    config.effects = 8;
    config.effects_per_tenant = Some(2);
    let w = worker(&t, &units, config)?;
    let mut busy = Vec::new();
    for j in 0..6 {
        busy.push(job_with_units(&t, T1, j, 1).await?);
    }
    let other = job_with_units(&t, T2, 100, 1).await?;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let serving = tokio::spawn({
        let w = w.clone();
        async move {
            let mut stopped = stopped;
            w.serve(&Listed(vec![T1, T2]), async move {
                let _ = stopped.wait_for(|s| *s).await;
            })
            .await;
        }
    });
    until("every job recorded", || {
        units.records.load(Ordering::SeqCst) == 7
    })
    .await?;
    stop.send_replace(true);
    serving.await?;
    let spans = units.spans();
    let of = |ids: &[i64]| -> Vec<(Instant, Instant)> {
        spans
            .iter()
            .filter(|s| ids.contains(&s.0))
            .filter_map(|s| s.2.map(|end| (s.1, end)))
            .collect()
    };
    let t1 = of(&busy);
    let t2 = of(&[other]);
    assert_eq!((t1.len(), t2.len()), (6, 1), "{spans:?}");
    // T1 never ran more than its share at once.
    for (start, _) in &t1 {
        let overlapping = t1.iter().filter(|(s, e)| s <= start && start < e).count();
        assert!(overlapping <= 2, "T1 ran {overlapping} at once");
    }
    // T2's effect ran while T1 still had effects to run (measured overlap), not after them.
    let last_t1_end = t1.iter().map(|s| s.1).max().ok_or("T1 ran")?;
    let (t2_start, _) = t2[0];
    assert!(
        t2_start < last_t1_end,
        "T2 waited behind T1: started {:?} after T1's last end",
        t2_start.saturating_duration_since(last_t1_end)
    );
    assert!(
        t2_start.duration_since(t1.iter().map(|s| s.0).min().ok_or("T1 ran")?)
            < Duration::from_millis(800),
        "T2 started within T1's first unit"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_tenants_effect_and_caller_jobs_do_not_run() -> common::Result {
    let t = setup().await?;
    let units = Units::new(Plan::default());
    let active = Active::default();
    active
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(4);
    let sweep = Recorder::new(common::Act::Succeed);
    let handlers = Handlers::new()
        .with_effect_keys(common::effect::keyer())
        .with_effect("zn.test.fetch", units.clone())
        .with_caller_effect("zn.test.send", units.clone())
        .with_caller("zn.test.compose", Recorder::new(common::Act::Succeed))
        .with("zn.test.sweep", sweep.clone())
        .with_callers(active);
    let w = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    let tx = t.db().begin(T1).await?;
    let fetch = enqueue(
        &tx,
        &NewJob::new("zn.test.fetch", nothing(), RunAs::Framework),
    )
    .await?
    .ok_or("key")?;
    let send = enqueue_caller(&tx, &NewJob::new("zn.test.send", nothing(), RunAs::User(4)))
        .await?
        .ok_or("key")?;
    let compose = enqueue_caller(
        &tx,
        &NewJob::new("zn.test.compose", nothing(), RunAs::User(4)),
    )
    .await?
    .ok_or("key")?;
    let swept = enqueue(
        &tx,
        &NewJob::new("zn.test.sweep", nothing(), RunAs::Framework),
    )
    .await?
    .ok_or("key")?;
    tx.commit().await?;
    add_units(t.owner_url(), T1, fetch, 1, 1).await?;
    add_units(t.owner_url(), T1, send, 2, 1).await?;
    // Held or suspended: the framework's plain work runs (the happy path of the same pass), no
    // effect and no caller-carrying job.
    let pass = w.pass_admitted(T1, Admit::FrameworkOnly).await?;
    assert_eq!(pass.outcomes, [(swept, Outcome::Done)]);
    for id in [fetch, send, compose] {
        assert_eq!(row(t.db(), T1, id).await?.0, "ready", "job {id}");
    }
    assert_eq!(units.sent(), Vec::new());
    // Admitted again, they run, the caller's jobs with the user loaded again.
    let pass = w.pass(T1).await?;
    let mut ran: Vec<(i64, Outcome)> = pass.outcomes.clone();
    ran.sort_unstable_by_key(|o| o.0);
    let mut want = vec![
        (fetch, Outcome::Done),
        (send, Outcome::Done),
        (compose, Outcome::Done),
    ];
    want.sort_unstable_by_key(|o| o.0);
    assert_eq!(ran, want);
    let mut callers = units.callers();
    callers.sort_unstable();
    assert_eq!(callers, [None, Some(4)], "the caller kind carried user 4");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caller_who_can_no_longer_act_is_buried_with_its_code() -> common::Result {
    let t = setup().await?;
    let units = Units::new(Plan::default());
    let active = Active::default();
    active
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(4);
    let compose = Recorder::new(common::Act::Succeed);
    let handlers = Handlers::new()
        .with_effect_keys(common::effect::keyer())
        .with_caller_effect("zn.test.send", units.clone())
        .with_caller("zn.test.compose", compose.clone())
        .with_callers(active.clone());
    let w = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    // The module path refuses a caller-carrying job (`ZN-J716`); the host's path takes it.
    let tx = t.db().begin(T1).await?;
    let refused = enqueue(&tx, &NewJob::new("zn.test.send", nothing(), RunAs::User(5)))
        .await
        .map_err(|e| e.code());
    assert_eq!(refused, Err("ZN-J716"));
    let as_framework = enqueue_caller(
        &tx,
        &NewJob::new("zn.test.send", nothing(), RunAs::Framework),
    )
    .await
    .map_err(|e| e.code());
    assert_eq!(as_framework, Err("ZN-J707"));
    let gone = enqueue_caller(&tx, &NewJob::new("zn.test.send", nothing(), RunAs::User(5)))
        .await?
        .ok_or("key")?;
    let gone_plain = enqueue_caller(
        &tx,
        &NewJob::new("zn.test.compose", nothing(), RunAs::User(5)),
    )
    .await?
    .ok_or("key")?;
    let acts = enqueue_caller(&tx, &NewJob::new("zn.test.send", nothing(), RunAs::User(4)))
        .await?
        .ok_or("key")?;
    tx.commit().await?;
    add_units(t.owner_url(), T1, gone, 1, 1).await?;
    add_units(t.owner_url(), T1, acts, 2, 1).await?;
    let pass = w.pass(T1).await?;
    let outcomes: HashMap<i64, Outcome> = pass.outcomes.into_iter().collect();
    assert_eq!(outcomes.get(&gone), Some(&Outcome::Buried));
    assert_eq!(outcomes.get(&gone_plain), Some(&Outcome::Buried));
    assert_eq!(outcomes.get(&acts), Some(&Outcome::Done));
    for id in [gone, gone_plain] {
        let (state, _, error) = row(t.db(), T1, id).await?;
        assert_eq!(state, "dead");
        assert!(
            error.as_deref().is_some_and(|e| e.starts_with("ZN-J717: ")),
            "{error:?}"
        );
    }
    // Only the active user's job claimed and performed, carrying its principal.
    assert_eq!(units.callers(), [Some(4)]);
    assert_eq!(units.sent().len(), 1);
    assert_eq!(compose.started(), Vec::<i64>::new());
    // A worker with a caller-carrying kind and no principal reader does not start.
    let refused = Worker::new(
        t.db().clone(),
        Handlers::new().with_caller("zn.test.compose", compose),
        vec![],
        quick(),
    )
    .map(|_| ())
    .map_err(|e| e.code());
    assert_eq!(refused, Err("ZN-J713"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_effects_setting_is_checked_when_the_worker_starts() -> common::Result {
    let t = setup().await?;
    let units = Units::new(Plan::default());
    for (effects, share, ok) in [
        (zn_jobs::MAX_EFFECTS, None, true),
        (zn_jobs::MAX_EFFECTS + 1, None, false),
        (1, Some(1), true),
        (0, None, false),
        (8, Some(9), false),
    ] {
        let mut config = quick();
        config.effects = effects;
        config.effects_per_tenant = share;
        let built = worker(&t, &units, config).map_err(|e| e.to_string());
        assert_eq!(built.is_ok(), ok, "{effects} {share:?}: {:?}", built.err());
        if let Err(e) = built {
            assert!(e.starts_with("ZN-J715: "), "{e}");
        }
    }
    let w = worker(&t, &units, quick())?;
    assert_eq!((w.effects().total, w.effects_per_tenant()), (64, 16));
    Ok(())
}

const CANARY: &str = "canary-7d41-receiver-reply";

/// Every event and span of the process, as `name=value` text.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<String>>>);

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl Capture {
    fn push(&self, line: String) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line);
    }

    fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attrs: &Attributes<'_>) -> Id {
        let mut f = Fields(format!("span {}", attrs.metadata().name()));
        attrs.record(&mut f);
        self.push(f.0);
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, values: &Record<'_>) {
        let mut f = Fields("record".to_owned());
        values.record(&mut f);
        self.push(f.0);
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut f = Fields(format!("event {}", event.metadata().level()));
        event.record(&mut f);
        self.push(f.0);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

fn capture() -> Capture {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let c = Capture::default();
            // Another test of this binary may not set one: the first wins and stays.
            let _ = tracing::subscriber::set_global_default(c.clone());
            c
        })
        .clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn outcome_text_never_reaches_a_log() -> common::Result {
    let logs = capture();
    let t = setup().await?;
    // The receiver's reply carries the canary into every outcome, the failed record's message too.
    let units = Units::new(Plan {
        reply: CANARY.to_owned(),
        failing_record: Some(1),
        per_unit: Duration::from_millis(400),
        ignore_soft: true,
        ..Plan::default()
    });
    let w = worker(&t, &units, quick())?;
    let id = job_with_units(&t, T1, 1, 8).await?;
    let pass = w.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Abandoned)]);
    // The happy path of the guard: the outcomes held the canary, and the log saw this job's
    // hard stop and its failed record by code.
    assert!(units.sent().iter().all(|s| s.reply == CANARY));
    let lines = logs.lines();
    let job = format!("job={id}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("ZN-J714") && l.contains(&job) && l.contains("outcomes=")),
        "the failed record is logged by code and count: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("ZN-J705") && l.contains(&job)),
        "the hard stop is logged by code: {lines:?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("canary")),
        "outcome text reached the log"
    );
    Ok(())
}

/// A plain job that writes its run, says it started, and holds its writer slot until released.
#[derive(Debug, Clone, Default)]
struct Held {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl Handler for Held {
    fn run<'a>(&'a self, job: &'a Job, tx: &'a zn_sql::Tx) -> Running<'a> {
        Box::pin(async move {
            common::write_run(tx, job).await?;
            self.started.notify_one();
            self.release.notified().await;
            Ok(())
        })
    }
}

/// A record that asks to wait (`Failure::Later`) after its perform counts as a retry (#703, review):
/// the record rolls back, its tries run out (`ZN-J714`), the attempt stays spent, and on the job's
/// last attempt the lease's end buries it, so an effect is never repeated without bound.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_asks_to_wait_spends_its_attempt_and_is_buried_on_the_last() -> common::Result
{
    let t = setup().await?;
    let units = Units::new(Plan {
        record_later: true,
        ..Plan::default()
    });
    let w = worker(&t, &units, quick())?;
    let tx = t.db().begin(T1).await?;
    let mut job = NewJob::new(KIND, nothing(), RunAs::Role("test:sender".into()));
    job.max_attempts = 1;
    let id = enqueue(&tx, &job).await?.ok_or("the key was taken")?;
    tx.commit().await?;
    add_units(t.owner_url(), T1, id, 1, 2).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Abandoned)]);
    assert_eq!(
        units.record_calls.load(Ordering::SeqCst),
        usize::try_from(zn_jobs::RECORD_TRIES)?
    );
    assert_eq!(row(t.db(), T1, id).await?, ("running".to_owned(), 1, None));
    assert_eq!(done_units(t.db(), T1).await?, Vec::<i64>::new());
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let pass = w.pass(T1).await?;
    assert_eq!((pass.expired, pass.outcomes.len()), (1, 0));
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("dead", 1));
    assert!(
        error.as_deref().is_some_and(|e| e.starts_with("ZN-J704: ")),
        "{error:?}"
    );
    assert_eq!(units.sent().len(), 2, "performed once, never repeated");
    Ok(())
}

/// A claim that asks to wait (`Failure::Later`, #703): its transaction rolls back (no unit stays
/// claimed), nothing is performed, and the job is `ready` again after the wait with its attempt
/// given back.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_that_asks_to_wait_claims_nothing_and_gives_its_attempt_back() -> common::Result {
    let t = setup().await?;
    let units = Units::new(Plan {
        claim_later: Some(Duration::from_secs(60)),
        ..Plan::default()
    });
    let w = worker(&t, &units, quick())?;
    let id = job_with_units(&t, T1, 1, 2).await?;
    assert_eq!(w.pass(T1).await?.outcomes, [(id, Outcome::Later)]);
    assert_eq!(row(t.db(), T1, id).await?, ("ready".to_owned(), 0, None));
    assert!(units.sent().is_empty(), "nothing performed");
    assert_eq!(units.record_calls.load(Ordering::SeqCst), 0, "no record");
    assert_eq!(
        claimed_units(t.db(), T1, &format!("{id}-1")).await?,
        Vec::<i64>::new(),
        "the claim rolled back"
    );
    assert!(
        w.pass(T1).await?.outcomes.is_empty(),
        "not due for a minute"
    );
    Ok(())
}
