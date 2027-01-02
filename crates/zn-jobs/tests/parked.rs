//! A suspended tenant's jobs parked and made due again (#753, docs/decisions.md 2.3 "Parked jobs of
//! a suspended tenant"), against Postgres as `zn_app`:
//!
//! 1. a lease under `Admit::Suspended` parks the tenant's ready jobs and its run-out running jobs
//!    with attempts left, a page of each per lease, of the kinds the worker knows and does not
//!    lease; upkeep runs, last attempts are buried, unknown kinds wait for their burial; once every
//!    job is parked the due listing no longer returns the tenant, and the other tenants' counts are
//!    unchanged; no other admission parks anything, and the lease's statements stay the same;
//! 2. a parked job keeps its key (an enqueue of the same key adds nothing), the sweep keeps it, a
//!    running one gets `run_at` now and the unpark keeps it;
//! 3. a visit that parked is no barren visit: the loop visits again until the tenant leaves the
//!    listing;
//! 4. the unparker: an edge round unparks a page per round trip with no listing and bounded per
//!    round, a tenant leaves the pending set on a page that is not full, the full pass runs
//!    on the first round and then every pass, a new unparker (a restart) finishes through its first
//!    pass, a tenant parked again after its unpark is caught by the next pass, the gauge counts every
//!    listed tenant, and a round with nothing to do sends nothing; a failed pass still drains the
//!    pending set and is tried again only after its backoff, and a failed unpark page keeps its
//!    tenant pending for the next round, each counted as a failure; a job a short page left behind is
//!    made ready by the next full pass.

mod common;

use std::time::{Duration, Instant};

use common::{Act, Listing, Recorder, T1, T2, across, database, nothing, quick, row, sample};
use zn_jobs::{Admit, Handlers, NewJob, Outcome, RunAs, UnparkConfig, Unparker, Worker, enqueue};
use zn_sql::admin::Admin;
use zn_sql::ddl::AppRole;
use zn_sql::query::TenantId;
use zn_sql::{Db, Ident};
use zn_testkit::{Budget, TestDb, measure};

const MODULE: &str = "test:work";
const UPKEEP: &str = "zn.test.upkeep";

fn job(kind: &str) -> NewJob {
    NewJob::new(kind, nothing(), RunAs::Role("test:worker".into()))
}

async fn add(db: &Db, tenant: TenantId, job: &NewJob) -> common::Result<Option<i64>> {
    let tx = db.begin(tenant).await?;
    let id = enqueue(&tx, job).await?;
    tx.commit().await?;
    Ok(id)
}

/// `n` ready module jobs of `tenant`, due `ago` in the past, in one statement.
async fn ready(owner: &Admin, tenant: TenantId, n: u32, ago: &str) -> common::Result {
    owner
        .script(&format!(
            "INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, run_at) \
             SELECT {}, '{MODULE}', '{{}}', 'test:worker', 5, now() - interval '{ago}' \
             FROM generate_series(1, {n})",
            tenant.0
        ))
        .await?;
    Ok(())
}

/// Fails with `what` unless `condition` (SQL, read as the owner) holds.
async fn holds(owner: &Admin, condition: &str, what: &str) -> common::Result {
    owner
        .script(&format!(
            "DO $$ BEGIN IF NOT ({condition}) THEN RAISE EXCEPTION 'not so'; END IF; END $$"
        ))
        .await
        .map_err(|e| format!("{what}: {e}").into())
}

/// The number of `tenant`'s jobs in `state`, as SQL.
fn count(tenant: TenantId, state: &str) -> String {
    format!(
        "(SELECT count(*) FROM zn_job WHERE tenant_id = {} AND state = '{state}')",
        tenant.0
    )
}

/// The worker: a module kind and an upkeep kind, burial page `page`.
fn worker(t: &TestDb, page: u32) -> common::Result<Worker> {
    let handlers = Handlers::new()
        .with(MODULE, Recorder::new(Act::Succeed))
        .with(UPKEEP, Recorder::new(Act::Succeed));
    let mut config = quick();
    config.bury_page = page;
    Ok(Worker::new(t.db().clone(), handlers, vec![], config)?)
}

