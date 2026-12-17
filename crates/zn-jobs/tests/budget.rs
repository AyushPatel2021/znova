//! Round-trip budgets of the worker (CLAUDE.md rule 17): a visit of a tenant with no job sends a
//! fixed number of statements, and each job adds the same fixed number (its transaction: BEGIN with
//! the tenant and the opening, the handler's write, the completion with COMMIT in one round trip),
//! whatever the number of jobs. The pass runs its jobs in its own task, so `measure` counts them. A tick sends the same
//! statements for one schedule as for fifty: the firings are enqueued in one statement and the new
//! states written in one.

mod common;

use common::{Act, Recorder, T1, T2, database, nothing, quick};
use zn_engine::cron::Cron;
use zn_jobs::{Handlers, NewJob, RunAs, Schedule, Worker, enqueue, tick};
use zn_sql::admin::Admin;
use zn_sql::query::TenantId;
use zn_testkit::{Budget, measure};

/// A visit with nothing to run: the tick (no schedules; 5 statements in 4 round trips) and the
/// lease's transaction, whose `BEGIN` with the tenant carries the one lease statement (the burial,
/// the plain and the effect jobs) in one round trip, then COMMIT (4 in 2; MR-5, 5 in 4 before).
const IDLE: Budget = Budget {
    statements: 9,
    round_trips: 6,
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
    let tx = worker_db.begin(T1).await?;
    for _ in 0..n {
        let job = NewJob::new("work", nothing(), RunAs::Role("test:worker".into()));
        enqueue(&tx, &job).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_visit_sends_a_fixed_count_and_each_job_adds_the_same() -> common::Result {
    let t = database().await?;
    let mut config = quick();
    config.per_tenant = Some(2);
    let handlers = Handlers::new().with("work", Recorder::new(Act::Succeed));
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
    // visit waits no more often than with one job.
    add(t.db(), 2).await?;
    let (pass, two) = measure(worker.pass(T1)).await;
    assert_eq!(pass?.outcomes.len(), 2);
    assert_eq!(
        two.statements,
        plus(IDLE, 2).statements,
        "a visit with two jobs: {two}"
    );
    assert!(
        two.round_trips <= one.round_trips,
        "two jobs waited more often than one: {two}, one job {one}"
    );
    Ok(())
}

/// A tick of new schedules: BEGIN with the tenant and the lock wait, the tick lock, the states, the
/// first firings written, COMMIT.
const TICK_NEW: Budget = Budget {
    statements: 6,
    round_trips: 5,
};

/// A tick of due schedules: as [`TICK_NEW`], and the busy kinds and the firings enqueued.
const TICK_DUE: Budget = Budget {
    statements: 8,
    round_trips: 7,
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
/// `test:send`: the visit as [`IDLE`] (9 statements in 6 round trips; the one lease statement
/// leases plain and effect kinds alike), the claim transaction 5 in 4 (BEGIN with the tenant and
/// the opening, the handler's select and update, COMMIT), the perform none, the record transaction
/// 5 in 3 (BEGIN, the handler's update, the completion with COMMIT; MR-5, 20 in 16 before).
const EFFECT_BUDGETS: &[(&str, Budget)] = &[(
    "test:send",
    Budget {
        statements: 19,
        round_trips: 13,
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
    let handlers = Handlers::new().with_effect("test:send", units);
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
