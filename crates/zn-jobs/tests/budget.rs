//! Round-trip budgets of the worker (CLAUDE.md rule 17): a visit of a tenant with no job sends a
//! fixed number of statements, and each job adds the same fixed number (its transaction: BEGIN with
//! the tenant and the opening, the handler's write, the completion with COMMIT in one round trip),
//! whatever the number of jobs. The pass runs its jobs in its own task, so `measure` counts them.
//! Jobs of one visit run side by side: two jobs kept in step ([`Lockstep`]) wait exactly as often
//! as one, a count no scheduling can move. A tick sends the same statements for one schedule as for
//! fifty: the firings are enqueued in one statement and the new states written in one.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Act, Recorder, T1, T2, database, nothing, quick, write_run};
use tokio::sync::Barrier;
use zn_engine::cron::Cron;
use zn_jobs::{Handler, Handlers, Job, NewJob, RunAs, Running, Schedule, Worker, enqueue, tick};
use zn_sql::Tx;
use zn_sql::admin::Admin;
use zn_sql::query::TenantId;
use zn_testkit::{Budget, measure};

/// A visit with nothing to run: the tick (no schedules; 5 statements in 2 round trips, #664: its
/// `BEGIN` with the tick lock and the states, then `COMMIT`; 5 in 4 before) and the lease's
/// transaction, whose `BEGIN` with the tenant carries the one lease statement (the burial, the plain
/// and the effect jobs) in one round trip, then COMMIT (4 in 2; MR-5, 5 in 4 before). 9 in 6 before
/// #664.
const IDLE: Budget = Budget {
    statements: 9,
    round_trips: 4,
};

/// What one job adds to a visit: its statements, and its round trips when it runs alone (BEGIN,
/// the handler's write, the completion and COMMIT together; MR-5, 4 round trips before).
const PER_JOB: Budget = Budget {
    statements: 5,
    round_trips: 3,
};

fn plus(base: Budget, jobs: u32) -> Budget {
    Budget {
        statements: base.statements + jobs * PER_JOB.statements,
        round_trips: base.round_trips + jobs * PER_JOB.round_trips,
    }
}

async fn add(worker_db: &zn_sql::Db, n: u32) -> common::Result {
    add_of(worker_db, "work", n).await
}