/// The due listing and the parked tenants' listing, as the server's migrator applies them.
async fn listings(t: &TestDb) -> common::Result {
    across(t).await?;
    let app = AppRole::new(Ident::new("zn_app")?)?;
    let across = AppRole::new(Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    for migration in zn_sql::across::parked_migrations(&app, &across)? {
        m.apply(&migration).await?;
    }
    m.unlock().await?;
    Ok(())
}

/// The tenants the due listing returns now, with their counts.
async fn listed(db: &Db) -> common::Result<Vec<(i64, u32)>> {
    let due = db
        .due_tenants(
            zn_jobs::Resume::default(),
            zn_sql::across::MAX_DUE_LIMIT,
            zn_sql::across::MAX_DUE_SCAN,
        )
        .await?;
    Ok(due.tenants.iter().map(|d| (d.tenant.0, d.ready)).collect())
}

// ── 1. parking in the lease ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn suspend_parks_then_listing_skips() -> common::Result {
    let t = database().await?;
    listings(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 1000)?;
    ready(&owner, T1, 2500, "1 minute").await?;
    // Two running jobs whose lease ran out with attempts left, one on its last attempt.
    owner
        .script(&format!(
            "INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, attempts, \
             state, lease_until, lease_token, run_at) \
             SELECT {t}, '{MODULE}', '{{}}', 'test:worker', 5, 2, 'running', \
             now() - interval '1 minute', 'gone', now() - interval '2 hours' FROM generate_series(1, 2); \
             INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, attempts, \
             state, lease_until, lease_token) VALUES ({t}, '{MODULE}', '{{}}', 'test:worker', 5, 5, \
             'running', now() - interval '1 minute', 'gone')",
            t = T1.0
        ))
        .await?;
    // Another tenant with work of its own, never touched.
    ready(&owner, T2, 3, "1 minute").await?;
    assert_eq!(listed(t.db()).await?, [(T1.0, 1000), (T2.0, 3)]);

    // A page of each per lease: 1,000 ready and both running, then 1,000, then the last 500.
    let first = worker.pass_admitted(T1, Admit::Suspended).await?;
    assert_eq!((first.parked, first.expired), (1002, 1), "{first:?}");
    assert_eq!(first.outcomes, [] as [(i64, Outcome); 0]);
    assert_eq!(
        worker.pass_admitted(T1, Admit::Suspended).await?.parked,
        1000
    );
    assert_eq!(
        worker.pass_admitted(T1, Admit::Suspended).await?.parked,
        500
    );
    assert_eq!(worker.pass_admitted(T1, Admit::Suspended).await?.parked, 0);
    holds(
        &owner,
        &format!("{} = 2502", count(T1, "parked")),
        "all parked",
    )
    .await?;
    holds(
        &owner,
        &format!("{} = 1", count(T1, "dead")),
        "the last attempt buried",
    )
    .await?;
    holds(
        &owner,
        &format!("{} + {} = 0", count(T1, "ready"), count(T1, "running")),
        "nothing left due",
    )
    .await?;
    // A parked job keeps its attempts and loses its lease.
    holds(
        &owner,
        &format!(
            "(SELECT count(*) FROM zn_job WHERE tenant_id = {} AND state = 'parked' AND attempts = 2 \
             AND lease_until IS NULL AND lease_token IS NULL) = 2",
            T1.0
        ),
        "the running ones keep their attempts",
    )
    .await?;
    assert_eq!(listed(t.db()).await?, [(T2.0, 3)], "out of the listing");
    assert!(
        (sample(&worker, "zn_jobs_parked_total") - 2502.0).abs() < 0.5,
        "the counter"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upkeep_not_parked_still_runs_and_unknown_kinds_are_left_to_their_burial() -> common::Result
{
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 1000)?;
    let upkeep = add(
        t.db(),
        T1,
        &NewJob::new(UPKEEP, nothing(), RunAs::Framework),
    )
    .await?
    .ok_or("key")?;
    let module = add(t.db(), T1, &job(MODULE)).await?.ok_or("key")?;
    let unknown = add(t.db(), T1, &job("gone:kind")).await?.ok_or("key")?;
    let pass = worker.pass_admitted(T1, Admit::Suspended).await?;
    assert_eq!(pass.outcomes, [(upkeep, Outcome::Done)]);
    assert_eq!(pass.parked, 1);
    assert_eq!(row(t.db(), T1, module).await?.0, "parked");
    assert_eq!(
        row(t.db(), T1, unknown).await?.0,
        "ready",
        "not one the worker knows"
    );
    holds(
        &owner,
        &format!("{} = 1", count(T1, "parked")),
        "one parked",
    )
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_other_admission_parks_and_the_lease_sends_the_same_statements() -> common::Result {
    let t = database().await?;
    let worker = worker(&t, 1000)?;
    let module = add(t.db(), T1, &job(MODULE)).await?.ok_or("key")?;
    // Warm the statement caches.
    worker.pass_admitted(T2, Admit::FrameworkOnly).await?;
    worker.pass_admitted(T2, Admit::Suspended).await?;
    // Held, or any refusal on a stale view: framework work only, nothing parked.
    let (only, plain) = measure(worker.pass_admitted(T1, Admit::FrameworkOnly)).await;
    assert_eq!(only?.parked, 0);
    assert_eq!(row(t.db(), T1, module).await?.0, "ready");
    let (parking, parked) = measure(worker.pass_admitted(T1, Admit::Suspended)).await;
    assert_eq!(parking?.parked, 1);
    // The park rides in the lease: the same statements and round trips.
    let same = Budget {
        statements: plain.statements,
        round_trips: plain.round_trips,
    };
    same.check("a lease that parks", parked)?;
    // Admitted again (after an unpark), it runs.
    let n = worker.unpark_page(T1).await?;
    assert_eq!(n, 1);
    assert_eq!(worker.pass(T1).await?.outcomes, [(module, Outcome::Done)]);
    Ok(())
}

// ── 2. what a parked job keeps ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parked_row_keeps_key_and_the_sweep_keeps_it() -> common::Result {
    let t = database().await?;
    let worker = worker(&t, 1000)?;
    let keyed = job(MODULE).key("once");
    let id = add(t.db(), T1, &keyed).await?.ok_or("key")?;
    assert_eq!(worker.pass_admitted(T1, Admit::Suspended).await?.parked, 1);
    assert_eq!(
        add(t.db(), T1, &keyed).await?,
        None,
        "the key is still taken"
    );
    // A sweep with no keep period at all leaves it.
    let tx = t.db().begin(T1).await?;
    let sweep = zn_jobs::SweepConfig {
        keep_done: zn_jobs::MIN_KEEP,
        keep_dead: zn_jobs::MIN_KEEP,
        ..zn_jobs::SweepConfig::default()
    };
    zn_jobs::purge_page(&tx, &sweep).await?;
    tx.commit().await?;
    assert_eq!(row(t.db(), T1, id).await?, ("parked".into(), 0, None));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parked_running_row_run_at_set_at_park_and_unpark_keeps_it() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 1000)?;
    let id = add(t.db(), T1, &job(MODULE)).await?.ok_or("key")?;
    let later = add(t.db(), T1, &job(MODULE)).await?.ok_or("key")?;
    owner
        .script(&format!(
            "UPDATE zn_job SET state = 'running', attempts = 1, lease_token = 'gone', \
             lease_until = now() - interval '1 minute', run_at = now() - interval '3 hours' \
             WHERE id = {id}; \
             UPDATE zn_job SET run_at = now() + interval '1 hour' WHERE id = {later}"
        ))
        .await?;
    assert_eq!(worker.pass_admitted(T1, Admit::Suspended).await?.parked, 2);
    let at = |id: i64, cond: &str| format!("(SELECT run_at {cond} FROM zn_job WHERE id = {id})");
    holds(
        &owner,
        &at(id, "> now() - interval '1 minute'"),
        "the running one runs now",
    )
    .await?;
    holds(
        &owner,
        &at(later, "> now() + interval '50 minutes'"),
        "a ready one keeps run_at",
    )
    .await?;
    assert_eq!(worker.unpark_page(T1).await?, 2);
    assert_eq!(
        worker.unpark_page(T1).await?,
        0,
        "a second unpark changes nothing"
    );
    holds(
        &owner,
        &at(id, "> now() - interval '1 minute'"),
        "kept by the unpark",
    )
    .await?;
    holds(
        &owner,
        &at(later, "> now() + interval '50 minutes'"),
        "kept too",
    )
    .await?;
    assert_eq!(row(t.db(), T1, id).await?, ("ready".into(), 1, None));
    Ok(())
}

