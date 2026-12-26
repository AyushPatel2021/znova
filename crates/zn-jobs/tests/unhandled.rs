//! Jobs of a kind no worker runs (#598, docs/decisions.md 2.3 "Leases"), against Postgres as
//! `zn_app`: a lease buries those due for longer than the grace (`ZN-J820`, a ready job since its
//! `run_at`, a running one with attempts left since its lease ran out) and leaves younger ones and
//! every kind the worker knows, a suspended tenant's module jobs included; `jobs-0004-lease-kinds`
//! upgrades a queue of the release before it.

mod common;

use std::time::Duration;

use common::{Act, Recorder, T1, T2, database, nothing, quick, row};
use zn_jobs::{Admit, Handlers, NewJob, Outcome, RunAs, Worker, enqueue};
use zn_sql::Db;
use zn_sql::admin::Admin;
use zn_sql::query::TenantId;

async fn add(db: &Db, tenant: TenantId, job: &NewJob) -> common::Result<i64> {
    let tx = db.begin(tenant).await?;
    let id = enqueue(&tx, job).await?;
    tx.commit().await?;
    id.ok_or_else(|| "the key was taken".into())
}

fn job(kind: &str) -> NewJob {
    NewJob::new(kind, nothing(), RunAs::Role("test:worker".into()))
}

/// The worker's families as the operator listener renders them.
fn scrape(worker: &Worker) -> String {
    let mut out = String::new();
    zn_obs::text::render(worker.registry(), &[], &mut out);
    out
}

/// Job `id` made due `ready_ago` ago (a ready job) or, with `lease_ago`, running on its first of
/// five attempts with its lease run out that long ago.
async fn age(owner: &Admin, id: i64, ready_ago: &str, lease_ago: Option<&str>) -> common::Result {
    let set = match lease_ago {
        Some(ago) => format!(
            "state = 'running', attempts = 1, max_attempts = 5, lease_token = 'gone', \
             lease_until = now() - interval '{ago}'"
        ),
        None => "state = 'ready'".to_owned(),
    };
    owner
        .script(&format!(
            "UPDATE zn_job SET run_at = now() - interval '{ready_ago}', {set} WHERE id = {id}"
        ))
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_of_a_kind_no_worker_runs_are_buried_after_the_grace() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let handlers = Handlers::new().with("test:ok", Recorder::new(Act::Succeed));
    let worker = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    // Past the default hour's grace: a ready job and a running one whose lease ran out.
    let old_ready = add(t.db(), T1, &job("gone:kind")).await?;
    age(&owner, old_ready, "2 hours", None).await?;
    let old_running = add(t.db(), T1, &job("gone:kind")).await?;
    age(&owner, old_running, "3 hours", Some("2 hours")).await?;
    // Inside it: the same two, due for ten minutes (a newer release's kind during a deploy).
    let new_ready = add(t.db(), T1, &job("gone:kind")).await?;
    age(&owner, new_ready, "10 minutes", None).await?;
    let new_running = add(t.db(), T1, &job("gone:kind")).await?;
    age(&owner, new_running, "3 hours", Some("10 minutes")).await?;
    // A kind the worker runs, due for as long: leased and run, never buried.
    let mine = add(t.db(), T1, &job("test:ok")).await?;
    age(&owner, mine, "2 hours", None).await?;

    let pass = worker.pass(T1).await?;
    assert_eq!(pass.outcomes, [(mine, Outcome::Done)]);
    assert_eq!((pass.unhandled, pass.expired), (2, 0));
    for id in [old_ready, old_running] {
        let (state, _, error) = row(t.db(), T1, id).await?;
        assert_eq!(state, "dead", "job {id}");
        assert!(
            error.as_deref().is_some_and(|e| e.starts_with("ZN-J820: ")),
            "job {id}: {error:?}"
        );
    }
    assert_eq!(row(t.db(), T1, new_ready).await?, ("ready".into(), 0, None));
    assert_eq!(row(t.db(), T1, new_running).await?.0, "running");
    assert!(
        scrape(&worker).contains("zn_jobs_unhandled_total 2\n"),
        "{}",
        scrape(&worker)
    );
    // A second lease finds nothing more to bury.
    assert_eq!(worker.pass(T1).await?.unhandled, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_suspended_tenants_module_jobs_are_never_buried_as_unknown() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let handlers = Handlers::new().with("test:ok", Recorder::new(Act::Succeed));
    let worker = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    // A module job of a kind the worker runs, due for a day while its tenant is suspended: the visit
    // leases framework kinds only, yet the kind is known, so it waits for the tenant's return.
    let waiting = add(t.db(), T2, &job("test:ok")).await?;
    age(&owner, waiting, "1 day", None).await?;
    let pass = worker.pass_admitted(T2, Admit::FrameworkOnly).await?;
    assert_eq!(pass.outcomes, [] as [(i64, Outcome); 0]);
    assert_eq!(pass.unhandled, 0);
    assert_eq!(row(t.db(), T2, waiting).await?, ("ready".into(), 0, None));
    // Admitted again, it runs.
    let pass = worker.pass(T2).await?;
    assert_eq!(pass.outcomes, [(waiting, Outcome::Done)]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_buries_at_most_its_page_of_each_state_and_the_next_continues() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let mut config = quick();
    config.bury_page = 2;
    let worker = Worker::new(t.db().clone(), Handlers::new(), vec![], config)?;
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
             SELECT 1, 'gone:' || (g % 2), '{}', 5, now() - interval '2 hours' \
             FROM generate_series(1, 3) AS g; \
             INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, run_at, \
             lease_until, lease_token) SELECT 1, 'gone:2', '{}', 5, 1, 'running', \
             now() - interval '3 hours', now() - interval '2 hours', 'gone' \
             FROM generate_series(1, 3)",
        )
        .await?;
    let mut buried = Vec::new();
    for _ in 0..3 {
        buried.push(worker.pass(T1).await?.unhandled);
    }
    assert_eq!(buried, [4, 2, 0], "two of each state per lease");
    Ok(())
}

