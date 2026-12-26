//! Leased jobs given back by their tokens against Postgres 18 (#663, docs/decisions.md 2.3): the jobs
//! cut at shutdown, one write per tenant whatever their number, and the jobs of a lease whose
//! `COMMIT` failed. Counted with the meter, never timed.

use std::error::Error;

use zn_sql::admin::Admin;
use zn_sql::ddl::AppRole;
use zn_sql::query::{CmpOp, Col, Cond, Select, TableRef, Value};
use zn_sql::queue::{Ask, Leases};
use zn_sql::{Db, Ident, Opening};
use zn_testkit::{Counts, TestDb, measure};

use super::*;
use crate::handler::{Handler, Running};
use crate::{Config, framework_migrations};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const T1: TenantId = TenantId(1);
const T2: TenantId = TenantId(2);

/// What one give-back write sends: `BEGIN` with its settings, the statement, `COMMIT`, in one
/// round trip.
const WRITE: (u32, u32) = (4, 1);

/// A database with the queue holding `n` ready `work` jobs of each of tenants 1 and 2 (5 attempts
/// each), and a worker on it that runs nothing.
async fn queue(n: u32) -> Result<(TestDb, Worker)> {
    let t = TestDb::new("jobsgive", "SELECT 1").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let role = AppRole::new(Ident::new("zn_app")?)?;
    for migration in framework_migrations(&role)? {
        for op in &migration.ops {
            owner.script(&op.unit()).await?;
        }
    }
    owner
        .script(&format!(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
             SELECT t, 'work', '{{}}', 5, now() - interval '1 second' \
             FROM generate_series(1, 2) AS t, generate_series(1, {n})"
        ))
        .await?;
    let worker = Worker::new(t.db().clone(), Handlers::new(), vec![], Config::default())?;
    Ok((t, worker))
}

/// Leases `n` `work` jobs of `tenant` in an open transaction.
async fn lease(db: &Db, tenant: TenantId, n: u32) -> Result<(Tx, Leases)> {
    let kinds = vec!["work".to_owned()];
    let ask = Ask {
        limit: n,
        kinds: &kinds,
        effect_limit: 0,
        effect_kinds: &[],
        lease: Duration::from_secs(30),
        bury: 10,
        unhandled: None,
        park: false,
    };
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(queue::lease_item(tenant, &ask)));
    let (tx, answers) = db.open(tenant, Opening::default(), wave).await?;
    let leases = queue::leases_of(answers.get(at))?;
    assert_eq!(leases.jobs.len(), usize::try_from(n)?);
    Ok((tx, leases))
}

fn col(name: &str) -> Result<Col> {
    Ok(Col {
        alias: Ident::new("j")?,
        column: Ident::new(name)?,
    })
}

/// The state, attempts and last error of the job `id` of `tenant`, read as `zn_app`.
async fn job(db: &Db, tenant: TenantId, id: i64) -> Result<(String, i64, Option<String>)> {
    let rows = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: Ident::new("zn_job")?,
                alias: Ident::new("j")?,
            },
            columns: vec![col("state")?, col("attempts")?, col("last_error")?],
            filter: Cond::Cmp {
                col: col("id")?,
                op: CmpOp::Eq,
                value: Value::Int(id),
            },
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    match rows.first().map(Vec::as_slice) {
        Some([Some(Value::Text(s)), Some(Value::Int(a)), e]) => Ok((
            s.clone(),
            *a,
            match e {
                Some(Value::Text(t)) => Some(t.clone()),
                _ => None,
            },
        )),
        other => Err(format!("job {id}: {other:?}").into()),
    }
}

fn sent(c: Counts) -> (u32, u32) {
    (c.statements, c.round_trips)
}