// ── 3. a visit that parked is work ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_that_parked_is_visited_again_until_the_tenant_leaves_the_listing() -> common::Result
{
    let t = database().await?;
    listings(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 10)?;
    ready(&owner, T1, 35, "1 minute").await?;
    let listing = Listing::new(t.db(), false);
    listing
        .suspend
        .store(true, std::sync::atomic::Ordering::SeqCst);
    common::serve_while(&worker, &listing, async {
        for _ in 0..2000 {
            if sample(&worker, "zn_jobs_parked_total") >= 35.0 {
                return Ok(());
            }
            worker.wake();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err("never parked every job".into())
    })
    .await?;
    assert!(
        sample(&worker, "zn_jobs_visits_skipped_total") < 0.5,
        "no visit that parked is barren"
    );
    assert_eq!(listed(t.db()).await?, []);
    Ok(())
}

// ── 4. the unparker ──

/// `n` parked jobs of `tenant`.
async fn parked(owner: &Admin, tenant: TenantId, n: u32) -> common::Result {
    owner
        .script(&format!(
            "INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, state) \
             SELECT {}, '{MODULE}', '{{}}', 'test:worker', 5, 'parked' FROM generate_series(1, {n})",
            tenant.0
        ))
        .await?;
    Ok(())
}

fn config(pages: u32, pass: Duration) -> UnparkConfig {
    UnparkConfig { pages, pass }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edge_rounds_unpark_a_page_a_round_trip_bounded_per_round() -> common::Result {
    let t = database().await?;
    listings(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 10)?;
    parked(&owner, T1, 25).await?;
    let mut unparker = Unparker::new(worker.clone(), config(2, Duration::from_secs(3600)))?;
    // The first round's pass finds T1 still suspended: listed, left alone, one statement.
    let start = Instant::now();
    let (round, sent) = measure(unparker.round(&[], |_| true, start)).await;
    let round = round?;
    assert_eq!((round.listed, round.pages, round.jobs), (Some(1), 0, 0));
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("a pass over one suspended tenant", sent)?;
    // Admitted again: each round sends at most two pages and no listing.
    let none = |_| false;
    let (first, sent) = measure(unparker.round(&[T1], none, start)).await;
    let first = first?;
    assert_eq!(
        (first.listed, first.pages, first.jobs, first.pending),
        (None, 2, 20, 1)
    );
    // Each page is its own transaction in one round trip: `BEGIN` with the tenant, the wait for its
    // tick, the page, the wake of the schedules that missed a firing and `COMMIT` (6 statements).
    Budget {
        statements: 12,
        round_trips: 2,
    }
    .check("an edge round of two pages", sent)?;
    // Five left: a page of five is not full, so it ends the tenant.
    let second = unparker.round(&[], none, start).await?;
    assert_eq!((second.pages, second.jobs, second.pending), (1, 5, 0));
    // Nothing pending and no pass due: nothing sent.
    let (idle, sent) = measure(unparker.round(&[], none, start)).await;
    assert_eq!(idle?, zn_jobs::Unparked::default());
    Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("an idle round", sent)?;
    let owner_count = count(T1, "ready");
    holds(&owner, &format!("{owner_count} = 25"), "all ready again").await?;
    assert!((sample(&worker, "zn_jobs_unparked_total") - 25.0).abs() < 0.5);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_full_pass_runs_at_start_and_every_pass_and_catches_a_missed_change() -> common::Result
{
    let t = database().await?;
    listings(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 1000)?;
    // Parked while suspended; this process never saw the reactivation (it started after it).
    parked(&owner, T1, 3).await?;
    parked(&owner, T2, 4).await?;
    let pass = Duration::from_secs(60);
    let mut unparker = Unparker::new(worker.clone(), config(100, pass))?;
    let start = Instant::now();
    // T2 still suspended: counted, kept parked; T1 unparked by the start pass.
    let first = unparker.round(&[], |t| t == T2, start).await?;
    assert_eq!((first.listed, first.jobs, first.pending), (Some(2), 3, 0));
    assert!((sample(&worker, "zn_jobs_parked_tenants") - 2.0).abs() < 0.5);
    // A worker whose view was older parks T1 again after the unpark: no edge, no pass yet.
    parked(&owner, T1, 1).await?;
    let early = unparker.round(&[], |t| t == T2, start + pass / 2).await?;
    assert_eq!((early.listed, early.jobs), (None, 0));
    // The next pass catches it.
    let next = unparker.round(&[], |t| t == T2, start + pass).await?;
    assert_eq!((next.listed, next.jobs), (Some(2), 1));
    holds(
        &owner,
        &format!("{} = 4", count(T1, "ready")),
        "T1 all ready",
    )
    .await?;
    holds(
        &owner,
        &format!("{} = 4", count(T2, "parked")),
        "T2 still parked",
    )
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_set_lost_on_restart_the_start_pass_finishes() -> common::Result {
    let t = database().await?;
    listings(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 10)?;
    parked(&owner, T1, 30).await?;
    let start = Instant::now();
    let none = |_| false;
    let mut before = Unparker::new(worker.clone(), config(1, Duration::from_secs(3600)))?;
    // The start pass and one page, then the process stops with the tenant pending.
    let round = before.round(&[T1], none, start).await?;
    assert_eq!((round.jobs, round.pending), (10, 1));
    drop(before);
    let mut after = Unparker::new(worker.clone(), config(100, Duration::from_secs(3600)))?;
    let round = after.round(&[], none, start).await?;
    assert_eq!((round.listed, round.jobs, round.pending), (Some(1), 20, 0));
    holds(&owner, &format!("{} = 30", count(T1, "ready")), "all ready").await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tenant_suspended_again_leaves_the_pending_set() -> common::Result {
    let t = database().await?;
    listings(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 10)?;
    parked(&owner, T1, 30).await?;
    let start = Instant::now();
    let mut unparker = Unparker::new(worker.clone(), config(1, Duration::from_secs(3600)))?;
    let round = unparker.round(&[T1], |_| false, start).await?;
    assert_eq!((round.jobs, round.pending), (10, 1));
    // Suspended again before its pages are done: nothing more unparked.
    let round = unparker.round(&[], |_| true, start).await?;
    assert_eq!((round.pages, round.pending), (0, 0));
    holds(
        &owner,
        &format!("{} = 20", count(T1, "parked")),
        "the rest parked",
    )
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_pass_or_page_keeps_the_rest_pending_and_the_pass_backs_off() -> common::Result {
    let t = database().await?;
    listings(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let handlers = Handlers::new().with(MODULE, Recorder::new(Act::Succeed));
    let mut jobs = quick();
    jobs.bury_page = 10;
    // A retry window of 60 s: a failed pass waits 30 to 60 s, inside the pass of 600 s.
    jobs.first_retry = Duration::from_secs(60);
    jobs.max_retry = Duration::from_secs(3600);
    let worker = Worker::new(t.db().clone(), handlers, vec![], jobs)?;
    parked(&owner, T1, 3).await?;
    parked(&owner, T2, 25).await?;
    let none = |_| false;
    let mut unparker = Unparker::new(worker.clone(), config(100, Duration::from_secs(600)))?;
    let start = Instant::now();
    // The listing refused: the pass fails, the edge tenant is still drained, the pass's error after.
    let listing = "zn_parked_tenants(int8, int4)";
    owner
        .script(&format!("REVOKE EXECUTE ON FUNCTION {listing} FROM zn_app"))
        .await?;
    let failed = unparker.round(&[T2], none, start).await;
    assert_eq!(failed.map_err(|e| e.code()), Err("ZN-J701"));
    assert_eq!(unparker.pending(), 0, "T2 drained despite the failed pass");
    let failures = || sample(&worker, "zn_jobs_failures_total{failure=\"unpark\"}");
    assert!((failures() - 1.0).abs() < 0.5, "the failed pass counted");
    holds(&owner, &format!("{} = 25", count(T2, "ready")), "T2 ready").await?;
    holds(
        &owner,
        &format!("{} = 3", count(T1, "parked")),
        "T1 unlisted",
    )
    .await?;
    // The next round, at once: the pass waits for its backoff, nothing is sent.
    let (round, sent) = measure(unparker.round(&[], none, start)).await;
    assert_eq!(round?, zn_jobs::Unparked::default());
    Budget {
        statements: 0,
        round_trips: 0,
    }
    .check("a round inside the pass's backoff", sent)?;
    // Granted again, past the longest backoff: the pass runs and T1 is unparked.
    owner
        .script(&format!("GRANT EXECUTE ON FUNCTION {listing} TO zn_app"))
        .await?;
    let later = start + Duration::from_secs(61);
    let round = unparker.round(&[], none, later).await?;
    assert_eq!((round.listed, round.jobs, round.pending), (Some(1), 3, 0));
    // An unpark page refused: the tenant stays pending, the next round finishes it.
    parked(&owner, T1, 15).await?;
    owner.script("REVOKE UPDATE ON zn_job FROM zn_app").await?;
    let failed = unparker.round(&[T1], none, later).await;
    assert_eq!(failed.map_err(|e| e.code()), Err("ZN-J701"));
    assert_eq!(unparker.pending(), 1, "T1 kept pending");
    assert!((failures() - 2.0).abs() < 0.5, "the failed page counted");
    holds(
        &owner,
        &format!("{} = 15", count(T1, "parked")),
        "nothing moved",
    )
    .await?;
    owner.script("GRANT UPDATE ON zn_job TO zn_app").await?;
    let round = unparker.round(&[], none, later).await?;
    assert_eq!((round.listed, round.jobs, round.pending), (None, 15, 0));
    holds(
        &owner,
        &format!("{} = 18", count(T1, "ready")),
        "T1 all ready",
    )
    .await?;
    Ok(())
}

// ── 5. a parked job covers its kind's firing | #994 ──

/// A schedule whose kind still has a parked job fires nothing: the parked job runs once the tenant
/// is admitted and stands for the firing, exactly as a ready one does.
#[tokio::test(flavor = "multi_thread")]
async fn a_parked_job_counts_as_pending_for_its_kinds_firing() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let schedule = zn_jobs::Schedule {
        name: "test:nightly".into(),
        cron_text: "* * * * *".into(),
        cron: zn_engine::cron::Cron::parse("* * * * *").map_err(|e| e.to_string())?,
        job: job(MODULE),
    };
    let schedules = std::slice::from_ref(&schedule);
    for tenant in [T1, T2] {
        zn_jobs::tick(t.db(), tenant, schedules).await?;
    }
    parked(&owner, T1, 1).await?;
    owner
        .script("UPDATE zn_job_schedule SET next_at = now() - interval '1 minute'")
        .await?;
    let covered = zn_jobs::tick(t.db(), T1, schedules).await?;
    assert_eq!(covered.enqueued, Vec::<i64>::new(), "{covered:?}");
    assert_eq!(covered.skipped, ["test:nightly"]);
    // Another tenant's parked job covers nothing here.
    let fired = zn_jobs::tick(t.db(), T2, schedules).await?;
    assert_eq!(fired.enqueued.len(), 1, "{fired:?}");
    let all = "(SELECT count(*) FROM zn_job WHERE tenant_id = 1) = 1";
    holds(&owner, all, "no second job").await?;
    // The one-statement check answers the same.
    let tx = t.db().begin(T1).await?;
    let kinds = [MODULE.to_owned(), UPKEEP.to_owned()];
    assert_eq!(zn_sql::queue::busy_kinds(&tx, &kinds).await?, [MODULE]);
    tx.rollback().await?;
    Ok(())
}

// ── 6. the unpark page waits for the tenant's running tick | #994 ──

/// A tick that read its states before the page writes its mark after them: the page waits for that
/// tick, so its wake sees the mark. Without the wait, or with it inside the wake's own statement (whose
/// snapshot is older than the wait), the wake finds no mark and the firing is lost until its next
/// regular time. A page beside it (another tenant's) waits for nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_unpark_page_waits_for_the_tick_that_read_its_states_before() -> common::Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 10)?;
    parked(&owner, T1, 1).await?;
    let state = |now: i64, missed: bool| zn_sql::queue::ScheduleState {
        name: "test:monthly".into(),
        cron: "0 3 1 * *".into(),
        next_at: now + 1_000_000,
        missed,
    };
    // Nothing missed yet, its next regular firing far away.
    let tx = t.db().begin(T1).await?;
    let now = zn_sql::queue::try_tick(&tx)
        .await?
        .ok_or("the lock is free")?;
    zn_sql::queue::set_schedules(&tx, &[state(now, false)]).await?;
    tx.commit().await?;
    // The running tick: its lock taken, its states read.
    let tick = t.db().begin(T1).await?;
    let now = zn_sql::queue::try_tick(&tick)
        .await?
        .ok_or("the lock is free")?;
    assert_eq!(zn_sql::queue::schedules(&tick).await?.len(), 1);
    assert_eq!(worker.unpark_page(T2).await?, 0, "T2 waits for nothing");
    let behind_it = async {
        waits_for_an_advisory_lock(&owner).await?;
        zn_sql::queue::set_schedules(&tick, &[state(now, true)]).await?;
        tick.commit().await?;
        common::Result::Ok(())
    };
    let (page, ticked) = tokio::join!(worker.unpark_page(T1), behind_it);
    ticked?;
    assert_eq!(page?, 1);
    holds(
        &owner,
        "(SELECT next_at <= now() AND missed FROM zn_job_schedule WHERE tenant_id = 1)",
        "the page woke the firing",
    )
    .await?;
    Ok(())
}

/// Resolves once a session of this database waits for an advisory lock; a hang guard of 3,000 tries.
async fn waits_for_an_advisory_lock(owner: &Admin) -> common::Result {
    let waiting = "EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
                   WHERE a.datname = current_database() AND NOT l.granted \
                   AND l.locktype = 'advisory')";
    for _ in 0..3000 {
        if holds(owner, waiting, "waiting").await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Err("nothing waited for the tick lock".into())
}

// ── 7. a short page ends the tenant, each failure is counted | #825 ──

/// Writes `tenant`'s job `id` in `tx`, which holds the row until it ends.
async fn hold_job(tx: &zn_sql::Tx, tenant: TenantId, id: i64) -> common::Result {
    let written = tx
        .update(&zn_sql::query::Update {
            tenant,
            from: zn_sql::query::TableRef {
                table: Ident::new("zn_job")?,
                alias: Ident::new("j")?,
            },
            columns: vec![Ident::new("last_error")?],
            computed: Vec::new(),
            rows: vec![(
                id,
                vec![Some(zn_sql::query::Value::Text("held".to_owned()))],
            )],
            filter: zn_sql::query::Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    assert_eq!(written, 1, "job {id} is there to hold");
    Ok(())
}

/// A page skips a job another transaction holds, so it is short while a parked job remains. The
/// tenant leaves the pending set all the same, no later edge round looks for it, and the next full
/// pass makes the job ready.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_a_short_page_left_behind_is_made_ready_by_the_next_full_pass() -> common::Result {
    let t = database().await?;
    listings(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 10)?;
    let pass = Duration::from_secs(60);
    let mut unparker = Unparker::new(worker.clone(), config(100, pass))?;
    let none = |_| false;
    let start = Instant::now();
    // The start's pass finds nothing parked.
    assert_eq!(unparker.round(&[], none, start).await?.listed, Some(0));
    parked(&owner, T1, 3).await?;
    let holder = t.db().begin(T1).await?;
    hold_job(&holder, T1, 1).await?;
    let edge = unparker.round(&[T1], none, start).await?;
    assert_eq!((edge.pages, edge.jobs, edge.pending), (1, 2, 0));
    holder.rollback().await?;
    holds(&owner, &format!("{} = 1", count(T1, "parked")), "one left").await?;
    let early = unparker.round(&[], none, start + pass / 2).await?;
    assert_eq!(early, zn_jobs::Unparked::default(), "no pass is due yet");
    let next = unparker.round(&[], none, start + pass).await?;
    assert_eq!((next.listed, next.jobs, next.pending), (Some(1), 1, 0));
    holds(&owner, &format!("{} = 3", count(T1, "ready")), "all ready").await?;
    Ok(())
}

/// When the pass and a page both fail in one round, the round answers the pass's error only, and
/// both are counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_round_whose_pass_and_page_both_fail_counts_both() -> common::Result {
    let t = database().await?;
    listings(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let worker = worker(&t, 10)?;
    parked(&owner, T1, 3).await?;
    owner
        .script(
            "REVOKE EXECUTE ON FUNCTION zn_parked_tenants(int8, int4) FROM zn_app; \
             REVOKE UPDATE ON zn_job FROM zn_app",
        )
        .await?;
    let mut unparker = Unparker::new(worker.clone(), config(100, Duration::from_secs(600)))?;
    let failed = unparker.round(&[T1], |_| false, Instant::now()).await;
    assert_eq!(failed.map_err(|e| e.code()), Err("ZN-J701"));
    assert_eq!(unparker.pending(), 1, "T1 kept pending");
    let failures = sample(&worker, "zn_jobs_failures_total{failure=\"unpark\"}");
    assert!((failures - 2.0).abs() < 0.5, "{failures} failures counted");
    Ok(())
}