// ── the indexes over the release before them ──

/// `jobs-0004-lease-kinds` over the release before it with data: only it and the steps after it are
/// pending, it builds two valid indexes beside the jobs already there, a lease then leases and buries as before, and a
/// second run finds nothing to apply.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lease_kind_indexes_upgrade_a_queue_of_the_previous_release() -> common::Result {
    // The runs table the handler writes, as `common::database` makes it, without the queue.
    let t = zn_testkit::TestDb::new("jobs", common::SETUP).await?;
    let role = zn_sql::ddl::AppRole::new(zn_sql::Ident::new("zn_app")?)?;
    let list = zn_jobs::framework_migrations(&role)?;
    let at = list
        .iter()
        .position(|x| x.id == "jobs-0004-lease-kinds")
        .ok_or("no jobs-0004-lease-kinds")?;
    let (previous, from) = list.split_at(at);
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for migration in previous {
        m.apply(migration).await?;
    }
    // A queue as the previous release left it: a running job whose lease ran out with attempts
    // left, one on its last attempt, and a ready one.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, attempts, \
             state, lease_until, lease_token) VALUES \
             (1, 'work', '{}', 'test:worker', 3, 1, 'running', now() - interval '1 minute', 'a'), \
             (1, 'work', '{}', 'test:worker', 3, 3, 'running', now() - interval '1 minute', 'b'), \
             (1, 'work', '{}', 'test:worker', 3, 0, 'ready', NULL, NULL)",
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
        from.iter().map(|x| x.id).collect::<Vec<_>>(),
        "only this step and the ones after it are pending"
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
            "DO $$ BEGIN IF (SELECT count(*) FROM pg_index i JOIN pg_class c \
             ON c.oid = i.indexrelid WHERE c.relname IN ('zn_job__kind_lease__ix', \
             'zn_job__last_attempt__ix') AND i.indisvalid AND i.indisready) <> 2 THEN \
             RAISE EXCEPTION 'the lease kind indexes are not both valid'; END IF; END $$",
        )
        .await?;
    // `zn_guard` for the job's completion, as the server applies it at start.
    for migration in zn_sql::wave::framework_migrations(&role)? {
        for op in &migration.ops {
            owner.script(&op.unit()).await?;
        }
    }
    let mut pool = zn_sql::DbConfig::new(t.app_url().to_owned());
    pool.writers = 4;
    let handlers = Handlers::new().with("work", Recorder::new(Act::Succeed));
    let worker = Worker::new(Db::connect(&pool).await?, handlers, vec![], quick())?;
    let pass = worker.pass(T1).await?;
    assert_eq!(pass.expired, 1, "the last attempt is buried");
    assert_eq!(
        pass.outcomes.len(),
        2,
        "the expired job and the ready one run"
    );
    assert!(
        pass.outcomes.iter().all(|(_, o)| *o == Outcome::Done),
        "{:?}",
        pass.outcomes
    );
    Ok(())
}

/// `ZN_JOBS_UNHANDLED_GRACE_H` is checked at the worker's start too: an hour to thirty days.
#[tokio::test]
async fn the_grace_is_checked_at_its_limits() -> common::Result {
    let t = database().await?;
    let start = |grace: Duration| {
        let mut config = quick();
        config.unhandled_grace = grace;
        Worker::new(t.db().clone(), Handlers::new(), vec![], config).map(|_| ())
    };
    assert!(start(Duration::from_hours(1)).is_ok());
    assert!(start(zn_jobs::MAX_UNHANDLED_GRACE).is_ok());
    for grace in [
        Duration::from_secs(3599),
        zn_jobs::MAX_UNHANDLED_GRACE + Duration::from_secs(1),
    ] {
        let refused = start(grace).map_err(|e| e.to_string());
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with("ZN-J721: ZN_JOBS_UNHANDLED_GRACE_H ")),
            "{grace:?}: {refused:?}"
        );
    }
    Ok(())
}
