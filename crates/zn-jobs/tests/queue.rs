//! The queue against Postgres as `zn_app` (docs/decisions.md 2.3): two workers never run one job, a
//! lease that runs out lets another worker run the job and the late one rolls back, failures retry
//! with backoff and end `dead` at the attempt limit, a panic is left to its lease, keys enqueue once,
//! and tenants stay apart; the purge's index (`jobs-0003-purge`) upgrades a queue of the previous
//! release; a lease buries at most its bound of expired last attempts and the next lease continues;
//! the drop of the state index (`jobs-0009-drop-state-ix`) upgrades a queue of the previous release.

mod common;

use std::time::Duration;

use common::{Act, Recorder, T1, T2, database, nothing, quick, row, runs};
use zn_jobs::{Handlers, NewJob, Outcome, RunAs, Worker, enqueue};
use zn_sql::admin::Admin;
use zn_sql::queue;
use zn_sql::{Db, DbConfig};

async fn add(db: &Db, tenant: zn_sql::query::TenantId, job: &NewJob) -> common::Result<i64> {
    let tx = db.begin(tenant).await?;
    let id = enqueue(&tx, job).await?;
    tx.commit().await?;
    id.ok_or_else(|| "the key was taken".into())
}

fn job(kind: &str) -> NewJob {
    NewJob::new(kind, nothing(), RunAs::Role("test:worker".into()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_workers_never_run_one_job() -> common::Result {
    let t = database().await?;
    let mut ids = Vec::new();
    for _ in 0..40 {
        ids.push(add(t.db(), T1, &job("work")).await?);
    }
    let recorder = Recorder::new(Act::Slow(Duration::from_millis(20)));
    let mut config = quick();
    config.per_tenant = Some(5);
    let mut workers = Vec::new();
    for _ in 0..2 {
        // Each worker on its own connections, like two processes.
        let mut c = DbConfig::new(t.app_url().to_owned());
        c.writers = 8;
        let db = Db::connect(&c).await?;
        let handlers = Handlers::new().with("work", recorder.clone());
        workers.push(Worker::new(db, handlers, vec![], config)?);
    }
    let mut passes = 0;
    while runs(t.db(), T1).await?.len() < ids.len() && passes < 40 {
        let (a, b) = tokio::join!(workers[0].pass(T1), workers[1].pass(T1));
        let (a, b) = (a?, b?);
        // A job one worker leased is never in the other's lease of the same moment.
        for (id, _) in &a.outcomes {
            assert!(
                !b.outcomes.iter().any(|(other, _)| other == id),
                "job {id} leased twice"
            );
        }
        passes += 1;
    }
    assert_eq!(recorder.started(), ids, "every job started exactly once");
    assert_eq!(
        runs(t.db(), T1).await?,
        ids,
        "every job committed exactly once"
    );
    for id in ids {
        assert_eq!(row(t.db(), T1, id).await?.0, "done");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_that_runs_out_lets_the_job_run_again_and_the_late_worker_rolls_back()
-> common::Result {
    let t = database().await?;
    let id = add(t.db(), T1, &job("work")).await?;
    // A worker that leases and then disappears (a crash): one-second lease, never completed.
    let tx = t.db().begin(T1).await?;
    let lost = plain(&tx, 1, Duration::from_secs(1), &["work".to_owned()]).await?;
    tx.commit().await?;
    let old = lost
        .first()
        .map(|l| l.token.clone())
        .ok_or("nothing leased")?;
    let recorder = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", recorder.clone()),
        vec![],
        quick(),
    )?;
    let early = worker.pass(T1).await?;
    assert!(early.outcomes.is_empty(), "a live lease is never taken");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let pass = worker.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Done)]);
    assert_eq!(
        row(t.db(), T1, id).await?,
        ("done".into(), 2, None),
        "the second attempt"
    );
    // The first worker comes back: its lease is gone, so its completion matches nothing.
    let tx = t.db().begin(T1).await?;
    assert!(!queue::complete(&tx, id, &old).await?);
    assert!(!queue::retry(&tx, id, &old, 0, "late").await?);
    assert!(!queue::bury(&tx, id, &old, "late").await?);
    tx.rollback().await?;
    Ok(())
}

/// A handler whose lease is taken from it while it runs: its work rolls back.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_whose_lease_was_lost_while_running_commits_nothing() -> common::Result {
    let t = database().await?;
    let id = add(t.db(), T1, &job("work")).await?;
    let recorder = Recorder::new(Act::Slow(Duration::from_millis(400)));
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", recorder),
        vec![],
        quick(),
    )?;
    let owner = Admin::connect(t.owner_url()).await?;
    let steal = async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        owner
            .script("UPDATE zn_job SET lease_token = 'someone-else'")
            .await
    };
    let (pass, stolen) = tokio::join!(worker.pass(T1), steal);
    stolen?;
    assert_eq!(pass?.outcomes, [(id, Outcome::LeaseLost)]);
    assert!(runs(t.db(), T1).await?.is_empty(), "the run rolled back");
    assert_eq!(
        row(t.db(), T1, id).await?.0,
        "running",
        "left to the lease holder"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_retry_then_end_dead_at_the_attempt_limit() -> common::Result {
    let t = database().await?;
    let mut flaky = job("flaky");
    flaky.max_attempts = 3;
    let id = add(t.db(), T1, &flaky).await?;
    let never = add(t.db(), T1, &job("broken")).await?;
    let orphan = add(t.db(), T1, &job("nobody")).await?;
    let handlers = Handlers::new()
        .with("flaky", Recorder::new(Act::Retry))
        .with("broken", Recorder::new(Act::Never));
    let worker = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    let first = worker.pass(T1).await?;
    assert_eq!(
        first.outcomes,
        [(id, Outcome::Retried), (never, Outcome::Buried)],
        "a kind without a handler here is left to the worker that has one"
    );
    let second = worker.pass(T1).await?;
    assert_eq!(second.outcomes, [(id, Outcome::Retried)]);
    let third = worker.pass(T1).await?;
    assert_eq!(third.outcomes, [(id, Outcome::Buried)]);
    assert!(
        worker.pass(T1).await?.outcomes.is_empty(),
        "a dead job is never leased"
    );
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("dead", 3));
    assert_eq!(error.as_deref(), Some("ZN-J703: attempt 3 failed"));
    assert!(runs(t.db(), T1).await?.is_empty(), "failed runs roll back");
    let (state, attempts, error) = row(t.db(), T1, never).await?;
    assert_eq!((state.as_str(), attempts), ("dead", 1), "never retried");
    assert_eq!(error.as_deref(), Some("ZN-J703: job 2 cannot run"));
    assert_eq!(row(t.db(), T1, orphan).await?, ("ready".into(), 0, None));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_waits_for_its_backoff_and_a_slow_job_times_out() -> common::Result {
    let t = database().await?;
    let id = add(t.db(), T1, &job("flaky")).await?;
    let mut config = quick();
    config.first_retry = Duration::from_secs(60);
    config.max_retry = Duration::from_secs(60);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("flaky", Recorder::new(Act::Retry)),
        vec![],
        config,
    )?;
    assert_eq!(worker.pass(T1).await?.outcomes, [(id, Outcome::Retried)]);
    // Full jitter: the wait is drawn from zero to the window (a minute), in whole seconds, so it is
    // always inside the window and is zero in about one run of sixty. A job due later is not leased.
    let owner = Admin::connect(t.owner_url()).await?;
    let due_within = |at: &str| {
        format!(
            "DO $$ BEGIN IF (SELECT run_at FROM zn_job WHERE id = {id}) > now() + interval '{at}' \
             THEN RAISE EXCEPTION 'later'; END IF; END $$"
        )
    };
    owner.script(&due_within("60 seconds")).await?;
    let later = owner.script(&due_within("1 second")).await.is_err();
    if later {
        assert!(
            worker.pass(T1).await?.outcomes.is_empty(),
            "not due before its backoff"
        );
    }
    let slow = add(t.db(), T2, &job("slow")).await?;
    let mut config = quick();
    config.lease = Duration::from_millis(1200);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("slow", Recorder::new(Act::Slow(Duration::from_secs(5)))),
        vec![],
        config,
    )?;
    assert_eq!(worker.pass(T2).await?.outcomes, [(slow, Outcome::Retried)]);
    let error = row(t.db(), T2, slow).await?.2.unwrap_or_default();
    assert!(error.starts_with("ZN-J705: "), "{error}");
    assert_eq!(runs(t.db(), T2).await?.len(), 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_that_runs_out_on_the_last_attempt_buries_the_job() -> common::Result {
    let t = database().await?;
    let mut once = job("work");
    once.max_attempts = 1;
    let id = add(t.db(), T1, &once).await?;
    let tx = t.db().begin(T1).await?;
    assert_eq!(
        plain(&tx, 1, Duration::from_secs(1), &["work".to_owned()])
            .await?
            .len(),
        1
    );
    tx.commit().await?;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", Recorder::new(Act::Succeed)),
        vec![],
        quick(),
    )?;
    let pass = worker.pass(T1).await?;
    assert_eq!((pass.expired, pass.outcomes.len()), (1, 0));
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("dead", 1));
    assert_eq!(
        error.as_deref(),
        Some("ZN-J704: the lease ran out on the last attempt")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_enqueue_once_and_tenants_stay_apart() -> common::Result {
    let t = database().await?;
    let keyed = job("work").key("monthly-close");
    let first = add(t.db(), T1, &keyed).await?;
    let tx = t.db().begin(T1).await?;
    assert_eq!(enqueue(&tx, &keyed).await?, None, "the key is taken");
    tx.commit().await?;
    // The same key in another tenant is another job.
    let other = add(t.db(), T2, &keyed).await?;
    assert_ne!(first, other);
    let recorder = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", recorder.clone()),
        vec![],
        quick(),
    )?;
    assert_eq!(worker.pass(T1).await?.outcomes, [(first, Outcome::Done)]);
    assert_eq!(
        recorder.started(),
        [first],
        "tenant 2's job waits for its own pass"
    );
    assert!(
        row(t.db(), T1, other).await.is_err(),
        "row-level security hides tenant 2's row"
    );
    assert_eq!(row(t.db(), T2, other).await?.0, "ready");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn finished_jobs_are_purged_after_their_retention() -> common::Result {
    let t = database().await?;
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", Recorder::new(Act::Succeed)),
        vec![],
        quick(),
    )?;
    let old = add(t.db(), T1, &job("work")).await?;
    let new = add(t.db(), T1, &job("work")).await?;
    worker.pass(T1).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(&format!(
            "UPDATE zn_job SET finished_at = now() - interval '8 days' WHERE id = {old}"
        ))
        .await?;
    // Kept 200 hours, the job finished 192 hours ago stays; kept the default week, it goes.
    let tx = t.db().begin(T1).await?;
    let longer = zn_jobs::SweepConfig {
        keep_done: Duration::from_hours(200),
        ..zn_jobs::SweepConfig::default()
    };
    assert_eq!(zn_jobs::purge_page(&tx, &longer).await?, 0);
    assert_eq!(
        zn_jobs::purge_page(&tx, &zn_jobs::SweepConfig::default()).await?,
        1
    );
    tx.commit().await?;
    assert!(row(t.db(), T1, old).await.is_err());
    assert_eq!(row(t.db(), T1, new).await?.0, "done");
    // One page at a time: a page and one due jobs leave one for the next page.
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at, state, finished_at) \
             SELECT 1, 'work', '{}', 3, now(), 'done', now() - interval '8 days' \
             FROM generate_series(1, 101)",
        )
        .await?;
    let page = zn_jobs::SweepConfig {
        page: zn_jobs::MIN_SWEEP_PAGE,
        ..zn_jobs::SweepConfig::default()
    };
    let tx = t.db().begin(T1).await?;
    assert_eq!(zn_jobs::purge_page(&tx, &page).await?, 100);
    assert_eq!(zn_jobs::purge_page(&tx, &page).await?, 1);
    assert_eq!(zn_jobs::purge_page(&tx, &page).await?, 0);
    tx.commit().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panicking_job_commits_nothing_and_runs_again_once_its_lease_runs_out() -> common::Result
{
    let t = database().await?;
    let id = add(t.db(), T1, &job("work")).await?;
    let config = zn_jobs::Config {
        lease: Duration::from_secs(1),
        ..quick()
    };
    let panicking = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", Recorder::new(Act::Panic)),
        vec![],
        config,
    )?;
    assert_eq!(
        panicking.pass(T1).await?.outcomes,
        [(id, Outcome::Abandoned)]
    );
    assert_eq!(
        runs(t.db(), T1).await?,
        Vec::<i64>::new(),
        "the run rolled back"
    );
    let (state, attempts, _) = row(t.db(), T1, id).await?;
    assert_eq!(
        (state.as_str(), attempts),
        ("running", 1),
        "left to its lease"
    );
    let recorder = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", recorder.clone()),
        vec![],
        config,
    )?;
    assert!(
        worker.pass(T1).await?.outcomes.is_empty(),
        "the lease holds"
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(worker.pass(T1).await?.outcomes, [(id, Outcome::Done)]);
    assert_eq!(runs(t.db(), T1).await?, [id]);
    assert_eq!(row(t.db(), T1, id).await?.1, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn framework_kinds_run_as_the_framework_and_a_mismatch_is_buried() -> common::Result {
    let t = database().await?;
    let tx = t.db().begin(T1).await?;
    // A framework kind run as a user carries its caller: only the host enqueues it (`ZN-J716`).
    for (bad, code) in [
        (
            NewJob::new("zn.work", nothing(), RunAs::Role("test:worker".into())),
            "ZN-J707: ",
        ),
        (
            NewJob::new("zn.work", nothing(), RunAs::User(3)),
            "ZN-J716: ",
        ),
        (
            NewJob::new("work", nothing(), RunAs::Framework),
            "ZN-J707: ",
        ),
    ] {
        let refused = enqueue(&tx, &bad).await.map_err(|e| e.to_string());
        assert!(
            refused.as_ref().is_err_and(|e| e.starts_with(code)),
            "{bad:?}: {refused:?}"
        );
    }
    // A row written past the check (by an older release, or by hand) is buried, never run.
    let smuggled = queue::enqueue(
        &tx,
        &queue::Enqueue {
            kind: "zn.work".into(),
            payload: nothing(),
            run_as_user: None,
            run_as_role: Some("test:worker".into()),
            max_attempts: 5,
            delay_secs: 0,
            idempotency_key: None,
        },
    )
    .await?
    .ok_or("not enqueued")?;
    let framework = enqueue(&tx, &NewJob::new("zn.work", nothing(), RunAs::Framework))
        .await?
        .ok_or("not enqueued")?;
    tx.commit().await?;
    let recorder = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("zn.work", recorder.clone()),
        vec![],
        quick(),
    )?;
    let pass = worker.pass(T1).await?;
    assert_eq!(
        pass.outcomes,
        [(smuggled, Outcome::Buried), (framework, Outcome::Done)]
    );
    assert_eq!(recorder.started(), [framework]);
    let error = row(t.db(), T1, smuggled).await?.2.unwrap_or_default();
    assert!(error.starts_with("ZN-J707: kind \"zn.work\""), "{error}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_never_takes_more_than_its_limit() -> common::Result {
    // Regression (a CI flake in deadline.rs): as `UPDATE ... WHERE id IN (SELECT ... LIMIT n FOR
    // UPDATE SKIP LOCKED)`, a plan that ran the subquery again per row skipped the rows the statement
    // had just updated and leased more than `n`. The candidates are now read once.
    let t = database().await?;
    for _ in 0..30 {
        add(t.db(), T1, &job("work")).await?;
        add(t.db(), T1, &job("other")).await?;
    }
    let kinds = ["work".to_owned(), "other".to_owned()];
    let lease = |limit| {
        let db = t.db().clone();
        let kinds = kinds.clone();
        async move {
            let tx = db.begin(T1).await?;
            let rows = plain(&tx, limit, Duration::from_secs(60), &kinds).await?;
            tx.commit().await?;
            Ok::<_, zn_sql::DbError>(rows)
        }
    };
    let mut leased = 0;
    for limit in [1, 2, 3, 1, 5, 1] {
        let rows = lease(limit).await?;
        assert_eq!(rows.len(), usize::try_from(limit)?, "{rows:?}");
        // Lease order: oldest first, whatever the kind.
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(ids, sorted);
        leased += rows.len();
    }
    // Every job not leased above is still there to lease, so none was taken unseen.
    assert_eq!(lease(100).await?.len(), 60 - leased);
    assert!(lease(100).await?.is_empty(), "live leases are never taken");
    Ok(())
}

fn keyed(kind: &str, key: Option<&str>, payload: serde_json::Value) -> queue::Enqueue {
    queue::Enqueue {
        kind: kind.into(),
        payload,
        run_as_user: None,
        run_as_role: Some("test:worker".into()),
        max_attempts: 5,
        delay_secs: 0,
        idempotency_key: key.map(Into::into),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_statement_enqueues_many_as_row_by_row() -> common::Result {
    let t = database().await?;
    let tx = t.db().begin(T1).await?;
    assert!(
        queue::enqueue_all(&tx, &[]).await?.is_empty(),
        "nothing sent"
    );
    let held = queue::enqueue(&tx, &keyed("work", Some("held"), nothing()))
        .await?
        .ok_or("not enqueued")?;
    let ids = queue::enqueue_all(
        &tx,
        &[
            // A key the tenant holds adds nothing; a key listed twice is added once.
            keyed("work", Some("held"), nothing()),
            keyed("work", Some("twice"), nothing()),
            keyed("work", Some("twice"), nothing()),
            // A JSON null payload stays one (the column is NOT NULL); no key adds every time.
            keyed("work", None, serde_json::Value::Null),
            keyed("other", None, serde_json::json!({"n": 1})),
        ],
    )
    .await?;
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert!(ids.is_sorted() && !ids.contains(&held), "{ids:?}");
    tx.commit().await?;
    let recorder = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new()
            .with("work", recorder.clone())
            .with("other", recorder.clone()),
        vec![],
        quick(),
    )?;
    let mut ran = Vec::new();
    for _ in 0..4 {
        ran.extend(worker.pass(T1).await?.outcomes);
    }
    assert_eq!(ran.len(), 4, "{ran:?}");
    assert!(ran.iter().all(|(_, o)| *o == Outcome::Done), "{ran:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn one_statement_writes_many_schedule_states_the_last_of_a_name_wins() -> common::Result {
    let t = database().await?;
    let tx = t.db().begin(T1).await?;
    let st = |name: &str, next_at: i64, missed: bool| queue::ScheduleState {
        name: name.into(),
        cron: "* * * * *".into(),
        next_at,
        missed,
    };
    queue::set_schedules(&tx, &[]).await?;
    queue::set_schedules(
        &tx,
        &[st("a", 100, false), st("b", 200, true), st("a", 300, true)],
    )
    .await?;
    // An existing state is updated.
    queue::set_schedules(&tx, &[st("b", 400, false)]).await?;
    let mut states = queue::schedules(&tx).await?;
    tx.commit().await?;
    states.sort_by(|x, y| x.name.cmp(&y.name));
    assert_eq!(states, [st("a", 300, true), st("b", 400, false)]);
    Ok(())
}

// ── One lease statement for plain and effect kinds, finishes with the commit (MR-5) ──

/// Up to `limit` plain jobs of `kinds` (no effect kinds), as a worker without effect kinds leases.
async fn plain(
    tx: &zn_sql::Tx,
    limit: u32,
    lease: Duration,
    kinds: &[String],
) -> Result<Vec<queue::Leased>, zn_sql::DbError> {
    let ask = queue::Ask {
        limit,
        kinds,
        effect_limit: 0,
        effect_kinds: &[],
        lease,
        bury: zn_jobs::BURY_PAGE,
        unhandled: None,
        park: false,
    };
    Ok(queue::lease(tx, &ask).await?.jobs)
}

#[tokio::test(flavor = "multi_thread")]
async fn one_lease_takes_plain_and_effect_jobs_each_within_its_own_limit() -> common::Result {
    let t = database().await?;
    let mut work = Vec::new();
    let mut mail = Vec::new();
    for _ in 0..3 {
        work.push(add(t.db(), T1, &job("work")).await?);
        mail.push(add(t.db(), T1, &job("mail")).await?);
    }
    let lease = Duration::from_secs(60);
    let (plain_kinds, effect_kinds) = (["work".to_owned()], ["mail".to_owned()]);
    let tx = t.db().begin(T1).await?;
    let got = queue::lease(
        &tx,
        &queue::Ask {
            limit: 2,
            kinds: &plain_kinds,
            effect_limit: 1,
            effect_kinds: &effect_kinds,
            lease,
            bury: zn_jobs::BURY_PAGE,
            unhandled: None,
            park: false,
        },
    )
    .await?;
    tx.commit().await?;
    // Each set in lease order (oldest first), within its own limit: an effect job never takes a
    // plain job's place, nor the other way round.
    let ids = |l: &[queue::Leased]| l.iter().map(|j| j.id).collect::<Vec<_>>();
    assert_eq!(ids(&got.jobs), work[..2]);
    assert_eq!(ids(&got.effects), mail[..1]);
    assert_eq!(got.expired, 0);
    assert!(got.jobs.iter().chain(&got.effects).all(|j| j.attempts == 1));
    // Limits of 0 lease nothing (a stopping worker's visit, a tenant at its share).
    let tx = t.db().begin(T1).await?;
    let none = queue::lease(
        &tx,
        &queue::Ask {
            limit: 0,
            kinds: &plain_kinds,
            effect_limit: 0,
            effect_kinds: &effect_kinds,
            lease,
            bury: zn_jobs::BURY_PAGE,
            unhandled: None,
            park: false,
        },
    )
    .await?;
    tx.commit().await?;
    assert_eq!(none, queue::Leases::default());
    // A next lease takes the rest of each set, the leased ones skipped.
    let tx = t.db().begin(T1).await?;
    let rest = queue::lease(
        &tx,
        &queue::Ask {
            limit: 5,
            kinds: &plain_kinds,
            effect_limit: 5,
            effect_kinds: &effect_kinds,
            lease,
            bury: zn_jobs::BURY_PAGE,
            unhandled: None,
            park: false,
        },
    )
    .await?;
    tx.commit().await?;
    assert_eq!(ids(&rest.jobs), work[2..]);
    assert_eq!(ids(&rest.effects), mail[1..]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lease_buries_expired_last_attempts_in_the_same_statement() -> common::Result {
    let t = database().await?;
    let mut once = job("work");
    once.max_attempts = 1;
    let id = add(t.db(), T1, &once).await?;
    let kinds = ["work".to_owned()];
    let tx = t.db().begin(T1).await?;
    assert_eq!(
        plain(&tx, 1, Duration::from_secs(1), &kinds).await?.len(),
        1
    );
    tx.commit().await?;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    // Even a lease that takes nothing buries it: the burial is part of every lease.
    let tx = t.db().begin(T1).await?;
    let got = queue::lease(
        &tx,
        &queue::Ask {
            limit: 0,
            kinds: &kinds,
            effect_limit: 0,
            effect_kinds: &[],
            lease: Duration::from_secs(1),
            bury: zn_jobs::BURY_PAGE,
            unhandled: None,
            park: false,
        },
    )
    .await?;
    tx.commit().await?;
    assert_eq!(got.expired, 1);
    assert!(got.jobs.is_empty() && got.effects.is_empty());
    let (state, attempts, error) = row(t.db(), T1, id).await?;
    assert_eq!((state.as_str(), attempts), ("dead", 1));
    assert!(error.is_some_and(|e| e.starts_with("ZN-J704: ")));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_completion_with_its_commit_rolls_back_unless_the_lease_is_its_own() -> common::Result {
    use zn_sql::query::{Insert, Value};
    use zn_sql::{End, Ident, Item, Wave};
    let t = database().await?;
    let id = add(t.db(), T1, &job("work")).await?;
    let tx = t.db().begin(T1).await?;
    let leased = plain(&tx, 1, Duration::from_secs(60), &["work".to_owned()]).await?;
    tx.commit().await?;
    let token = leased.first().map(|l| l.token.clone()).ok_or("leased")?;
    let finish = async |token: &str| {
        let tx = t.db().begin(T1).await?;
        tx.insert(&Insert {
            tenant: T1,
            table: Ident::new("job_run")?,
            alias: Ident::new("job_run")?,
            columns: vec![Ident::new("job")?],
            computed: Vec::new(),
            rows: vec![vec![Some(Value::Int(id))]],
            returning: vec![],
            money: Vec::new(),
        })
        .await?;
        let mut wave = Wave::new();
        wave.push(Item::Fixed(queue::complete_held(T1, id, token)));
        Ok::<_, Box<dyn std::error::Error>>(tx.finish(wave, End::Commit).await)
    };
    // Another token: the completion raises its verdict and the COMMIT behind it rolls back.
    let lost = finish("someone-else").await?;
    let e = lost.err().ok_or("a lost lease committed")?;
    assert_eq!((e.at, e.code()), (Some(0), "ZN-S330"), "{e}");
    assert_eq!(e.outcome, zn_sql::Outcome::RolledBack);
    assert!(runs(t.db(), T1).await?.is_empty(), "the work rolled back");
    assert_eq!(row(t.db(), T1, id).await?.0, "running");
    // Its own token: done and the work kept, in the same round trip.
    finish(&token).await??;
    assert_eq!(runs(t.db(), T1).await?, [id]);
    assert_eq!(row(t.db(), T1, id).await?, ("done".into(), 1, None));
    Ok(())
}

// ── the purge's index over the previous release | job purge index ──

/// `jobs-0003-purge` over the release before it with data: only it and the steps after it are
/// pending, it builds a valid `zn_job__finished__ix` beside the jobs already there, the purge then
/// deletes the due job and keeps the rest, and a second run finds nothing to apply.
#[tokio::test]
async fn the_purge_index_upgrades_a_queue_of_the_previous_release() -> common::Result {
    let t = zn_testkit::TestDb::new("jobs", "SELECT 1").await?;
    let role = zn_sql::ddl::AppRole::new(zn_sql::Ident::new("zn_app")?)?;
    let list = zn_jobs::framework_migrations(&role)?;
    let at = list
        .iter()
        .position(|x| x.id == "jobs-0003-purge")
        .ok_or("no purge migration")?;
    let (previous, newer) = list.split_at(at);
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for migration in previous {
        m.apply(migration).await?;
    }

    // A queue as the previous release left it: a job due for the purge, a recent one, a ready one.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, finished_at) VALUES \
             (1, 'work', '{}', 3, 'done', now() - interval '8 days'), \
             (1, 'work', '{}', 3, 'done', now() - interval '1 day'), \
             (1, 'work', '{}', 3, 'ready', NULL)",
        )
        .await?;

    let pending = |applied: Vec<String>| {
        list.iter()
            .filter(|x| !applied.iter().any(|a| a == x.id))
            .collect::<Vec<_>>()
    };
    let now = pending(m.applied().await?);
    assert_eq!(
        now.iter().map(|x| x.id).collect::<Vec<_>>(),
        newer.iter().map(|x| x.id).collect::<Vec<_>>(),
        "only the purge step and the ones after it are pending"
    );
    for migration in now {
        m.apply(migration).await?;
    }
    assert!(
        pending(m.applied().await?).is_empty(),
        "a second run finds nothing to apply"
    );
    m.unlock().await?;
    owner
        .script(
            "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_index i JOIN pg_class c \
             ON c.oid = i.indexrelid WHERE c.relname = 'zn_job__finished__ix' \
             AND i.indisvalid AND i.indisready) THEN RAISE EXCEPTION 'no valid purge index'; \
             END IF; END $$",
        )
        .await?;

    let tx = t.db().begin(T1).await?;
    assert_eq!(
        zn_jobs::purge_page(&tx, &zn_jobs::SweepConfig::default()).await?,
        1
    );
    tx.commit().await?;
    owner
        .script(
            "DO $$ BEGIN IF (SELECT count(*) FROM zn_job) <> 2 THEN \
             RAISE EXCEPTION 'the purge did not keep the two other jobs'; END IF; END $$",
        )
        .await?;
    Ok(())
}

// ── The burial is bounded per lease (#536) ──

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_buries_at_most_its_bound_and_the_next_lease_continues() -> common::Result {
    let t = database().await?;
    let mut once = job("work");
    once.max_attempts = 1;
    for _ in 0..5 {
        add(t.db(), T1, &once).await?;
    }
    let kinds = ["work".to_owned()];
    // Each leased for a millisecond on its last attempt: a later transaction finds the lease run out.
    let tx = t.db().begin(T1).await?;
    assert_eq!(
        plain(&tx, 5, Duration::from_millis(1), &kinds).await?.len(),
        5
    );
    tx.commit().await?;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut buried = Vec::new();
    for _ in 0..4 {
        let tx = t.db().begin(T1).await?;
        let got = queue::lease(
            &tx,
            &queue::Ask {
                limit: 0,
                kinds: &kinds,
                effect_limit: 0,
                effect_kinds: &[],
                lease: Duration::from_secs(1),
                bury: 2,
                unhandled: None,
                park: false,
            },
        )
        .await?;
        tx.commit().await?;
        buried.push(got.expired);
    }
    assert_eq!(buried, [2, 2, 1, 0]);
    Ok(())
}

/// A handler that asks to wait (`Failure::Later`, #703) rolls its work back and puts its job back
/// `ready` the wait after the database's now with the attempt given back and no error, so a job of
/// one attempt waits any number of times and still runs; a wait above a week (`MAX_LATER`) is a
/// handler bug and buries the job with `ZN-J713`.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_job_gives_its_attempt_back_and_a_wait_past_a_week_buries_it() -> common::Result {
    let t = database().await?;
    let mut once = job("waits");
    once.max_attempts = 1;
    let id = add(t.db(), T1, &once).await?;
    let long = add(t.db(), T1, &job("forever")).await?;
    let handlers = Handlers::new()
        .with("waits", Recorder::new(Act::Later(Duration::from_secs(60))))
        .with(
            "forever",
            Recorder::new(Act::Later(zn_jobs::MAX_LATER + Duration::from_secs(1))),
        );
    let worker = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    // An earlier failure's error: a wait keeps it.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(&format!(
            "UPDATE zn_job SET last_error = 'ZN-J703: earlier' WHERE id = {id}"
        ))
        .await?;
    let earlier = Some("ZN-J703: earlier".to_owned());
    assert_eq!(
        worker.pass(T1).await?.outcomes,
        [(id, Outcome::Later), (long, Outcome::Buried)]
    );
    assert_eq!(
        row(t.db(), T1, id).await?,
        ("ready".into(), 0, earlier.clone())
    );
    assert!(
        runs(t.db(), T1).await?.is_empty(),
        "a wait rolls its work back"
    );
    // Due a minute after the release (the database clock): not leased before.
    owner
        .script(&format!(
            "DO $$ BEGIN IF (SELECT run_at FROM zn_job WHERE id = {id}) \
             NOT BETWEEN now() + interval '30 seconds' AND now() + interval '60 seconds' \
             THEN RAISE EXCEPTION 'not a minute later'; END IF; END $$"
        ))
        .await?;
    assert!(worker.pass(T1).await?.outcomes.is_empty(), "not due yet");
    // Five more waits on its only attempt: each gives the attempt back.
    for _ in 0..5 {
        owner
            .script(&format!("UPDATE zn_job SET run_at = now() WHERE id = {id}"))
            .await?;
        assert_eq!(worker.pass(T1).await?.outcomes, [(id, Outcome::Later)]);
        assert_eq!(
            row(t.db(), T1, id).await?,
            ("ready".into(), 0, earlier.clone())
        );
    }
    let (state, attempts, error) = row(t.db(), T1, long).await?;
    assert_eq!((state.as_str(), attempts), ("dead", 1));
    assert_eq!(
        error.as_deref(),
        Some("ZN-J713: the handler asked to wait 604801 s, above the most of 604800 s")
    );
    Ok(())
}

/// A handler that asks to wait after its lease was taken from it (the token changed, as another
/// worker's lease would): the release matches nothing and changes nothing, for a wait and for a wait
/// past a week alike.
struct Stolen {
    owner_url: String,
    wait: Duration,
}

impl zn_jobs::Handler for Stolen {
    fn run<'a>(&'a self, job: &'a zn_jobs::Job, _tx: &'a zn_sql::Tx) -> zn_jobs::Running<'a> {
        Box::pin(async move {
            let owner = Admin::connect(&self.owner_url)
                .await
                .map_err(|e| zn_jobs::Failure::Never(e.to_string()))?;
            owner
                .script(&format!(
                    "UPDATE zn_job SET lease_token = 'someone-else' WHERE id = {}",
                    job.id
                ))
                .await
                .map_err(|e| zn_jobs::Failure::Never(e.to_string()))?;
            Err(zn_jobs::Failure::Later(self.wait))
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_after_the_lease_was_lost_changes_nothing() -> common::Result {
    let t = database().await?;
    let waits = add(t.db(), T1, &job("waits")).await?;
    let forever = add(t.db(), T1, &job("forever")).await?;
    let stolen = |wait| Stolen {
        owner_url: t.owner_url().to_owned(),
        wait,
    };
    let handlers = Handlers::new()
        .with("waits", stolen(Duration::from_secs(60)))
        .with(
            "forever",
            stolen(zn_jobs::MAX_LATER + Duration::from_secs(1)),
        );
    let worker = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    assert_eq!(
        worker.pass(T1).await?.outcomes,
        [(waits, Outcome::LeaseLost), (forever, Outcome::LeaseLost)]
    );
    let owner = Admin::connect(t.owner_url()).await?;
    for id in [waits, forever] {
        assert_eq!(row(t.db(), T1, id).await?, ("running".into(), 1, None));
        owner
            .script(&format!(
                "DO $$ BEGIN IF (SELECT lease_token FROM zn_job WHERE id = {id}) \
                 IS DISTINCT FROM 'someone-else' THEN RAISE EXCEPTION 'released'; END IF; END $$"
            ))
            .await?;
    }
    Ok(())
}

// ── the state index leaves over the previous release | drop the state index (#595) ──

/// Fails unless `zn_job__state__ix` is in the catalog exactly when `present` says so.
async fn state_index(owner: &Admin, present: bool) -> common::Result {
    let (wanted, why) = if present {
        ("", "the release before has no state index")
    } else {
        ("NOT ", "the drop left the state index")
    };
    owner
        .script(&format!(
            "DO $$ BEGIN IF {wanted}EXISTS (SELECT 1 FROM pg_indexes \
             WHERE indexname = 'zn_job__state__ix') THEN NULL; ELSE RAISE EXCEPTION '{why}'; \
             END IF; END $$"
        ))
        .await?;
    Ok(())
}

/// `jobs-0009-drop-state-ix` over the release before it with data: only it is pending, it drops
/// `zn_job__state__ix` and keeps every job, a worker then runs the ready job as before, and a second
/// run finds nothing to apply.
#[tokio::test(flavor = "multi_thread")]
async fn the_state_index_drop_upgrades_a_queue_of_the_previous_release() -> common::Result {
    let t = zn_testkit::TestDb::new("jobs", common::SETUP).await?;
    let role = zn_sql::ddl::AppRole::new(zn_sql::Ident::new("zn_app")?)?;
    let list = zn_jobs::framework_migrations(&role)?;
    let at = list
        .iter()
        .position(|x| x.id == "jobs-0009-drop-state-ix")
        .ok_or("no jobs-0009-drop-state-ix")?;
    let (previous, newer) = list.split_at(at);
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for migration in previous {
        m.apply(migration).await?;
    }
    for migration in zn_sql::wave::framework_migrations(&role)? {
        m.apply(&migration).await?;
    }
    // A queue as the previous release left it: a ready job, a running one, a finished one.
    let owner = Admin::connect(t.owner_url()).await?;
    state_index(&owner, true).await?;
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, attempts, \
             state, lease_until, lease_token, finished_at) VALUES \
             (1, 'work', '{}', 'test:worker', 3, 0, 'ready', NULL, NULL, NULL), \
             (1, 'busy', '{}', 'test:worker', 3, 1, 'running', now() + interval '1 hour', 'live', \
             NULL), \
             (1, 'work', '{}', 'test:worker', 3, 1, 'done', NULL, NULL, now())",
        )
        .await?;

    let pending = |applied: Vec<String>| {
        list.iter()
            .filter(|x| !applied.iter().any(|a| a == x.id))
            .collect::<Vec<_>>()
    };
    let now = pending(m.applied().await?);
    assert_eq!(
        now.iter().map(|x| x.id).collect::<Vec<_>>(),
        newer.iter().map(|x| x.id).collect::<Vec<_>>(),
        "only the drop is pending"
    );
    for migration in now {
        m.apply(migration).await?;
    }
    assert!(
        pending(m.applied().await?).is_empty(),
        "a second run finds nothing to apply"
    );
    m.unlock().await?;
    state_index(&owner, false).await?;
    owner
        .script(
            "DO $$ BEGIN IF (SELECT count(*) FROM zn_job) <> 3 THEN \
             RAISE EXCEPTION 'the drop lost a job'; END IF; END $$",
        )
        .await?;

    let recorder = Recorder::new(Act::Succeed);
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", recorder.clone()),
        vec![],
        quick(),
    )?;
    let pass = worker.pass(T1).await?;
    assert_eq!(pass.outcomes.len(), 1, "{:?}", pass.outcomes);
    assert_eq!(pass.outcomes[0].1, Outcome::Done);
    assert_eq!(runs(t.db(), T1).await?.len(), 1);
    Ok(())
}

// ── the older parked index leaves over the previous release | #1028 ──

/// `jobs-0015-drop-parked-ix` over the release before it with data: it is the first step pending, it
/// drops `zn_job__parked__ix` and keeps the index by kind and every job, a page then makes the parked
/// jobs ready without it, and a second run finds nothing to apply.
#[tokio::test(flavor = "multi_thread")]
async fn the_parked_index_drop_upgrades_a_queue_of_the_previous_release() -> common::Result {
    let t = zn_testkit::TestDb::new("jobs", common::SETUP).await?;
    let role = zn_sql::ddl::AppRole::new(zn_sql::Ident::new("zn_app")?)?;
    let list = zn_jobs::framework_migrations(&role)?;
    let at = list
        .iter()
        .position(|x| x.id == "jobs-0015-drop-parked-ix")
        .ok_or("no jobs-0015-drop-parked-ix")?;
    let (previous, newer) = list.split_at(at);
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for migration in previous {
        m.apply(migration).await?;
    }
    for migration in zn_sql::wave::framework_migrations(&role)? {
        m.apply(&migration).await?;
    }
    let owner = Admin::connect(t.owner_url()).await?;
    // The parked indexes of the catalog, by name.
    let indexes = async |wanted: &str| {
        owner
            .script(&format!(
                "DO $$ DECLARE found text; BEGIN \
                 SELECT string_agg(indexname, ' ' ORDER BY indexname) INTO found FROM pg_indexes \
                 WHERE indexname LIKE 'zn\\_job\\_\\_parked%'; \
                 IF found IS DISTINCT FROM '{wanted}' THEN \
                 RAISE EXCEPTION 'parked indexes: %', found; END IF; END $$"
            ))
            .await
    };
    indexes("zn_job__parked__ix zn_job__parked_kind__ix").await?;
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, state) \
             SELECT 1, 'work', '{}', 'test:worker', 3, 'parked' FROM generate_series(1, 5)",
        )
        .await?;

    let pending = |applied: Vec<String>| {
        list.iter()
            .filter(|x| !applied.iter().any(|a| a == x.id))
            .collect::<Vec<_>>()
    };
    let now = pending(m.applied().await?);
    assert_eq!(
        now.iter().map(|x| x.id).collect::<Vec<_>>(),
        newer.iter().map(|x| x.id).collect::<Vec<_>>(),
        "the drop is pending, and the steps after it"
    );
    for migration in now {
        m.apply(migration).await?;
    }
    assert!(
        pending(m.applied().await?).is_empty(),
        "a second run finds nothing to apply"
    );
    m.unlock().await?;
    indexes("zn_job__parked_kind__ix").await?;

    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("work", Recorder::new(Act::Succeed)),
        vec![],
        quick(),
    )?;
    assert_eq!(worker.unpark_page(T1).await?, 5);
    Ok(())
}
