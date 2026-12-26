//! What a tenant's admission lets run (docs/decisions.md 2.3 "Admission"): a tenant admitted for
//! framework work only (held or suspended) runs framework upkeep and nothing else, whatever a kind's
//! name, so a `zn.*` kind registered as tenant work waits for its return, its schedule is marked
//! missed and fires once on admission; and a job runs as a user only when its kind loads the user
//! again, so the queue refuses every other user job and the worker buries one written past it.

mod common;

use std::sync::PoisonError;

use common::effect::{Active, Plan, Units, add_units, units_table};
use common::{Act, Recorder, T1, database, nothing, quick, row};
use zn_engine::cron::Cron;
use zn_jobs::{Admit, Handlers, NewJob, Outcome, RunAs, Schedule, Worker, enqueue, enqueue_caller};
use zn_sql::admin::Admin;
use zn_sql::query::TenantId;
use zn_sql::queue;
use zn_testkit::TestDb;

const UPKEEP: &str = "zn.test.upkeep";
const PURGE: &str = "zn.test.purge";
const COMPOSE: &str = "zn.test.compose";
const FETCH: &str = "zn.test.fetch";
const MODULE: &str = "test:work";

/// A reader for which user 4 acts.
fn active() -> Active {
    let active = Active::default();
    active
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(4);
    active
}

/// Enqueues `job` in `tenant` through the module path; its id.
async fn add(t: &TestDb, tenant: TenantId, job: &NewJob) -> common::Result<i64> {
    let tx = t.db().begin(tenant).await?;
    let id = enqueue(&tx, job).await?.ok_or("the key was taken")?;
    tx.commit().await?;
    Ok(id)
}

/// A row written past the queue's checks (by an older release, or by hand) run as `user`; its id.
async fn smuggle(t: &TestDb, tenant: TenantId, kind: &str, user: i64) -> common::Result<i64> {
    let tx = t.db().begin(tenant).await?;
    let id = queue::enqueue(
        &tx,
        &queue::Enqueue {
            kind: kind.into(),
            payload: nothing(),
            run_as_user: Some(user),
            run_as_role: None,
            max_attempts: 5,
            delay_secs: 0,
            idempotency_key: None,
        },
    )
    .await?
    .ok_or("not enqueued")?;
    tx.commit().await?;
    Ok(id)
}

