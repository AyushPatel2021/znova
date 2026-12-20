//! The worker's job metrics against Postgres as `zn_app` (CLAUDE.md rule 20; docs/decisions.md 8
//! "Job and sandbox metrics"): a known pass moves the outcome, retry, run time and wait series of
//! each kind by exactly what it did, a kind past `metric_kinds` counts as `other`, the job's
//! statements count under the `job` channel, the queue depth is read in one statement, and no
//! tenant id is ever a label.

mod common;

use std::time::Duration;

use common::{Act, Recorder, T1, T2, database, nothing, quick};
use zn_jobs::{Handlers, NewJob, Outcome, RunAs, Worker, enqueue};
use zn_sql::Db;
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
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

/// The value of the series `name{labels}` (0 when absent).
fn sample(text: &str, series: &str) -> f64 {
    text.lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' '))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_known_pass_moves_each_kinds_series_by_what_it_did() -> common::Result {
    let t = database().await?;
    // Two kinds by name: `test:never` and `test:ok`; `test:retry` sorts after them and is `other`.
    let mut config = quick();
    config.metric_kinds = 2;
    config.per_tenant = Some(3);
    let handlers = Handlers::new()
        .with("test:ok", Recorder::new(Act::Succeed))
        .with("test:retry", Recorder::new(Act::Retry))
        .with("test:never", Recorder::new(Act::Never));
    let mut pool = zn_sql::DbConfig::new(t.app_url().to_owned());
    pool.writers = 4;
    let worker = Worker::new(Db::connect(&pool).await?, handlers, vec![], config)?;
    let ok = add(t.db(), T1, &job("test:ok")).await?;
    let retry = add(t.db(), T1, &job("test:retry")).await?;
    let never = add(t.db(), T1, &job("test:never")).await?;
    // The ok job has been due for two seconds.
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "UPDATE zn_job SET run_at = now() - interval '2 seconds' WHERE id = {ok}"
        ))
        .await?;
    let job_statements = || zn_obs::db::counts().statements[zn_obs::Channel::Job.index()];
    let before = job_statements();
    let pass = worker.pass(T1).await?;
    let mut outcomes = pass.outcomes.clone();
    outcomes.sort_unstable_by_key(|(id, _)| *id);
    assert_eq!(
        outcomes,
        [
            (ok, Outcome::Done),
            (retry, Outcome::Retried),
            (never, Outcome::Buried)
        ]
    );
    assert!(job_statements() > before, "the jobs ran in the job channel");
    let text = scrape(&worker);
    for (series, value) in [
        ("zn_jobs_total{kind=\"test:ok\",outcome=\"done\"}", 1.0),
        ("zn_jobs_total{kind=\"test:never\",outcome=\"buried\"}", 1.0),
        ("zn_jobs_total{kind=\"other\",outcome=\"retried\"}", 1.0),
        ("zn_jobs_total{kind=\"test:ok\",outcome=\"retried\"}", 0.0),
        ("zn_jobs_total{kind=\"other\",outcome=\"cut\"}", 0.0),
        ("zn_job_retries_total{kind=\"other\"}", 0.0),
        ("zn_job_run_seconds_count{kind=\"test:ok\"}", 1.0),
        ("zn_job_run_seconds_count{kind=\"other\"}", 1.0),
        ("zn_job_queue_wait_seconds_count{kind=\"test:ok\"}", 1.0),
        (
            "zn_job_queue_wait_seconds_bucket{kind=\"test:ok\",le=\"1\"}",
            0.0,
        ),
        ("zn_job_sandbox_seconds_count{kind=\"test:ok\"}", 0.0),
        ("zn_jobs_expired_total", 0.0),
    ] {
        assert_eq!(sample(&text, series), value, "{series} in {text}");
    }
    assert!(
        sample(&text, "zn_job_queue_wait_seconds_sum{kind=\"test:ok\"}") >= 2.0,
        "{text}"
    );
    assert!(!text.contains("test:retry"), "past the cap: {text}");
    // The retried job runs again on its second attempt (no backoff in `quick`).
    let again = worker.pass(T1).await?;
    assert_eq!(again.outcomes, [(retry, Outcome::Retried)]);
    let text = scrape(&worker);
    assert_eq!(sample(&text, "zn_job_retries_total{kind=\"other\"}"), 1.0);
    assert_eq!(
        sample(&text, "zn_jobs_total{kind=\"other\",outcome=\"retried\"}"),
        2.0
    );
    // Another tenant's jobs land in the same series: no tenant is a label.
    add(t.db(), T2, &job("test:ok")).await?;
    assert_eq!(worker.pass(T2).await?.outcomes.len(), 1);
    let text = scrape(&worker);
    assert_eq!(
        sample(&text, "zn_jobs_total{kind=\"test:ok\",outcome=\"done\"}"),
        2.0
    );
    assert!(
        !text.contains("tenant=") && !text.contains("tenant_id"),
        "{text}"
    );
    assert!(worker.registry().series() <= zn_obs::MAX_SERIES);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_queue_depth_is_read_in_one_statement_and_kept() -> common::Result {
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
    let handlers = Handlers::new().with("test:ok", Recorder::new(Act::Succeed));
    let worker = Worker::new(t.db().clone(), handlers, vec![], quick())?;
    for tenant in [T1, T1, T1, T2] {
        add(t.db(), tenant, &job("test:ok")).await?;
    }
    let (depth, sent) = zn_testkit::measure(worker.refresh_depth(2, READ)).await;
    let depth = depth?;
    assert_eq!(sent.statements, 1, "{sent:?}");
    assert_eq!((depth.ready.n, depth.ready.capped), (2, true));
    let text = scrape(&worker);
    for (series, value) in [
        ("zn_job_queue{state=\"ready\"}", 2.0),
        ("zn_job_queue_capped{state=\"ready\"}", 1.0),
        ("zn_job_queue{state=\"running\"}", 0.0),
        ("zn_job_queue_capped{state=\"running\"}", 0.0),
        ("zn_job_queue{state=\"tenants_ready\"}", 2.0),
        ("zn_job_queue_cap", 2.0),
        ("zn_job_queue_reads_total{outcome=\"ok\"}", 1.0),
        ("zn_job_queue_reads_total{outcome=\"failed\"}", 0.0),
    ] {
        assert_eq!(sample(&text, series), value, "{series} in {text}");
    }
    // A cap out of range sends nothing, fails, and keeps the last counts.
    let refused = worker.refresh_depth(0, READ).await.map_err(|e| e.code());
    assert_eq!(refused.err(), Some("ZN-J701"));
    let text = scrape(&worker);
    assert_eq!(
        sample(&text, "zn_job_queue_reads_total{outcome=\"failed\"}"),
        1.0
    );
    assert_eq!(sample(&text, "zn_job_queue{state=\"ready\"}"), 2.0);
    // Counted up to the whole queue when the cap allows it.
    worker.refresh_depth(100, READ).await?;
    let text = scrape(&worker);
    assert_eq!(sample(&text, "zn_job_queue{state=\"ready\"}"), 4.0);
    assert_eq!(sample(&text, "zn_job_queue_capped{state=\"ready\"}"), 0.0);
    Ok(())
}