async fn add_of(worker_db: &zn_sql::Db, kind: &str, n: u32) -> common::Result {
    let tx = worker_db.begin(T1).await?;
    for _ in 0..n {
        let job = NewJob::new(kind, nothing(), RunAs::Role("test:worker".into()));
        enqueue(&tx, &job).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// On one thread (the default test runtime): the database's answers are read only when the visit's
/// task yields, so every request of one step is sent before any answer is read. On a pool of
/// threads a task preempted between sending a request and polling for its answer reads a whole
/// round trip in one poll, before the other job is polled at all, and no count can be pinned (the
/// two-job check failed 1 run in 20 under load that way, 2026-12-17).
#[tokio::test]
async fn a_visit_sends_a_fixed_count_and_each_job_adds_the_same() -> common::Result {
    let t = database().await?;
    let mut config = quick();
    config.per_tenant = Some(2);
    let handlers = Handlers::new()
        .with("work", Recorder::new(Act::Succeed))
        .with("step", Lockstep::new(2));
    let worker = Worker::new(t.db().clone(), handlers, vec![], config)?;
    // Warm the statement caches; the measured passes start from the same state.
    worker.pass(T1).await?;
    let (pass, sent) = measure(worker.pass(T1)).await;
    assert_eq!(pass?.outcomes.len(), 0);
    IDLE.check("a visit with no job", sent)?;
    add(t.db(), 1).await?;
    let (pass, one) = measure(worker.pass(T1)).await;
    assert_eq!(pass?.outcomes.len(), 1);
    plus(IDLE, 1).check("a visit with one job", one)?;
    // Two jobs run side by side: each adds its statements, but their round trips overlap, so the
    // visit waits exactly as often as with one job. Kept in step (`Lockstep`), so the count holds
    // whatever the order the database answers in (two jobs left to themselves overlap only as far
    // as their answers happen to come together); jobs run one after another would never pass the
    // first gate (the bound is a hang guard, nothing is timed). The one-poll overlap relies on this
    // test's current-thread runtime.
    add_of(t.db(), "step", 2).await?;
    let (pass, two) = tokio::time::timeout(Duration::from_secs(30), measure(worker.pass(T1)))
        .await
        .map_err(|_| "the two jobs of one visit never ran side by side")?;
    assert_eq!(pass?.outcomes.len(), 2);
    Budget {
        statements: plus(IDLE, 2).statements,
        round_trips: one.round_trips,
    }
    .check("a visit with two jobs in step", two)?;
    Ok(())
}

/// Two (or `n`) jobs kept in step: each waits for the others after its `BEGIN` and after its write,
/// so the requests of one step leave together and the next step starts only when all are answered.
/// The last job to reach a gate goes on at once and the others in the same or the next poll of the
/// pass, before its answer is read: one round trip per step. That holds on the current-thread test
/// runtime only, where no answer is read while the pass is being polled; on a pool of threads a
/// preempted poll can read a whole round trip before the other job goes on.
#[derive(Clone)]
struct Lockstep {
    begun: Arc<Barrier>,
    written: Arc<Barrier>,
}

impl Lockstep {
    fn new(n: usize) -> Self {
        Self {
            begun: Arc::new(Barrier::new(n)),
            written: Arc::new(Barrier::new(n)),
        }
    }
}

impl Handler for Lockstep {
    fn run<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Running<'a> {
        Box::pin(async move {
            self.begun.wait().await;
            write_run(tx, job).await?;
            self.written.wait().await;
            Ok(())
        })
    }
}

/// A tick of new schedules: BEGIN with the tenant and the lock wait, the tick lock and the states in
/// one round trip; the first firings written and COMMIT in the second (#664; 6 in 5 before).
const TICK_NEW: Budget = Budget {
    statements: 6,
    round_trips: 2,
};

/// A tick of due schedules: as [`TICK_NEW`], and the firings, their kinds checked for pending jobs in
/// the same statement, in the second round trip (#664; 8 in 7 before, the busy check a statement of
/// its own).
const TICK_DUE: Budget = Budget {
    statements: 7,
    round_trips: 2,
};

/// `n` every-minute schedules, each of its own kind (so none is skipped as busy).
fn schedules(n: usize) -> Vec<Schedule> {
    (0..n)
        .map(|i| Schedule {
            name: format!("sales:report_{i}"),
            cron_text: "* * * * *".into(),
            cron: Cron::parse("* * * * *").unwrap_or_else(|e| panic!("{e}")),
            job: NewJob::new(
                format!("sales:report_{i}"),
                nothing(),
                RunAs::Role("sales:manager".into()),
            ),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tick_sends_the_same_statements_for_one_schedule_and_for_fifty() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let mut sent = Vec::new();
    for (tenant, n) in [(T1, 1), (T2, 50)] {
        let list = schedules(n);
        let (first, new) = measure(tick(t.db(), tenant, &list)).await;
        let first = first?;
        assert!(first.ran && first.enqueued.is_empty(), "{first:?}");
        TICK_NEW.check(&format!("a first tick of {n}"), new)?;
        overdue(&owner, tenant).await?;
        let (due, fired) = measure(tick(t.db(), tenant, &list)).await;
        let due = due?;
        assert_eq!(due.enqueued.len(), n, "every due schedule fired: {due:?}");
        TICK_DUE.check(&format!("a due tick of {n}"), fired)?;
        sent.push((new, fired));
    }
    assert_eq!(sent[0], sent[1], "one schedule and fifty");
    Ok(())
}

/// Makes every schedule state of `tenant` due a minute ago, as the owner.
async fn overdue(owner: &Admin, tenant: TenantId) -> common::Result {
    owner
        .script(&format!(
            "UPDATE zn_job_schedule SET next_at = now() - interval '1 minute' WHERE tenant_id = {}",
            tenant.0
        ))
        .await?;
    Ok(())
}

// ── Effect jobs (mail M0-C1) ──

/// The statement budget of each effect kind the tests register: a visit that leases one job of it,
/// claims, performs (no statement) and records it. The same for 1 unit and for 100: claim and record
/// batch their units, never a statement per unit.
///
/// `test:send`: the visit as [`IDLE`] (9 statements in 4 round trips; the one lease statement
/// leases plain and effect kinds alike), the claim transaction 5 in 4 (BEGIN with the tenant and
/// the opening, the handler's select and update, COMMIT), the perform none, the record transaction
/// 5 in 3 (BEGIN, the handler's update, the completion with COMMIT; MR-5, 20 in 16 before; #664,
/// 19 in 13 before).
const EFFECT_BUDGETS: &[(&str, Budget)] = &[(
    "test:send",
    Budget {
        statements: 19,
        round_trips: 11,
    },
)];

/// A visit of a worker with plain and effect kinds that holds effect slots: one lease statement
/// takes both sets, so exactly [`IDLE`] (decisions 2.3 "Effect jobs"; MR-5: two leases pipelined
/// before, one statement more and, under load, a round trip more).
const IDLE_BOTH: Budget = IDLE;

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_with_both_kinds_sends_one_lease_statement() -> common::Result {
    let t = database().await?;
    let units = common::effect::Units::new(common::effect::Plan::default());
    let handlers = Handlers::new()
        .with_effect_keys(common::effect::keyer())
        .with("work", Recorder::new(Act::Succeed))
        .with_effect("test:send", units);
    let worker = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    // Warm the statement caches.
    worker.pass(T1).await?;
    let (pass, sent) = measure(worker.pass(T1)).await;
    assert_eq!(pass?.outcomes.len(), 0);
    IDLE_BOTH.check("an idle visit of a worker with both kinds", sent)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn every_effect_kind_has_a_budget_and_keeps_it_at_one_unit_and_at_a_hundred() -> common::Result
{
    let t = database().await?;
    common::effect::units_table(t.owner_url()).await?;
    let units = common::effect::Units::new(common::effect::Plan::default());
    let handlers = Handlers::new()
        .with_effect_keys(common::effect::keyer())
        .with_effect("test:send", units);
    let worker = Worker::new(t.db().clone(), handlers.clone(), vec![], quick())?;
    // Warm the statement caches.
    worker.pass(T1).await?;
    for kind in handlers.effect_kinds() {
        let Some((_, budget)) = EFFECT_BUDGETS.iter().find(|(k, _)| *k == kind) else {
            return Err(format!("the effect kind {kind:?} has no statement budget").into());
        };
        let mut sent = Vec::new();
        for (first, n) in [(1, 1), (1000, 100)] {
            let tx = t.db().begin(T1).await?;
            let job = NewJob::new(kind.clone(), nothing(), RunAs::Role("test:sender".into()));
            let id = enqueue(&tx, &job).await?.ok_or("key")?;
            tx.commit().await?;
            common::effect::add_units(t.owner_url(), T1, id, first, n).await?;
            let (pass, counts) = measure(worker.pass(T1)).await;
            assert_eq!(pass?.outcomes, [(id, zn_jobs::Outcome::Done)]);
            budget.check(&format!("an effect job of {kind} with {n} units"), counts)?;
            sent.push(counts);
        }
        assert_eq!(sent[0], sent[1], "1 unit and 100 units");
    }
    Ok(())
}

/// What a failed job adds to a visit: its transaction (BEGIN with the tenant and the opening, the
/// handler's write, ROLLBACK; 4 statements in 3 round trips), then its release in a transaction of
/// its own sent as one wave (BEGIN, the retry guarded by the lease token, COMMIT; 4 in 1, MR-5:
/// 4 in 3 before).
const PER_FAILED_JOB: Budget = Budget {
    statements: 8,
    round_trips: 4,
};

#[tokio::test]
async fn a_failed_job_is_released_in_one_round_trip() -> common::Result {
    let t = database().await?;
    let handlers = Handlers::new().with("work", Recorder::new(Act::Retry));
    let worker = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    // Warm the statement caches with a release of the same kind.
    add(t.db(), 1).await?;
    worker.pass(T1).await?;
    // The warm job is ready again at once (no backoff in `quick`); the measured pass takes it.
    let (pass, sent) = measure(worker.pass(T1)).await;
    assert_eq!(pass?.outcomes.len(), 1);
    Budget {
        statements: IDLE.statements + PER_FAILED_JOB.statements,
        round_trips: IDLE.round_trips + PER_FAILED_JOB.round_trips,
    }
    .check("a visit with one failed job", sent)?;
    Ok(())
}

/// A handler that asks to wait (`Failure::Later`, #703) costs what a failed job does: its
/// transaction rolled back, then its release (the wait, guarded by the lease token) in one wave.
#[tokio::test]
async fn a_waiting_job_is_released_in_one_round_trip_as_a_failed_one() -> common::Result {
    let t = database().await?;
    let wait = Recorder::new(Act::Later(Duration::from_secs(60)));
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", wait),
        vec![],
        quick(),
    )?;
    // Warm the statement caches with a wait of the same kind; that job is due a minute later, so
    // the measured pass takes only the new one.
    add(t.db(), 1).await?;
    worker.pass(T1).await?;
    add(t.db(), 1).await?;
    let (pass, sent) = measure(worker.pass(T1)).await;
    let outcomes = pass?.outcomes;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].1, zn_jobs::Outcome::Later);
    Budget {
        statements: IDLE.statements + PER_FAILED_JOB.statements,
        round_trips: IDLE.round_trips + PER_FAILED_JOB.round_trips,
    }
    .check("a visit with one waiting job", sent)?;
    Ok(())
}
