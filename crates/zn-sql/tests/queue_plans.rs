//! The queue's plan gate (audit 3 T6, CLAUDE.md rules 17 and 18): with 1,000,000 ready jobs of one
//! kind in one tenant, a lease of another kind and the busy check each read fewer than 100 buffers,
//! and a lease of the backlog kind reads in proportion to its limit ([`PER_LEASED`] per job), never
//! the backlog.
mod common;

use std::error::Error;

use common::id;
use tokio_postgres::{Client, NoTls};
use zn_sql::TENANT_SETTING;
use zn_sql::across::{self, DEFAULT_ACROSS_ROLE};
use zn_sql::admin::Admin;
use zn_sql::control::Migrator;
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_sql::queue::{BUSY_KINDS, LEASE};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// The most buffers one lease or busy check may read, whatever the backlog.
const MOST: u64 = 100;

/// What each job a lease takes may add: its row and the index entries of its new row version.
const PER_LEASED: u64 = 25;

/// A database with the queue (`jobs-0001-queue`, `jobs-0002-lease`) and `sql-0001-across`, as the
/// server's start applies them, holding 1,000,000 ready `backlog` jobs of tenant 1, vacuumed.
async fn backlog() -> Result<(TestDb, Client)> {
    let t = TestDb::new("sqlplan", "SELECT 1").await?;
    let app = AppRole::new(id(
        &std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned())
    ))?;
    let across_role = AppRole::new(id(DEFAULT_ACROSS_ROLE))?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0001-queue",
        ops: zn_sql::queue::tables(&app)?,
    })
    .await?;
    // One statement, before the indexes are built (a build is faster than a million index
    // insertions): the fixture stays fast.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
             SELECT 1, 'backlog', '{}', 3, now() - make_interval(secs => g % 3600) \
             FROM generate_series(1, 1000000) AS g",
        )
        .await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0002-lease",
        ops: zn_sql::queue::lease_indexes()?,
    })
    .await?;
    for entry in across::framework_migrations(&app, &across_role)? {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    owner.script("VACUUM (ANALYZE) zn_job").await?;
    let (client, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok((t, client))
}

/// `sql` with its parameters written in as literals: tenant 1, `limit`, a 30-second lease, `kinds`
/// and, for the lease, as many effect jobs of `effects` (the statements cast every parameter, so
/// the literals take the same types).
fn bound(sql: &str, limit: u32, kinds: &str, effects: &str) -> String {
    sql.replace("$6", &format!("'{effects}'"))
        .replace("$5", &limit.to_string())
        .replace("$4", &format!("'{kinds}'"))
        .replace("$3", "30")
        .replace(
            "$2",
            &if sql == BUSY_KINDS {
                format!("'{kinds}'")
            } else {
                limit.to_string()
            },
        )
        .replace("$1", "1")
}

/// The most buffers (shared hits and reads) any plan node of `EXPLAIN (ANALYZE, BUFFERS) <sql>`
/// reports, and the plan, in tenant 1's transaction, rolled back (a lease writes). Planning is not counted.
async fn buffers(c: &Client, sql: &str) -> Result<(u64, String)> {
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c
        .query(&format!("EXPLAIN (ANALYZE, BUFFERS) {sql}"), &[])
        .await;
    c.batch_execute("ROLLBACK").await?;
    let plan: Vec<String> = rows?.iter().map(|r| r.get::<_, String>(0)).collect();
    let mut most = 0;
    for line in &plan {
        let line = line.trim_start();
        if line.starts_with("Planning") {
            break;
        }
        let Some(counts) = line.strip_prefix("Buffers:") else {
            continue;
        };
        let mut total = 0;
        for part in counts.split_whitespace() {
            if let Some(n) = part
                .strip_prefix("hit=")
                .or_else(|| part.strip_prefix("read="))
            {
                total += n.trim_end_matches(',').parse::<u64>()?;
            }
        }
        most = most.max(total);
    }
    assert!(most > 0, "no Buffers line in the plan of {sql}");
    Ok((most, plan.join("\n")))
}

#[tokio::test]
async fn a_backlog_of_one_kind_never_slows_the_others() -> Result {
    // `_t` keeps the database until the end of the test.
    let (_t, c) = backlog().await?;
    let other = r#"["other"]"#;
    let effect = r#"["test:effect"]"#;
    let mine = r#"["backlog"]"#;
    // The first run warms the catalog; the second is measured.
    for sql in [
        bound(LEASE, 10, other, effect),
        bound(BUSY_KINDS, 10, other, effect),
    ] {
        buffers(&c, &sql).await?;
    }
    let (lease, plan) = buffers(&c, &bound(LEASE, 10, other, effect)).await?;
    assert!(
        lease < MOST,
        "a lease of another kind read {lease} buffers:\n{plan}"
    );
    let (busy, plan) = buffers(&c, &bound(BUSY_KINDS, 10, other, effect)).await?;
    assert!(
        busy < MOST,
        "the busy check of another kind read {busy} buffers:\n{plan}"
    );
    let (busy, plan) = buffers(&c, &bound(BUSY_KINDS, 10, mine, effect)).await?;
    assert!(
        busy < MOST,
        "the busy check of the backlog kind read {busy} buffers:\n{plan}"
    );
    // The backlog's own kind, as plain or as effect jobs (the lease's two sets): the probe, then
    // per leased job its row and the new row version's index entries (201 buffers for ten jobs),
    // never the backlog.
    for limit in [10, 40] {
        for (kinds, effects) in [(mine, effect), (other, mine)] {
            let (lease, plan) = buffers(&c, &bound(LEASE, limit, kinds, effects)).await?;
            let most = MOST + PER_LEASED * u64::from(limit);
            assert!(
                lease < most,
                "a lease of {limit} backlog jobs ({kinds}, effects {effects}) read {lease} \
                 buffers, at most {most}:\n{plan}"
            );
        }
    }
    Ok(())
}

// ── Lease kind overlap guard | #51 follow-up ──

/// The lease's guard against a kind in both sets (`f` leaves out what `p` took), run on the SQL
/// itself: [`zn_sql::queue`]'s builder refuses such an ask with a `debug_assert`, so a release build
/// is the only other way to reach it. Three jobs of a kind asked as plain and as effect, two of an
/// effect-only kind: each job is leased exactly once, the shared kind as plain. Measured on Postgres
/// 18 with the guard taken out, this still passes (`f` does not return the rows `p` locked in the
/// same statement), so the test pins the outcome the guard promises, whatever the plan does.
#[tokio::test]
async fn a_kind_in_both_sets_is_leased_once_as_plain() -> Result {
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
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
             SELECT 1, k, '{}', 3, now() - make_interval(secs => g) \
             FROM (VALUES ('both', 1), ('both', 2), ('both', 3), ('eff', 4), ('eff', 5)) AS v(k, g)",
        )
        .await?;
    let (c, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c
        .query(&bound(LEASE, 10, r#"["both"]"#, r#"["both","eff"]"#), &[])
        .await;
    c.batch_execute("ROLLBACK").await?;
    let mut leased: Vec<(i64, String, bool)> = rows?
        .iter()
        .map(|r| {
            (
                r.get::<_, i64>(1),
                r.get::<_, String>(2),
                r.get::<_, bool>(9),
            )
        })
        .collect();
    leased.sort_unstable();
    let ids: std::collections::BTreeSet<i64> = leased.iter().map(|l| l.0).collect();
    assert_eq!(ids.len(), 5, "every job once: {leased:?}");
    assert_eq!(leased.len(), 5, "no job twice: {leased:?}");
    for (job, kind, effect) in &leased {
        assert_eq!(
            *effect,
            kind == "eff",
            "job {job} of {kind} leased as effect {effect}"
        );
    }
    Ok(())
}
