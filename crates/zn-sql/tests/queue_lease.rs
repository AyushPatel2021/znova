//! A kind in both sets of the lease (MR-5, `zn_sql::queue::LEASE`), run on the SQL itself: each job
//! is leased once, whatever the plan does. On Postgres 18 `f` never returns a row `p` locked in the
//! same statement, so the `NOT IN` guard (`f` leaves out what `p` took) is a second line of defence;
//! these tests pin the outcome either way. The Rust builder refuses such an ask with a `debug_assert`, so a
//! release build is the only other way to reach the statement with one. The test connects as the
//! owner with the tenant setting, as the plan gate does: row-level security is not under test here.
mod common;

use std::collections::BTreeSet;
use std::error::Error;

use common::id;
use tokio_postgres::{Client, NoTls};
use zn_sql::TENANT_SETTING;
use zn_sql::admin::Admin;
use zn_sql::control::Migrator;
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_sql::queue::LEASE;
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// One leased job: id, kind, leased as an effect job, attempts after the lease.
type Leased = (i64, String, bool, i64);

/// A database with the queue (`jobs-0001-queue`, `jobs-0002-lease`) holding the jobs `seed` inserts
/// for tenant 1, and an owner connection.
async fn queue_db(seed: &str) -> Result<(TestDb, Client)> {
    let t = TestDb::new("sqllease", "SELECT 1").await?;
    let app = AppRole::new(id(
        &std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned())
    ))?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0001-queue",
        ops: zn_sql::queue::tables(&app)?,
    })
    .await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0002-lease",
        ops: zn_sql::queue::lease_indexes()?,
    })
    .await?;
    m.unlock().await?;
    Admin::connect(t.owner_url()).await?.script(seed).await?;
    let (client, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok((t, client))
}

/// The lease of tenant 1 with up to `plain` jobs of `kinds` and `effect` jobs of `effects` (JSON
/// arrays), in a transaction rolled back, sorted by job id.
async fn lease(
    c: &Client,
    plain: u32,
    kinds: &str,
    effect: u32,
    effects: &str,
) -> Result<Vec<Leased>> {
    let sql = LEASE
        .replace("$11", "false")
        .replace("$10", "1000")
        .replace("$9", "NULL")
        .replace("$8", "'[]'")
        .replace("$7", "100")
        .replace("$6", &format!("'{effects}'"))
        .replace("$5", &effect.to_string())
        .replace("$4", &format!("'{kinds}'"))
        .replace("$3", "30")
        .replace("$2", &plain.to_string())
        .replace("$1", "1");
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c.query(&sql, &[]).await;
    c.batch_execute("ROLLBACK").await?;
    let mut leased: Vec<Leased> = rows?
        .iter()
        .filter_map(|r| {
            let job: Option<i64> = r.get(1);
            job.map(|job| (job, r.get(2), r.get(9), r.get(6)))
        })
        .collect();
    leased.sort_unstable();
    Ok(leased)
}

/// Every job of `jobs` leased exactly once (one answer row, one attempt more than `before`).
fn once(leased: &[Leased], jobs: usize, before: i64) {
    let ids: BTreeSet<i64> = leased.iter().map(|l| l.0).collect();
    assert_eq!(ids.len(), jobs, "every job leased: {leased:?}");
    assert_eq!(leased.len(), jobs, "no job answered twice: {leased:?}");
    assert!(
        leased.iter().all(|l| l.3 == before + 1),
        "each job updated once: {leased:?}"
    );
}

const READY: &str = "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
     SELECT 1, k, '{}', 3, now() - make_interval(secs => g) \
     FROM (VALUES ('both', 5), ('both', 4), ('both', 3), ('eff', 2), ('eff', 1)) AS v(k, g)";