#[tokio::test]
async fn the_kind_cap_is_refused_outside_its_range() -> common::Result {
    let t = database().await?;
    for n in [0, zn_jobs::MAX_METRIC_KINDS + 1] {
        let mut config = quick();
        config.metric_kinds = n;
        let built = Worker::new(t.db().clone(), Handlers::new(), vec![], config);
        assert_eq!(built.err().map(|e| e.code()), Some("ZN-J721"), "{n}");
    }
    Ok(())
}

/// The deadline of a depth read in these tests: far above any read's time.
const READ: Duration = Duration::from_secs(30);

/// A depth read past its deadline is a failed read (`ZN-J711`) and the last counts stay. The read is
/// held by a table lock on a pool whose statement and lock timeouts are ten minutes, so only the
/// deadline can end it: proved by the lock, never by how long the read takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_depth_read_past_its_deadline_is_a_failed_read_and_the_counts_stay() -> common::Result {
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
    let mut config = zn_sql::DbConfig::jobs(t.app_url(), 1);
    for limits in [&mut config.point, &mut config.range, &mut config.write] {
        limits.statement = Duration::from_secs(600);
        limits.lock = Duration::from_secs(600);
    }
    let patient = Db::connect(&config).await?;
    let handlers = Handlers::new().with("test:ok", Recorder::new(Act::Succeed));
    let worker = Worker::new(patient, handlers, vec![], quick())?;
    add(t.db(), T1, &job("test:ok")).await?;
    worker.refresh_depth(100, READ).await?;
    let holder = Admin::connect(t.owner_url()).await?;
    holder
        .script("BEGIN; LOCK TABLE zn_job IN ACCESS EXCLUSIVE MODE")
        .await?;
    let late = worker
        .refresh_depth(100, Duration::from_millis(200))
        .await
        .map_err(|e| e.code());
    holder.script("ROLLBACK").await?;
    assert_eq!(late.err(), Some("ZN-J711"));
    let text = scrape(&worker);
    for (series, value) in [
        ("zn_job_queue_reads_total{outcome=\"ok\"}", 1.0),
        ("zn_job_queue_reads_total{outcome=\"failed\"}", 1.0),
        ("zn_job_queue{state=\"ready\"}", 1.0),
    ] {
        assert_eq!(sample(&text, series), value, "{series} in {text}");
    }
    // The next read, with the lock gone, answers again.
    worker.refresh_depth(100, READ).await?;
    Ok(())
}
