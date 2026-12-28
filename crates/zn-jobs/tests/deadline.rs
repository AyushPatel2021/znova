//! A job never outlives its lease (docs/decisions.md 2.3): two workers never run one job at once
//! even when it is slower than its lease, waiting for a connection counts against the lease, and a
//! job stuck in a database statement is cut off at its lease end without stalling the pass.

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::{Act, Gauge, Recorder, T1, T2, database, nothing, quick, row, touch_first_run};
use zn_jobs::{Config, Handlers, NewJob, Outcome, RunAs, Worker, enqueue};
use zn_sql::query::{Insert, TenantId, Value};
use zn_sql::{Db, DbConfig};

fn lease(ms: u64) -> Config {
    Config {
        lease: Duration::from_millis(ms),
        ..quick()
    }
}

async fn add(db: &Db, job: &NewJob) -> common::Result<i64> {
    add_to(db, T1, job).await
}

async fn add_to(db: &Db, tenant: TenantId, job: &NewJob) -> common::Result<i64> {
    let tx = db.begin(tenant).await?;
    let id = enqueue(&tx, job).await?.ok_or("the key was taken")?;
    tx.commit().await?;
    Ok(id)
}

/// Passes of `worker` over tenant 1, back to back, until `until`.
async fn keep_passing(worker: Worker, until: Instant) -> common::Result {
    while Instant::now() < until {
        worker.pass(T1).await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_slower_than_its_lease_never_runs_twice_at_once() -> common::Result {
    let t = database().await?;
    // A lease of 1.5 s (whole seconds would make it 1 s) and a job of 2 s.
    let mut job = NewJob::new("slow", nothing(), RunAs::Role("test:worker".into()));
    job.max_attempts = 3;
    let id = add(t.db(), &job).await?;
    let gauge = Gauge::new(Duration::from_secs(2));
    let worker = |g: &Gauge| {
        Worker::new(
            t.db().clone(),
            Handlers::new().with("slow", g.clone()),
            vec![],
            lease(1500),
        )
    };
    let (first, second) = (worker(&gauge)?, worker(&gauge)?);
    let until = Instant::now() + Duration::from_millis(4500);
    let (a, b) = tokio::join!(keep_passing(first, until), keep_passing(second, until));
    a?;
    b?;
    assert_eq!(
        gauge.most.load(Ordering::SeqCst),
        1,
        "never two runs at once"
    );
    assert!(
        gauge.starts.load(Ordering::SeqCst) >= 2,
        "stopped at its lease end, then leased again"
    );
    let (_, attempts, error) = row(t.db(), T1, id).await?;
    assert!(attempts >= 2, "{attempts}");
    assert!(error.is_some_and(|e| e.starts_with("ZN-J705: ")));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_stuck_in_a_statement_is_cut_off_at_its_lease_end() -> common::Result {
    let t = database().await?;
    let id = add(
        t.db(),
        &NewJob::new("stuck", nothing(), RunAs::Role("test:worker".into())),
    )
    .await?;
    // Row 1 of job_run, then a transaction that holds it for the whole test.
    let tx = t.db().begin(T1).await?;
    tx.insert(&Insert {
        tenant: T1,
        table: zn_sql::Ident::new("job_run")?,
        alias: zn_sql::Ident::new("job_run")?,
        columns: vec![zn_sql::Ident::new("job")?],
        computed: Vec::new(),
        rows: vec![vec![Some(Value::Int(0))]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    let holder = t.db().begin(T1).await?;
    touch_first_run(&holder, T1, 0).await?;
    let worker = Worker::new(
        t.db().clone(),
        Handlers::new().with("stuck", Recorder::new(Act::Locked)),
        vec![],
        lease(1000),
    )?;
    // The outcome proves the bound, never a wall-clock ceiling (#567): the pass ends with the worker's
    // deadline code, not a lock wait.
    let pass = worker.pass(T1).await?;
    assert_eq!(pass.outcomes, [(id, Outcome::Retried)]);
    let error = row(t.db(), T1, id).await?.2.unwrap_or_default();
    // The worker's deadline comes first; the statement timeout falls a little after it.
    assert!(error.starts_with("ZN-J705: "), "{error}");
    holder.rollback().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_for_a_connection_counts_against_the_lease() -> common::Result {
    let t = database().await?;
    // One writer shared by two workers, like two processes behind one connection, each serving its
    // own tenant. Tenants queue for the writer first come, first served, so both leases come before
    // either job (A's tick, B's tick, A's lease, B's lease, A's job, B's job); then one job waits
    // for the other's connection. (With one tenant its own waiters are woken together and race,
    // and a lease that read its candidates more than once could take both jobs at once.)
    let one = Db::connect(&DbConfig::jobs(t.app_url(), 1)).await?;
    let hold = || NewJob::new("hold", nothing(), RunAs::Role("test:worker".into()));
    let first = add_to(&one, T1, &hold()).await?;
    let second = add_to(&one, T2, &hold()).await?;
    // Each job holds its connection for 60% of a 2 s lease.
    let gauge = Gauge::new(Duration::from_millis(1200));
    let worker = || {
        Worker::new(
            one.clone(),
            Handlers::new().with("hold", gauge.clone()),
            vec![],
            lease(2000),
        )
    };
    let (a, b) = (worker()?, worker()?);
    let (pa, pb) = tokio::join!(a.pass(T1), b.pass(T2));
    let (pa, pb) = (pa?, pb?);
    assert_eq!(pa.outcomes.len(), 1, "A leased its tenant's job: {pa:?}");
    assert_eq!(pb.outcomes.len(), 1, "B leased its tenant's job: {pb:?}");
    assert_eq!(
        gauge.most.load(Ordering::SeqCst),
        1,
        "never two runs at once"
    );
    let late: Vec<(TenantId, i64)> = [(T1, &pa), (T2, &pb)]
        .into_iter()
        .flat_map(|(tenant, p)| {
            p.outcomes
                .iter()
                .filter(|(_, o)| *o == Outcome::Retried)
                .map(move |(id, _)| (tenant, *id))
        })
        .collect();
    let [(tenant, late)] = late.as_slice() else {
        return Err(format!(
            "exactly the job that waited for the connection stops at its deadline: {pa:?} {pb:?}"
        )
        .into());
    };
    assert!([first, second].contains(late));
    let error = row(&one, *tenant, *late).await?.2.unwrap_or_default();
    assert!(error.starts_with("ZN-J705: "), "{error}");
    // Stopped by its deadline, counted from its lease (1.8 s after it), never by the lease's end: had
    // the wait not counted, the late job's deadline would fall 1.8 s after it got the connection, so
    // it would hold its 1.2 s to the end and finish. Exactly one run held to the end, the other was
    // cut mid-way (or, on a slow runner, never started): an outcome proof, no clock ceiling.
    assert_eq!(
        gauge.held.load(Ordering::SeqCst),
        1,
        "only the first run held"
    );
    let starts = gauge.starts.load(Ordering::SeqCst);
    assert!((1..=2).contains(&starts), "{starts} runs started");
    Ok(())
}