#[tokio::test]
async fn jobs_cut_at_shutdown_are_given_back_in_one_write_per_tenant() -> Result {
    let (t, worker) = queue(3).await?;
    let db = t.db();
    let (tx, one) = lease(db, T1, 3).await?;
    tx.commit().await?;
    let (tx, two) = lease(db, T2, 2).await?;
    tx.commit().await?;
    // One of them on its last attempt: a cut gives it back all the same.
    let owner = Admin::connect(t.owner_url()).await?;
    let last = one.jobs[0].id;
    owner
        .script(&format!(
            "UPDATE zn_job SET max_attempts = 1 WHERE tenant_id = 1 AND id = {last}"
        ))
        .await?;
    let cut: Vec<(TenantId, Leased)> = one
        .jobs
        .iter()
        .map(|r| (T1, r.clone()))
        .chain(two.jobs.iter().map(|r| (T2, r.clone())))
        .collect();
    let (left, counts) = measure(worker.release_cuts(cut)).await;
    // Two tenants, two writes, side by side: five jobs in one round trip's time.
    assert_eq!(sent(counts), (2 * WRITE.0, WRITE.1), "{counts}");
    assert_eq!(left, CutsLeft::default());
    for (tenant, rows) in [(T1, &one.jobs), (T2, &two.jobs)] {
        for r in rows {
            let (state, attempts, error) = job(db, tenant, r.id).await?;
            assert_eq!(
                (state.as_str(), attempts),
                ("ready", 0),
                "{tenant:?} {}",
                r.id
            );
            assert!(
                error.as_deref().is_some_and(|e| e.starts_with("ZN-J705: ")),
                "{error:?}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_lease_whose_commit_failed_after_it_landed_is_given_back() -> Result {
    let (t, worker) = queue(2).await?;
    let (tx, leased) = lease(t.db(), T1, 2).await?;
    // The commit landed, its answer lost: the worker only sees an error.
    tx.commit().await?;
    let lost = Err(DbError::Decode("the answer was lost".into()));
    let (settled, counts) = measure(worker.settle_lease(T1, lost, &leased)).await;
    assert!(settled.is_err(), "the commit's error is the visit's");
    assert_eq!(sent(counts), WRITE, "{counts}");
    for r in &leased.jobs {
        let (state, attempts, error) = job(t.db(), T1, r.id).await?;
        assert_eq!((state.as_str(), attempts, error), ("ready", 0, None));
    }
    Ok(())
}

#[tokio::test]
async fn a_lease_that_rolled_back_gives_back_nothing() -> Result {
    let (t, worker) = queue(2).await?;
    let (tx, leased) = lease(t.db(), T1, 2).await?;
    tx.rollback().await?;
    let failed = Err(DbError::Decode("the commit failed".into()));
    let given = worker.give_back(T1, &leased.jobs, None).await?;
    assert_eq!(given, 0, "the tokens of a rolled-back lease match nothing");
    let (settled, counts) = measure(worker.settle_lease(T1, failed, &leased)).await;
    assert!(settled.is_err());
    assert_eq!(sent(counts), WRITE, "{counts}");
    for r in &leased.jobs {
        let (state, attempts, _) = job(t.db(), T1, r.id).await?;
        assert_eq!((state.as_str(), attempts), ("ready", 0), "untouched");
    }
    Ok(())
}

#[tokio::test]
async fn a_lease_that_committed_or_took_nothing_sends_nothing_more() -> Result {
    let (t, worker) = queue(1).await?;
    let (tx, leased) = lease(t.db(), T1, 1).await?;
    tx.commit().await?;
    let (settled, counts) = measure(worker.settle_lease(T1, Ok(()), &leased)).await;
    assert!(settled.is_ok());
    assert_eq!(sent(counts), (0, 0), "{counts}");
    let none = Leases::default();
    let failed = Err(DbError::Decode("the commit failed".into()));
    let (settled, counts) = measure(worker.settle_lease(T1, failed, &none)).await;
    assert!(settled.is_err());
    assert_eq!(
        sent(counts),
        (0, 0),
        "nothing leased, nothing to give back: {counts}"
    );
    let (left, counts) = measure(worker.release_cuts(Vec::new())).await;
    assert_eq!(
        (left, sent(counts)),
        (CutsLeft::default(), (0, 0)),
        "{counts}"
    );
    Ok(())
}

#[tokio::test]
async fn a_job_leased_again_or_already_finished_is_never_given_back() -> Result {
    let (t, worker) = queue(2).await?;
    let (tx, leased) = lease(t.db(), T1, 2).await?;
    tx.commit().await?;
    // The first was leased again under another token since (its lease ran out); the second
    // finished, its token still on the row: neither is the cut lease's to give back.
    let (again, done) = (leased.jobs[0].id, leased.jobs[1].id);
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(&format!(
            "UPDATE zn_job SET lease_token = 'another' WHERE tenant_id = 1 AND id = {again}; \
             UPDATE zn_job SET state = 'done' WHERE tenant_id = 1 AND id = {done}"
        ))
        .await?;
    let given = worker.give_back(T1, &leased.jobs, Some("cut")).await?;
    assert_eq!(given, 0);
    assert_eq!(
        job(t.db(), T1, again).await?,
        ("running".to_owned(), 1, None)
    );
    assert_eq!(job(t.db(), T1, done).await?, ("done".to_owned(), 1, None));
    Ok(())
}

#[tokio::test]
async fn a_give_back_at_shutdown_that_runs_out_of_its_bound_counts_the_jobs_left() -> Result {
    let (t, _) = queue(3).await?;
    let (tx, one) = lease(t.db(), T1, 3).await?;
    tx.commit().await?;
    let (tx, two) = lease(t.db(), T2, 2).await?;
    tx.commit().await?;
    // Tenant 2's write waits on a row lock held past the bound; tenant 1's answers within it.
    let config = Config {
        visit: Duration::from_secs(1),
        ..Config::default()
    };
    let worker = Worker::new(t.db().clone(), Handlers::new(), vec![], config)?;
    let holder = Admin::connect(t.owner_url()).await?;
    holder
        .script(&format!(
            "BEGIN; SELECT 1 FROM zn_job WHERE tenant_id = 2 AND id = {} FOR UPDATE",
            two.jobs[0].id
        ))
        .await?;
    let cut: Vec<(TenantId, Leased)> = one
        .jobs
        .iter()
        .map(|r| (T1, r.clone()))
        .chain(two.jobs.iter().map(|r| (T2, r.clone())))
        .collect();
    let left = worker.release_cuts(cut).await;
    // Out of the bound, not failed: the bound (1 s) is below every lane's `lock_timeout` (2 s and
    // up), so the lock wait never fails the write first.
    assert_eq!(
        left,
        CutsLeft {
            failed: 0,
            late: two.jobs.len()
        },
        "tenant 2's jobs were not given back in time"
    );
    holder.script("ROLLBACK").await?;
    for r in &one.jobs {
        assert_eq!(
            job(t.db(), T1, r.id).await?.0,
            "ready",
            "tenant 1 answered in time"
        );
    }
    Ok(())
}

/// Plain jobs that do nothing.
struct Nothing;

impl Handler for Nothing {
    fn run<'a>(&'a self, _job: &'a Job, _tx: &'a Tx) -> Running<'a> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_visit_whose_lease_commit_fails_gives_its_lease_back() -> Result {
    let (t, _) = queue(1).await?;
    let handlers = Handlers::new().with("work", Nothing);
    let worker = Worker::new(t.db().clone(), handlers, vec![], Config::default())?;
    // A deferred check fails the commit of any transaction that leaves a job running.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "CREATE FUNCTION zn_t_refuse() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'refused at commit'; END $$; \
             CREATE CONSTRAINT TRIGGER zn_t_refuse AFTER UPDATE ON zn_job \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.state = 'running') \
             EXECUTE FUNCTION zn_t_refuse()",
        )
        .await?;
    let (passed, counts) = measure(worker.pass(T1)).await;
    assert!(passed.is_err(), "the commit's error is the visit's");
    // The visit (9 statements in 4 round trips, budget.rs IDLE), then the give-back by token: the
    // lease rolled back, so it matches nothing, but the visit sent it.
    assert_eq!(sent(counts), (9 + WRITE.0, 4 + WRITE.1), "{counts}");
    Ok(())
}