#[tokio::test]
async fn a_kind_in_both_sets_is_leased_once_as_plain() -> Result {
    let (_t, c) = queue_db(READY).await?;
    let leased = lease(&c, 10, r#"["both"]"#, 10, r#"["both","eff"]"#).await?;
    once(&leased, 5, 0);
    for (job, kind, effect, _) in &leased {
        assert_eq!(
            *effect,
            kind == "eff",
            "job {job} of {kind} leased as effect {effect}"
        );
    }
    Ok(())
}

/// With a plain limit below the shared kind's jobs: each job once, the two oldest of the shared kind
/// as plain, the rest as effect jobs.
#[tokio::test]
async fn a_kind_in_both_sets_is_leased_once_when_the_plain_limit_is_smaller() -> Result {
    let (_t, c) = queue_db(READY).await?;
    let leased = lease(&c, 2, r#"["both"]"#, 10, r#"["both","eff"]"#).await?;
    once(&leased, 5, 0);
    let plain: Vec<&Leased> = leased.iter().filter(|l| !l.2).collect();
    assert_eq!(plain.len(), 2, "the plain limit: {leased:?}");
    assert!(
        plain.iter().all(|l| l.1 == "both"),
        "plain jobs: {leased:?}"
    );
    // Jobs 1 and 2 are the shared kind's oldest (5 and 4 seconds ago).
    assert_eq!(
        plain.iter().map(|l| l.0).collect::<Vec<_>>(),
        [1, 2],
        "{leased:?}"
    );
    Ok(())
}

/// The candidates' other branch: running jobs of the shared kind whose lease ran out with attempts
/// left.
#[tokio::test]
async fn an_expired_lease_of_a_kind_in_both_sets_is_leased_once() -> Result {
    let (_t, c) = queue_db(
        "INSERT INTO zn_job (tenant_id, kind, payload, state, attempts, max_attempts, run_at, \
         lease_until, lease_token) SELECT 1, 'both', '{}', 'running', 1, 3, now() - interval '1 hour', \
         now() - make_interval(secs => g), 'old' || g FROM generate_series(1, 3) AS g",
    )
    .await?;
    for (plain, effect, as_plain) in [(10, 10, 3), (1, 10, 1)] {
        let leased = lease(&c, plain, r#"["both"]"#, effect, r#"["both"]"#).await?;
        once(&leased, 3, 1);
        assert_eq!(
            leased.iter().filter(|l| !l.2).count(),
            as_plain,
            "plain {plain}: {leased:?}"
        );
    }
    Ok(())
}

/// Each leased job says how long it had been due: at least its `run_at`'s age when it was seeded,
/// the oldest the longest (the last column, microseconds).
#[tokio::test]
async fn each_leased_job_carries_how_long_it_was_due() -> Result {
    let (_t, c) = queue_db(READY).await?;
    let sql = LEASE
        .replace("$11", "false")
        .replace("$10", "1000")
        .replace("$9", "NULL")
        .replace("$8", "'[]'")
        .replace("$7", "100")
        .replace("$6", "'[\"eff\"]'")
        .replace("$5", "10")
        .replace("$4", "'[\"both\"]'")
        .replace("$3", "30")
        .replace("$2", "10")
        .replace("$1", "1");
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c.query(&sql, &[]).await;
    c.batch_execute("ROLLBACK").await?;
    // By id: the seed inserts the jobs due 5, 4, 3, 2 and 1 seconds before it ran, in that order.
    let mut waits: Vec<(i64, i64)> = rows?.iter().map(|r| (r.get(1), r.get(10))).collect();
    waits.sort_unstable();
    let seeded = [5, 4, 3, 2, 1];
    assert_eq!(waits.len(), seeded.len(), "{waits:?}");
    for ((_, us), secs) in waits.iter().zip(seeded) {
        assert!(*us >= secs * 1_000_000, "{waits:?}");
    }
    assert!(waits.windows(2).all(|w| w[0].1 > w[1].1), "{waits:?}");
    Ok(())
}

/// A running job whose lease ran out is due again from that lease's end, not from its `run_at`: the
/// time a dead worker held it is not queue wait. Seeded an hour past its `run_at` with a lease that
/// ran out 2 s ago, beside a ready job due 3 s ago; both are leased in one statement.
#[tokio::test]
async fn a_job_leased_again_after_its_lease_ran_out_waited_from_the_lease_end() -> Result {
    let (_t, c) = queue_db(
        "INSERT INTO zn_job (tenant_id, kind, payload, state, attempts, max_attempts, run_at, \
         lease_until, lease_token) VALUES (1, 'k', '{}', 'running', 1, 3, now() - interval '1 hour', \
         now() - interval '2 seconds', 'dead-worker'); \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
         VALUES (1, 'k', '{}', 3, now() - interval '3 seconds')",
    )
    .await?;
    let sql = LEASE
        .replace("$11", "false")
        .replace("$10", "1000")
        .replace("$9", "NULL")
        .replace("$8", "'[]'")
        .replace("$7", "100")
        .replace("$6", "'[]'")
        .replace("$5", "0")
        .replace("$4", "'[\"k\"]'")
        .replace("$3", "30")
        .replace("$2", "10")
        .replace("$1", "1");
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c.query(&sql, &[]).await;
    c.batch_execute("ROLLBACK").await?;
    // By id: the expired job (1), then the ready one (2); (id, attempts after the lease, wait in µs).
    let mut waits: Vec<(i64, i64, i64)> = rows?
        .iter()
        .map(|r| (r.get(1), r.get(6), r.get(10)))
        .collect();
    waits.sort_unstable();
    let [(1, 2, expired), (2, 1, ready)] = waits[..] else {
        return Err(format!("both jobs leased once: {waits:?}").into());
    };
    // From the lease's end: at least its 2 s, and nowhere near the hour since its `run_at`.
    assert!((2_000_000..600_000_000).contains(&expired), "{waits:?}");
    assert!((3_000_000..600_000_000).contains(&ready), "{waits:?}");
    Ok(())
}