/// Passes `tenant` under `admit` until a pass runs nothing; every outcome, sorted by job id.
async fn drain(w: &Worker, tenant: TenantId, admit: Admit) -> common::Result<Vec<(i64, Outcome)>> {
    let mut all = Vec::new();
    for _ in 0..10 {
        let outcomes = w.pass_admitted(tenant, admit).await?.outcomes;
        if outcomes.is_empty() {
            all.sort_unstable_by_key(|o: &(i64, Outcome)| o.0);
            return Ok(all);
        }
        all.extend(outcomes);
    }
    Err("the passes never ran dry".into())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tenant_admitted_for_framework_work_only_leases_upkeep_and_no_other_shape()
-> common::Result {
    let t = database().await?;
    units_table(t.owner_url()).await?;
    let units = Units::new(Plan::default());
    let upkeep = Recorder::new(Act::Succeed);
    let purge = Recorder::new(Act::Succeed);
    let module = Recorder::new(Act::Succeed);
    // One kind of each shape: upkeep, a `zn.*` kind marked tenant work, a caller-carrying kind, an
    // effect kind and a module kind.
    let handlers = Handlers::new()
        .with_effect_keys(common::effect::keyer())
        .with(UPKEEP, upkeep.clone())
        .with_tenant_work(PURGE, purge.clone())
        .with_caller(COMPOSE, Recorder::new(Act::Succeed))
        .with_effect(FETCH, units.clone())
        .with(MODULE, module.clone())
        .with_callers(active());
    let w = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    let swept = add(&t, T1, &NewJob::new(UPKEEP, nothing(), RunAs::Framework)).await?;
    let purged = add(&t, T1, &NewJob::new(PURGE, nothing(), RunAs::Framework)).await?;
    let tx = t.db().begin(T1).await?;
    let composed = enqueue_caller(&tx, &NewJob::new(COMPOSE, nothing(), RunAs::User(4)))
        .await?
        .ok_or("key")?;
    tx.commit().await?;
    let fetched = add(&t, T1, &NewJob::new(FETCH, nothing(), RunAs::Framework)).await?;
    add_units(t.owner_url(), T1, fetched, 1, 1).await?;
    let worked = add(
        &t,
        T1,
        &NewJob::new(MODULE, nothing(), RunAs::Role("test:worker".into())),
    )
    .await?;
    // Held or suspended: the upkeep runs (the happy path of the same passes), nothing else.
    assert_eq!(
        drain(&w, T1, Admit::FrameworkOnly).await?,
        [(swept, Outcome::Done)]
    );
    for id in [purged, composed, fetched, worked] {
        assert_eq!(row(t.db(), T1, id).await?.0, "ready", "job {id}");
    }
    assert!(purge.started().is_empty() && module.started().is_empty());
    assert_eq!(units.sent(), Vec::new());
    // Admitted again, every one of them runs.
    let mut want = vec![
        (purged, Outcome::Done),
        (composed, Outcome::Done),
        (fetched, Outcome::Done),
        (worked, Outcome::Done),
    ];
    want.sort_unstable_by_key(|o| o.0);
    assert_eq!(drain(&w, T1, Admit::All).await?, want);
    assert_eq!(purge.started(), [purged]);
    Ok(())
}

fn schedule(name: &str, kind: &str) -> Schedule {
    Schedule {
        name: name.into(),
        cron_text: "* * * * *".into(),
        cron: Cron::parse("* * * * *").unwrap_or_else(|e| panic!("{e}")),
        job: NewJob::new(kind, nothing(), RunAs::Framework),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tenant_work_schedule_is_missed_while_held_and_fires_once_on_admission() -> common::Result
{
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let purge = Recorder::new(Act::Succeed);
    let handlers = Handlers::new()
        .with(UPKEEP, Recorder::new(Act::Succeed))
        .with_tenant_work(PURGE, purge.clone());
    let schedules = vec![schedule("zn:upkeep", UPKEEP), schedule("zn:purge", PURGE)];
    let w = Worker::new(t.db().clone(), handlers, schedules, quick())?;
    // The first pass computes the next firings and fires nothing.
    w.pass_admitted(T1, Admit::FrameworkOnly).await?;
    let overdue = "UPDATE zn_job_schedule SET next_at = timestamptz '2026-01-01 00:00:00+00' \
                   - interval '1 minute' WHERE tenant_id = 1";
    owner.script(overdue).await?;
    let held = w.pass_admitted(T1, Admit::FrameworkOnly).await?;
    let [fired] = held.ticked.enqueued.as_slice() else {
        return Err(format!("the upkeep schedule fires alone: {held:?}").into());
    };
    assert_eq!(held.outcomes, [(*fired, Outcome::Done)]);
    assert_eq!(held.ticked.skipped, ["zn:purge"]);
    let tx = t.db().begin(T1).await?;
    let states = queue::schedules(&tx).await?;
    tx.rollback().await?;
    let mut missed: Vec<(&str, bool)> =
        states.iter().map(|s| (s.name.as_str(), s.missed)).collect();
    missed.sort_unstable();
    assert_eq!(missed, [("zn:purge", true), ("zn:upkeep", false)]);
    assert!(purge.started().is_empty(), "nothing of it ran while held");
    // Released: due now, so the next admitted pass fires it once and runs it.
    let tx = t.db().begin(T1).await?;
    assert_eq!(queue::wake_missed(&tx).await?, 1);
    tx.commit().await?;
    let released = w.pass_admitted(T1, Admit::All).await?;
    let [purged] = released.ticked.enqueued.as_slice() else {
        return Err(format!("the purge schedule fires once: {released:?}").into());
    };
    assert_eq!(released.outcomes, [(*purged, Outcome::Done)]);
    assert_eq!(purge.started(), [*purged]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_runs_as_a_user_only_when_its_kind_loads_the_user_again() -> common::Result {
    let t = database().await?;
    let module = Recorder::new(Act::Succeed);
    let upkeep = Recorder::new(Act::Succeed);
    let compose_runs = Recorder::new(Act::Succeed);
    let handlers = Handlers::new()
        .with(MODULE, module.clone())
        .with(UPKEEP, upkeep.clone())
        .with_caller(COMPOSE, compose_runs.clone())
        .with_callers(active());
    let w = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    // The module path refuses a user job of every kind: a module kind runs as a role (`ZN-J707`),
    // and a framework kind run as a user is the host's to enqueue (`ZN-J716`).
    for (kind, code) in [
        (MODULE, "ZN-J707: "),
        (UPKEEP, "ZN-J716: "),
        (COMPOSE, "ZN-J716: "),
    ] {
        let tx = t.db().begin(T1).await?;
        let refused = enqueue(&tx, &NewJob::new(kind, nothing(), RunAs::User(4)))
            .await
            .map_err(|e| e.to_string());
        tx.rollback().await?;
        assert!(
            refused.as_ref().is_err_and(|e| e.starts_with(code)),
            "{kind}: {refused:?}"
        );
    }
    // Rows written past those checks are buried by the worker, never run: neither kind loads the
    // user again. The caller-carrying kind runs as its user, loaded again.
    let as_module = smuggle(&t, T1, MODULE, 4).await?;
    let as_upkeep = smuggle(&t, T1, UPKEEP, 4).await?;
    let tx = t.db().begin(T1).await?;
    let composed = enqueue_caller(&tx, &NewJob::new(COMPOSE, nothing(), RunAs::User(4)))
        .await?
        .ok_or("key")?;
    tx.commit().await?;
    let mut want = vec![
        (as_module, Outcome::Buried),
        (as_upkeep, Outcome::Buried),
        (composed, Outcome::Done),
    ];
    want.sort_unstable_by_key(|o| o.0);
    assert_eq!(drain(&w, T1, Admit::All).await?, want);
    for id in [as_module, as_upkeep] {
        let (state, _, error) = row(t.db(), T1, id).await?;
        assert_eq!(state, "dead", "job {id}");
        assert!(
            error.as_deref().is_some_and(|e| e.starts_with("ZN-J707: ")),
            "job {id}: {error:?}"
        );
    }
    assert!(module.started().is_empty() && upkeep.started().is_empty());
    assert_eq!(compose_runs.started(), [composed]);
    Ok(())
}

// ── a release ends the barren skip of a held tenant (#732) ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tenant_backed_off_while_held_runs_its_job_on_the_next_round_after_its_release()
-> common::Result {
    let t = database().await?;
    common::across(&t).await?;
    let module = Recorder::new(Act::Succeed);
    // A poll of an hour and a longest skip of an hour: only wakes start rounds, and a job its skip
    // held back would wait an hour.
    let mut config = quick();
    config.poll = std::time::Duration::from_hours(1);
    config.barren_max = zn_jobs::MAX_BARREN_SKIP;
    let w = Worker::new(
        t.db().clone(),
        Handlers::new().with(MODULE, module.clone()),
        vec![],
        config,
    )?;
    let job = NewJob::new(MODULE, nothing(), RunAs::Role("test:worker".into()));
    let id = add(&t, T1, &job).await?;
    let listing = common::Listing::new(t.db(), true);
    let drive = async {
        // Held: nothing leases its module job, so its first visit is barren and the rounds after it
        // skip it, backed off.
        common::skips(&w, 5.0).await?;
        assert_eq!(row(t.db(), T1, id).await?.0, "ready");
        assert_eq!(module.started(), Vec::<i64>::new());
        // Released: listed with the same one due job under another admission, so the next round
        // visits it and the job runs, never waiting out its skip.
        listing
            .held
            .store(false, std::sync::atomic::Ordering::SeqCst);
        common::done(&w, t.db(), T1, id).await?;
        assert_eq!(module.started(), [id]);
        Ok(())
    };
    Box::pin(common::serve_while(&w, &listing, Box::pin(drive))).await?;
    Ok(())
}
