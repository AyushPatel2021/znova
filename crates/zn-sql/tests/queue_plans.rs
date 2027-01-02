//! The queue's plan gate (audit 3 T6, CLAUDE.md rules 17 and 18): with 1,000,000 ready jobs of one
//! kind in one tenant, a lease of another kind, the busy check and a tick's firings (#664: the busy
//! check folded into the insert) each read fewer than 100 buffers,
//! and a lease of the backlog kind reads in proportion to its limit ([`PER_LEASED`] per job), never
//! the backlog, as does a give-back of leased jobs by their tokens (#663: a primary key probe each). The hourly purge reads `zn_job__finished__ix` (`jobs-0003-purge`): with 220,000
//! finished jobs still inside their retention it reads fewer than 100 buffers when nothing is due,
//! and a page of due jobs reads in proportion to the page. With 200,000 running jobs whose lease ran
//! out on their last attempt, one lease buries exactly its bound and reads in proportion to it
//! ([`PER_BURIED`] per job), never the backlog, and its candidates read none of them; a give-back
//! of leased jobs beside them probes the primary key per job. With 100,000
//! due jobs of kinds no worker runs (#598), a lease of another kind reads in proportion to its limit,
//! and one past the grace buries a page of each state and reads in proportion to it. The parked
//! state (`jobs-0010-parked`, #753) moves none of these plans, its index serves the unpark and the
//! parked tenants' listing, and its check is validated while a writer's transaction stays open. The
//! index by kind serves them once `jobs-0015-drop-parked-ix` dropped the older one, and the pages of
//! the unpark, the purge and the requeue keep their plan when the statistics do not know the
//! tenant's jobs (#1028).
mod common;

use std::error::Error;

use common::id;
use tokio_postgres::{Client, NoTls};
use zn_sql::TENANT_SETTING;
use zn_sql::across::{self, DEFAULT_ACROSS_ROLE};
use zn_sql::admin::Admin;
use zn_sql::control::Migrator;
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_sql::queue::{
    BUSY_KINDS, FIRINGS, GIVE_BACK, LEASE, PICK_BY_ID, PICK_BY_KIND, PURGE, REQUEUE, UNPARK,
};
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
    loaded(
        &owner,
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
    m.apply(&parked_kind()?).await?;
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
/// and, for the lease, as many effect jobs of `effects`, a burial of at most 100 and no burial of
/// jobs without a handler (no grace; [`unhandled`] binds one) (the statements cast every parameter,
/// so the literals take the same types).
fn bound(sql: &str, limit: u32, kinds: &str, effects: &str) -> String {
    sql.replace("$11", "false")
        .replace("$10", "1000")
        .replace("$9", "NULL")
        .replace("$8", &format!("'{kinds}'"))
        .replace("$7", "100")
        .replace("$6", &format!("'{effects}'"))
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
    // A tick's firings: one of another kind is enqueued, one of the backlog kind is skipped as
    // busy; neither reads the backlog.
    for kind in ["other", "backlog"] {
        buffers(&c, &firings(kind)).await?;
        let (fired, plan) = buffers(&c, &firings(kind)).await?;
        assert!(
            fired < MOST,
            "the firing of a {kind} job read {fired} buffers:\n{plan}"
        );
    }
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
    // Leased jobs given back by their tokens (the shutdown's cut, a lost commit): their rows and
    // new row versions, never the backlog (a large running set: below, beside the burial backlog).
    c.batch_execute(
        "UPDATE zn_job SET state = 'running', attempts = 1, lease_token = 'gone', \
         lease_until = now() + interval '30 seconds' WHERE tenant_id = 1 AND id <= 40",
    )
    .await?;
    for n in [10, 40] {
        buffers(&c, &give_back(n)).await?;
        let (given, plan) = buffers(&c, &give_back(n)).await?;
        let most = MOST + PER_LEASED * u64::from(n);
        assert!(
            given < most,
            "a give-back of {n} jobs read {given} buffers, at most {most}:\n{plan}"
        );
    }
    Ok(())
}

// ── the purge reads its index | job purge index ──

/// What each job a purge page deletes may add: its entry in the purge's index, its lock, and its heap
/// page read again by its place and written.
const PER_PURGED: u64 = 6;

/// A database with the queue (`jobs-0001-queue` to `jobs-0003-purge`) holding, for tenant 1, 200,000
/// `done` and 20,000 `dead` jobs finished within the last day and 5,000 `done` jobs finished eight days
/// ago, vacuumed.
async fn finished() -> Result<(TestDb, Client)> {
    let t = TestDb::new("sqlplan", "SELECT 1").await?;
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
    let owner = Admin::connect(t.owner_url()).await?;
    loaded(
        &owner,
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, finished_at) \
         SELECT 1, 'work', '{}', 3, CASE WHEN g <= 20000 THEN 'dead' ELSE 'done' END, \
         CASE WHEN g > 220000 THEN now() - interval '8 days' \
         ELSE now() - make_interval(secs => g % 80000) END \
         FROM generate_series(1, 225000) AS g",
    )
    .await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0002-lease",
        ops: zn_sql::queue::lease_indexes()?,
    })
    .await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0003-purge",
        ops: zn_sql::queue::purge_index()?,
    })
    .await?;
    m.unlock().await?;
    owner.script("VACUUM (ANALYZE) zn_job").await?;
    let (client, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok((t, client))
}

/// [`PURGE`] for tenant 1 with its parameters written in: `done` kept `done_days`, `dead` thirty
/// days, a page of 1,000.
fn purge(done_days: u32) -> String {
    PURGE
        .replace("$4", "1000")
        .replace("$3", &(30 * 86_400).to_string())
        .replace("$2", &(done_days * 86_400).to_string())
        .replace("$1", "1")
}

#[tokio::test]
async fn the_purge_reads_only_what_is_due() -> Result {
    let (_t, c) = finished().await?;
    // The first run warms the catalog; the second is measured.
    buffers(&c, &purge(9)).await?;
    // Kept nine days, nothing is due: the index answers without a row.
    let (idle, plan) = buffers(&c, &purge(9)).await?;
    assert!(
        plan.contains("zn_job__finished__ix"),
        "the purge did not read its index:\n{plan}"
    );
    assert!(
        idle < MOST,
        "a purge with nothing due read {idle} buffers:\n{plan}"
    );
    // Kept a week, the 5,000 jobs of eight days ago are due: a page reads its 1,000.
    let (page, plan) = buffers(&c, &purge(7)).await?;
    assert!(
        plan.contains("zn_job__finished__ix"),
        "the purge did not read its index:\n{plan}"
    );
    let most = MOST + PER_PURGED * 1000;
    assert!(
        page < most,
        "a purge page read {page} buffers, at most {most}:\n{plan}"
    );
    Ok(())
}

// ── the lease buries a bounded page | lease burial bound ──

/// What each job a lease buries may add: its key in the lease index, its row and the index entries of
/// its new row version.
const PER_BURIED: u64 = 25;

/// A database with the queue (`jobs-0001-queue`, `jobs-0002-lease`, `jobs-0004-lease-kinds`) and
/// `sql-0001-across` (the running jobs' `lease_until` index), as the server's start applies them,
/// holding, for tenant 1, 200,000 running jobs whose lease ran out on their last attempt, vacuumed.
async fn expired() -> Result<(TestDb, Client)> {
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
    let owner = Admin::connect(t.owner_url()).await?;
    loaded(
        &owner,
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, \
         lease_until, lease_token) \
         SELECT 1, 'work', '{}', 1, 1, 'running', now() - make_interval(secs => g), 'gone' \
         FROM generate_series(1, 200000) AS g",
    )
    .await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0002-lease",
        ops: zn_sql::queue::lease_indexes()?,
    })
    .await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0004-lease-kinds",
        ops: zn_sql::queue::lease_kind_indexes()?,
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

/// The burial count of [`LEASE`] (the first column) in tenant 1's transaction, rolled back.
async fn buried(c: &Client, sql: &str) -> Result<i64> {
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c.query(sql, &[]).await;
    c.batch_execute("ROLLBACK").await?;
    let rows = rows?;
    let first = rows.first().ok_or("the lease answered no row")?;
    Ok(first.get(0))
}

#[tokio::test]
async fn a_lease_buries_at_most_its_bound_of_a_large_backlog() -> Result {
    let (_t, c) = expired().await?;
    let lease = bound(LEASE, 10, r#"["work"]"#, r#"["test:effect"]"#);
    // The first run warms the catalog; the second is measured.
    buffers(&c, &lease).await?;
    let (_, plan) = buffers(&c, &lease).await?;
    let read = cte_buffers(&plan, "x")? + cte_buffers(&plan, "b")?;
    let most = MOST + PER_BURIED * 100;
    assert!(
        read < most,
        "a burial of 100 of 200,000 read {read} buffers, at most {most}:\n{plan}"
    );
    assert_eq!(buried(&c, &lease).await?, 100, "the bound of `bound`");
    // The expired branch of the lease's own kind reads the jobs with attempts left only
    // (`zn_job__kind_lease__ix`, #598), never the last attempts waiting for their burial.
    let p = cte_buffers(&plan, "p")?;
    assert!(
        p < MOST,
        "the candidates beside a burial backlog of 200,000 read {p} buffers:\n{plan}"
    );
    let one = bound(
        &LEASE.replace("$7", "1"),
        10,
        r#"["work"]"#,
        r#"["test:effect"]"#,
    );
    assert_eq!(buried(&c, &one).await?, 1);
    // A give-back by token beside 200,000 running jobs of its tenant probes the primary key per
    // listed job (#663), never the tenant's running set.
    for n in [10, 40] {
        buffers(&c, &give_back(n)).await?;
        let (given, plan) = buffers(&c, &give_back(n)).await?;
        let most = MOST + PER_LEASED * u64::from(n);
        assert!(
            given < most,
            "a give-back of {n} of 200,000 running jobs read {given} buffers, at most {most}:\n{plan}"
        );
        assert!(plan.contains("zn_job__id__pk"), "{plan}");
    }
    Ok(())
}

/// The buffers (shared hits and reads) the first `Buffers:` line under `CTE <name>` of a plan from
/// [`buffers`] reports: what that CTE's own nodes read.
fn cte_buffers(plan: &str, name: &str) -> Result<u64> {
    let head = format!("CTE {name}");
    let mut lines = plan
        .lines()
        .map(str::trim_start)
        .skip_while(|line| *line != head)
        .skip(1);
    let counts = lines
        .find_map(|line| line.strip_prefix("Buffers:"))
        .ok_or_else(|| format!("no Buffers line under {head} in:\n{plan}"))?;
    let mut total = 0;
    for part in counts.split_whitespace() {
        if let Some(n) = part
            .strip_prefix("hit=")
            .or_else(|| part.strip_prefix("read="))
        {
            total += n.trim_end_matches(',').parse::<u64>()?;
        }
    }
    Ok(total)
}

/// Runs `insert` (as the owner) into a `zn_job` that autovacuum leaves alone: each fixture vacuums
/// and analyzes it itself once the indexes are built. An automatic analyze of the freshly loaded
/// table could otherwise deadlock with `sql-0001-across` (#586): the migration's `REVOKE` updates
/// the table's catalog row in its open transaction, the analyze holds its lock on the table and
/// waits for that transaction to write its statistics in place, and the migration's
/// `DROP POLICY` then waits for the analyze's lock (`40P01`). The server's start tries a lost
/// deadlock again (zn-server `migrate`); these fixtures apply the migration once.
async fn loaded(owner: &Admin, insert: &str) -> Result {
    owner
        .script("ALTER TABLE zn_job SET (autovacuum_enabled = off)")
        .await?;
    owner.script(insert).await?;
    Ok(())
}

// ── a backlog of kinds no worker runs | lease kinds (#598) ──

/// A database as [`expired`] builds it, holding for tenant 1 50,000 running jobs of five kinds no
/// worker here runs, each with attempts left and its lease run out one minute to an hour ago (as a
/// crash or a rolling deploy leaves them), 50,000 ready jobs of three such kinds due one minute to two
/// hours ago, and 10 ready `work` jobs, vacuumed.
async fn foreign() -> Result<(TestDb, Client)> {
    queue_with(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, run_at, \
         lease_until, lease_token) \
         SELECT 1, 'gone:' || (g % 5), '{}', 5, 1, 'running', now() - interval '2 hours', \
         now() - make_interval(secs => 60 + g % 3600), 'gone' FROM generate_series(1, 50000) AS g; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
         SELECT 1, 'left:' || (g % 3), '{}', 5, now() - make_interval(secs => 60 + g % 7200) \
         FROM generate_series(1, 50000) AS g; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
         SELECT 1, 'work', '{}', 5, now() - interval '1 second' FROM generate_series(1, 10)",
    )
    .await
}

/// [`bound`] with the burial of jobs without a handler on: `known` the worker's kinds, a grace of
/// `grace` seconds, a burial page of `page`.
fn unhandled(limit: u32, known: &str, grace: u64, page: u32) -> String {
    bound(
        &LEASE
            .replace("$11", "false")
            .replace("$10", "1000")
            .replace("$9", &grace.to_string())
            .replace("$8", &format!("'{known}'"))
            .replace("$7", &page.to_string()),
        limit,
        known,
        r#"["test:effect"]"#,
    )
}

/// The unhandled count of [`LEASE`] (its last column) in tenant 1's transaction, rolled back.
async fn unhandled_count(c: &Client, sql: &str) -> Result<i64> {
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c.query(sql, &[]).await;
    c.batch_execute("ROLLBACK").await?;
    let rows = rows?;
    let first = rows.first().ok_or("the lease answered no row")?;
    Ok(first.get(11))
}

#[tokio::test]
async fn a_backlog_of_kinds_no_worker_runs_never_slows_a_lease() -> Result {
    let (_t, c) = foreign().await?;
    let work = r#"["work"]"#;
    let lease = bound(LEASE, 10, work, r#"["test:effect"]"#);
    // Within the grace (none of the backlog is old enough) and with the burial off, a lease of ten
    // `work` jobs reads in proportion to them: the five foreign kinds' expired jobs are five empty
    // ranges of `zn_job__kind_lease__ix` it never enters, and the walks of the kinds one descent
    // each. Before #598 the expired branch walked all 50,000 (244 ms, 150,000 buffers).
    for sql in [lease.clone(), unhandled(10, work, 1_000_000_000, 100)] {
        buffers(&c, &sql).await?;
        let (read, plan) = buffers(&c, &sql).await?;
        let most = MOST + PER_LEASED * 10;
        assert!(
            read < most,
            "a lease of 10 beside 100,000 jobs of other kinds read {read} buffers, at most \
             {most}:\n{plan}"
        );
        assert_eq!(
            unhandled_count(&c, &sql).await?,
            0,
            "nothing past the grace"
        );
    }
    // Past an hour's grace, a page of 100 of each state is buried, and the lease reads in
    // proportion to them, never the backlog.
    let page = unhandled(10, work, 3600, 100);
    let (read, plan) = buffers(&c, &page).await?;
    let most = MOST + PER_LEASED * 10 + PER_BURIED * 200;
    assert!(
        read < most,
        "a lease burying 200 of 100,000 read {read} buffers, at most {most}:\n{plan}"
    );
    assert_eq!(unhandled_count(&c, &page).await?, 200);
    // A kind the worker knows is never buried as unknown, whatever its age.
    let known = r#"["left:0","left:1","left:2","gone:0","gone:1","gone:2","gone:3","gone:4"]"#;
    assert_eq!(
        unhandled_count(&c, &unhandled(0, known, 3600, 100)).await?,
        0
    );
    Ok(())
}

/// A database with the queue (`jobs-0001-queue`, `jobs-0002-lease`, `jobs-0004-lease-kinds`,
/// `jobs-0008-running-kind`: its plans must not move to the running-kind index) and
/// `sql-0001-across`, as the server's start applies them, holding what `insert` loads, vacuumed.
async fn queue_with(insert: &str) -> Result<(TestDb, Client)> {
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
    let owner = Admin::connect(t.owner_url()).await?;
    loaded(&owner, insert).await?;
    for (id, ops) in [
        ("jobs-0002-lease", zn_sql::queue::lease_indexes()?),
        (
            "jobs-0004-lease-kinds",
            zn_sql::queue::lease_kind_indexes()?,
        ),
        (
            "jobs-0008-running-kind",
            zn_sql::queue::running_kind_index()?,
        ),
    ] {
        m.apply(&FrameworkMigration { id, ops }).await?;
    }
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

/// The worker's kinds in the busy fixture: `busy:0` to `busy:199`, as a JSON array.
fn busy_kinds() -> String {
    let kinds: Vec<String> = (0..200).map(|k| format!("\"busy:{k}\"")).collect();
    format!("[{}]", kinds.join(","))
}

/// Whether the plan entered `zn_job__kind_lease__ix`, the expired branch's index: some scan of it
/// that is not marked `never executed`.
fn expired_branch_ran(plan: &str) -> bool {
    plan.lines()
        .any(|l| l.contains("using zn_job__kind_lease__ix") && !l.contains("never executed"))
}

#[tokio::test]
async fn a_busy_tenant_pays_for_its_kinds_only_once_a_lease_ran_out() -> Result {
    // 2,000 live leases over 200 kinds the worker runs, nothing expired (rv659's case).
    let (_t, c) = queue_with(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, run_at, \
         lease_until, lease_token) \
         SELECT 1, 'busy:' || (g % 200), '{}', 5, 1, 'running', now() - interval '1 minute', \
         now() + interval '1 hour', 'live' FROM generate_series(1, 2000) AS g",
    )
    .await?;
    let kinds = busy_kinds();
    let lease = unhandled(10, &kinds, 3600, 100);
    buffers(&c, &lease).await?;
    let (_, plan) = buffers(&c, &lease).await?;
    // The running walk stops at its gate, one descent of the running jobs' `lease_until` index: it
    // walked 200 kinds on every lease before (406 buffers).
    let sk = cte_buffers(&plan, "sk")?;
    assert!(
        sk < 10,
        "the running kinds' walk read {sk} buffers:\n{plan}"
    );
    // And the expired branch never enters its index: it probed each of the 200 kinds before.
    assert!(!expired_branch_ran(&plan), "{plan}");
    // One lease that ran out opens both: its job is leased again.
    c.batch_execute(
        "UPDATE zn_job SET lease_until = now() - interval '1 minute' \
         WHERE id = (SELECT min(id) FROM zn_job)",
    )
    .await?;
    let (_, plan) = buffers(&c, &lease).await?;
    assert!(expired_branch_ran(&plan), "{plan}");
    assert!(cte_buffers(&plan, "sk")? > sk, "{plan}");
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c.query(&lease, &[]).await;
    c.batch_execute("ROLLBACK").await?;
    let leased = rows?
        .iter()
        .filter(|r| r.get::<_, Option<i64>>(1).is_some())
        .count();
    assert_eq!(leased, 1, "the job whose lease ran out");
    Ok(())
}

/// Runs `sql` (a bound [`LEASE`]) in tenant 1's transaction and commits: its unhandled count.
async fn unhandled_committed(c: &Client, sql: &str) -> Result<i64> {
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c.query(sql, &[]).await;
    c.batch_execute(if rows.is_ok() { "COMMIT" } else { "ROLLBACK" })
        .await?;
    let rows = rows?;
    let first = rows.first().ok_or("the lease answered no row")?;
    Ok(first.get(11))
}

#[tokio::test]
async fn the_kind_walk_reaches_the_kinds_past_its_bound_once_the_first_are_buried() -> Result {
    // Three kinds no worker runs, one ready job each, two hours past their time.
    let (_t, c) = queue_with(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
         SELECT 1, 'old:' || k, '{}', 5, now() - interval '2 hours' \
         FROM unnest(ARRAY['a', 'b', 'c']) AS k",
    )
    .await?;
    // A walk of two kinds ($10): the first lease buries the jobs of `old:a` and `old:b`, the next
    // one reaches `old:c`, and then nothing is left.
    let lease = unhandled(0, r#"["work"]"#, 3600, 100).replace("1000::int8", "2::int8");
    assert!(!lease.contains("1000::int8"), "{lease}");
    assert_eq!(unhandled_committed(&c, &lease).await?, 2);
    assert_eq!(unhandled_committed(&c, &lease).await?, 1);
    assert_eq!(unhandled_committed(&c, &lease).await?, 0);
    let left = c
        .query_one(
            "SELECT count(*) FROM zn_job WHERE state = 'dead' AND last_error LIKE 'ZN-J820:%'",
            &[],
        )
        .await?;
    assert_eq!(left.get::<_, i64>(0), 3);
    Ok(())
}

// ── a tick's firings, the busy check folded in | tick in two round trips (#664) ──

/// [`FIRINGS`] for one job of `kind` of tenant 1, its parameters written in as literals.
fn firings(kind: &str) -> String {
    let jobs = format!(
        r#"[{{"kind": "{kind}", "payload": {{}}, "run_as_user": null, "run_as_role": "sales:manager", "max_attempts": 1, "delay": 0, "key": "plan:{kind}"}}]"#
    );
    FIRINGS
        .replace("$2", &format!("'{jobs}'"))
        .replace("$1", "1")
}

// ── leased jobs given back by their tokens | shutdown and lost commits (#663) ──

/// [`GIVE_BACK`] of the running jobs 1 to `n` of tenant 1 by their token (`gone`, as both fixtures
/// lease them), its parameters written in as literals.
fn give_back(n: u32) -> String {
    let jobs: Vec<String> = (1..=n)
        .map(|id| format!(r#"{{"id": {id}, "token": "gone"}}"#))
        .collect();
    GIVE_BACK
        .replace("$3", "NULL")
        .replace("$2", &format!("'[{}]'", jobs.join(", ")))
        .replace("$1", "1")
}

// ── a requeue page reads the dead-kind index | requeue of a dead job (#660) ──

/// What each dead job a requeue page picks may add: its index entry, its heap page and the lock it
/// writes there.
const PER_PICKED: u64 = 4;

/// Dead `work` jobs past the keep period that the purge has not deleted yet: one sweep page
/// (`ZN_JOBS_SWEEP_PAGE`, 1,000) behind.
const BACKLOG: u64 = 1_000;

/// A database with the queue and its indexes up to `jobs-0007-dead-kind`, holding, for tenant 1,
/// 100,000 dead `work` jobs and 100,000 dead jobs of fifty other kinds, interleaved by id and buried
/// within the last day, behind [`BACKLOG`] more of each past the keep period with the lowest ids (a
/// sweep one page behind, which the first page walks before it finds a row to take), vacuumed.
async fn dead_jobs() -> Result<(TestDb, Client)> {
    let t = TestDb::new("sqlplan", "SELECT 1").await?;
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
    let owner = Admin::connect(t.owner_url()).await?;
    loaded(
        &owner,
        "INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, attempts, state, \
         finished_at) SELECT 1, CASE WHEN g % 2 = 0 THEN 'work' ELSE 'other' || (g % 50) END, \
         '{}', 'sales:manager', 3, 3, 'dead', CASE WHEN g <= 2000 THEN now() - interval '40 days' \
         ELSE now() - make_interval(secs => g % 80000) END \
         FROM generate_series(1, 202000) AS g",
    )
    .await?;
    for (id, ops) in [
        ("jobs-0002-lease", zn_sql::queue::lease_indexes()?),
        ("jobs-0003-purge", zn_sql::queue::purge_index()?),
        (
            "jobs-0004-lease-kinds",
            zn_sql::queue::lease_kind_indexes()?,
        ),
        ("jobs-0007-dead-kind", zn_sql::queue::dead_kind_index()?),
    ] {
        m.apply(&FrameworkMigration { id, ops }).await?;
    }
    m.unlock().await?;
    owner.script("VACUUM (ANALYZE) zn_job").await?;
    let (client, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok((t, client))
}

/// [`PICK_BY_KIND`] of tenant 1's `work` jobs after `after`, at most `page`, a month's keep period,
/// its parameters written in as literals.
fn pick_kind(after: i64, page: u32) -> String {
    PICK_BY_KIND
        .replace("$5", &page.to_string())
        .replace("$4", "2592000")
        .replace("$3", &after.to_string())
        .replace("$2", "'work'")
        .replace("$1", "1")
}

#[tokio::test]
async fn a_requeue_page_reads_in_proportion_to_the_page_never_to_the_dead_jobs() -> Result {
    let (_t, c) = dead_jobs().await?;
    for (after, page) in [(0, 500), (0, 1000), (100_000, 500), (100_000, 1000)] {
        buffers(&c, &pick_kind(after, page)).await?;
        let (read, plan) = buffers(&c, &pick_kind(after, page)).await?;
        // The first page also walks the backlog past the keep period (decisions 2.3 "Scope").
        let walked = if after == 0 { BACKLOG } else { 0 };
        let most = MOST + PER_PICKED * (u64::from(page) + walked);
        assert!(
            read < most,
            "a page of {page} after {after} read {read} buffers, at most {most}:\n{plan}"
        );
        assert!(plan.contains("zn_job__dead_kind__ix"), "{plan}");
    }
    let one = PICK_BY_ID
        .replace("$3", "2592000")
        .replace("$2", "100000")
        .replace("$1", "1");
    buffers(&c, &one).await?;
    let (read, plan) = buffers(&c, &one).await?;
    assert!(read < MOST, "a pick by id read {read} buffers:\n{plan}");
    assert!(plan.contains("zn_job__id__pk"), "{plan}");
    Ok(())
}

// ── the busy and firing probes read the running-kind index | running jobs by kind (#717) ──

/// A database with the queue and every index of its framework migrations up to
/// `jobs-0008-running-kind`, and `sql-0001-across`, holding, for tenant 1, 90,000 running jobs of ten
/// kinds with live leases (`run:0` to `run:9`, attempts left), one running job of `last` on its last
/// attempt (outside `zn_job__kind_lease__ix`) and 210,000 ready `backlog` jobs (the review of
/// 2026-12-26's shape: a firing of a kind with no job read 1.01M rows in a sequential scan), vacuumed.
async fn running_backlog() -> Result<(TestDb, Client)> {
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
    m.apply(&parked_kind()?).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    loaded(
        &owner,
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, run_at, \
         lease_until, lease_token) \
         SELECT 1, 'run:' || (g % 10), '{}', 5, 1, 'running', now() - interval '1 minute', \
         now() + interval '1 hour', 'live' FROM generate_series(1, 90000) AS g; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, run_at, \
         lease_until, lease_token) VALUES (1, 'last', '{}', 3, 3, 'running', \
         now() - interval '1 minute', now() + interval '1 hour', 'live'); \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
         SELECT 1, 'backlog', '{}', 3, now() - make_interval(secs => g % 3600) \
         FROM generate_series(1, 210000) AS g",
    )
    .await?;
    for (id, ops) in [
        ("jobs-0002-lease", zn_sql::queue::lease_indexes()?),
        ("jobs-0003-purge", zn_sql::queue::purge_index()?),
        (
            "jobs-0004-lease-kinds",
            zn_sql::queue::lease_kind_indexes()?,
        ),
        ("jobs-0007-dead-kind", zn_sql::queue::dead_kind_index()?),
        (
            "jobs-0008-running-kind",
            zn_sql::queue::running_kind_index()?,
        ),
    ] {
        m.apply(&FrameworkMigration { id, ops }).await?;
    }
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

/// The kinds [`BUSY_KINDS`] answers for `kinds` in tenant 1, sorted.
async fn busy_of(c: &Client, kinds: &str) -> Result<Vec<String>> {
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = c.query(&bound(BUSY_KINDS, 10, kinds, "[]"), &[]).await;
    c.batch_execute("ROLLBACK").await?;
    let mut busy: Vec<String> = rows?.iter().map(|r| r.get(0)).collect();
    busy.sort();
    Ok(busy)
}

#[tokio::test]
async fn the_busy_and_firing_probes_never_walk_the_running_jobs() -> Result {
    let (_t, c) = running_backlog().await?;
    // The busy check of a kind with no job, of a running kind, of the one on its last attempt, and
    // of the ready backlog: each a probe, the running branch on the running-kind index.
    for kinds in [
        r#"["none"]"#,
        r#"["run:3"]"#,
        r#"["last"]"#,
        r#"["backlog"]"#,
    ] {
        let sql = bound(BUSY_KINDS, 10, kinds, "[]");
        buffers(&c, &sql).await?;
        let (busy, plan) = buffers(&c, &sql).await?;
        assert!(
            busy < MOST,
            "the busy check of {kinds} read {busy} buffers:\n{plan}"
        );
        if kinds != r#"["backlog"]"# {
            assert!(
                plan.contains("zn_job__running_kind__ix"),
                "{kinds}:\n{plan}"
            );
        }
    }
    // A tick's firings: one of a kind with no job is enqueued, one of a running kind and the one
    // on its last attempt are skipped as busy; none walks the running jobs.
    for kind in ["none", "run:3", "last"] {
        buffers(&c, &firings(kind)).await?;
        let (fired, plan) = buffers(&c, &firings(kind)).await?;
        assert!(
            fired < MOST,
            "the firing of a {kind} job read {fired} buffers:\n{plan}"
        );
        assert!(plan.contains("zn_job__running_kind__ix"), "{kind}:\n{plan}");
    }
    // The answers are the ones the probes stand for.
    assert_eq!(
        busy_of(&c, r#"["none", "run:3", "last", "backlog"]"#).await?,
        ["backlog", "last", "run:3"]
    );
    Ok(())
}

// ── no statement reads the state index | drop the state index (#595) ──

/// The state index `jobs-0001-queue` builds and `jobs-0009-drop-state-ix` drops.
const STATE_INDEX: &str = "zn_job__state__ix";

/// A database with the queue and every index of its framework migrations up to
/// `jobs-0008-running-kind` (so `zn_job__state__ix` still in place), `sql-0001-across` and
/// `sql-0002-guard`, holding every state: for tenant 1, 200,000 ready `backlog` jobs, 50,000 running
/// jobs of ten kinds with live leases, 1,000 running jobs of five kinds whose lease ran out with
/// attempts left, 500 running jobs on their last attempt, 100,000 `done` jobs finished within the
/// last day and 5,000 eight days ago, 20,000 dead jobs of fifty-one kinds buried within the last day;
/// for tenants 2 to 51, ten ready and ten running jobs each; vacuumed.
async fn every_state() -> Result<(TestDb, Client, Migrator)> {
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
    let owner = Admin::connect(t.owner_url()).await?;
    loaded(
        &owner,
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
         SELECT 1, 'backlog', '{}', 3, now() - make_interval(secs => g % 3600) \
         FROM generate_series(1, 200000) AS g; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, run_at, \
         lease_until, lease_token) \
         SELECT 1, 'run:' || (g % 10), '{}', 5, 1, 'running', now() - interval '1 minute', \
         now() + interval '1 hour', 'live' FROM generate_series(1, 50000) AS g; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, run_at, \
         lease_until, lease_token) \
         SELECT 1, 'gone:' || (g % 5), '{}', 5, 1, 'running', now() - interval '1 hour', \
         now() - make_interval(secs => 60 + g), 'lost' FROM generate_series(1, 1000) AS g; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, run_at, \
         lease_until, lease_token) \
         SELECT 1, 'work', '{}', 3, 3, 'running', now() - interval '1 minute', \
         now() + interval '1 hour', 'live' FROM generate_series(1, 500) AS g; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, finished_at) \
         SELECT 1, 'work', '{}', 3, 1, 'done', CASE WHEN g > 100000 THEN now() - interval '8 days' \
         ELSE now() - make_interval(secs => g % 80000) END FROM generate_series(1, 105000) AS g; \
         INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, attempts, state, \
         finished_at) SELECT 1, CASE WHEN g % 2 = 0 THEN 'work' ELSE 'other' || (g % 50) END, '{}', \
         'sales:manager', 3, 3, 'dead', now() - make_interval(secs => g % 80000) \
         FROM generate_series(1, 20000) AS g; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, run_at, \
         lease_until, lease_token) \
         SELECT t, 'probe', '{}', 3, CASE WHEN g % 2 = 0 THEN 1 ELSE 0 END, \
         CASE WHEN g % 2 = 0 THEN 'running' ELSE 'ready' END, \
         now() + make_interval(secs => g * 60 - 600), \
         CASE WHEN g % 2 = 0 THEN now() + make_interval(secs => g * 60 - 600) END, \
         CASE WHEN g % 2 = 0 THEN 'live' END \
         FROM generate_series(2, 51) AS t, generate_series(1, 20) AS g",
    )
    .await?;
    for (id, ops) in [
        ("jobs-0002-lease", zn_sql::queue::lease_indexes()?),
        ("jobs-0003-purge", zn_sql::queue::purge_index()?),
        (
            "jobs-0004-lease-kinds",
            zn_sql::queue::lease_kind_indexes()?,
        ),
        ("jobs-0007-dead-kind", zn_sql::queue::dead_kind_index()?),
        (
            "jobs-0008-running-kind",
            zn_sql::queue::running_kind_index()?,
        ),
    ] {
        m.apply(&FrameworkMigration { id, ops }).await?;
    }
    for entry in across::framework_migrations(&app, &across_role)? {
        m.apply(&entry).await?;
    }
    for entry in zn_sql::wave::framework_migrations(&app)? {
        m.apply(&entry).await?;
    }
    owner.script("VACUUM (ANALYZE) zn_job").await?;
    let (client, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok((t, client, m))
}

/// A statement that reads `zn_job` by state: its name, its parameter types for `PREPARE` (empty
/// where every parameter is cast in the text), its text, the arguments of an `EXECUTE` and the
/// indexes its plan reads in both plan modes.
struct Reader {
    name: &'static str,
    types: &'static str,
    sql: &'static str,
    args: String,
    reads: &'static [&'static str],
}

/// Every statement of the queue that names a state (`zn_sql::queue` and the two listings of
/// `zn_sql::across`), its arguments those of a busy tenant 1. The guarded ends of a lease
/// (complete, retry, bury, later) are left out: each names its row by the primary key
/// (`tenant_id = $1 AND id = $2`), which no other index can beat.
fn readers() -> Vec<Reader> {
    let firing = r#"[{"kind": "none", "payload": {}, "run_as_user": null, "run_as_role": "sales:manager", "max_attempts": 1, "delay": 0, "key": "plan:none"}]"#;
    vec![
        Reader {
            name: "busy kinds",
            types: "",
            sql: BUSY_KINDS,
            args: r#"1, '["none", "run:3", "work", "backlog"]'"#.to_owned(),
            reads: &["zn_job__running_kind__ix", "zn_job__kind_ready__ix"],
        },
        Reader {
            name: "firings",
            types: "",
            sql: FIRINGS,
            args: format!("1, '{firing}'"),
            reads: &["zn_job__running_kind__ix", "zn_job__kind_ready__ix"],
        },
        Reader {
            name: "lease",
            types: "",
            sql: LEASE,
            args: r#"1, 10, 30, '["backlog", "run:3"]', 2, '["none"]', 100, '["backlog", "run:3"]', 3600, 1000, false"#
                .to_owned(),
            reads: &["zn_job__kind_ready__ix", "zn_job__last_attempt__ix"],
        },
        Reader {
            name: "give-back",
            types: "",
            sql: GIVE_BACK,
            args: r#"1, '[{"id": 200001, "token": "live"}, {"id": 200002, "token": "live"}]', NULL"#
                .to_owned(),
            reads: &["zn_job__id__pk"],
        },
        Reader {
            name: "purge",
            types: "",
            sql: PURGE,
            args: format!("1, {}, {}, 1000", 7 * 86_400, 30 * 86_400),
            reads: &["zn_job__finished__ix"],
        },
        Reader {
            name: "requeue pick by kind",
            types: "",
            sql: PICK_BY_KIND,
            args: "1, 'work', 0, 2592000, 500".to_owned(),
            reads: &["zn_job__dead_kind__ix"],
        },
        Reader {
            name: "requeue pick by id",
            types: "",
            sql: PICK_BY_ID,
            args: "1, 356600, 2592000".to_owned(),
            reads: &["zn_job__id__pk"],
        },
        Reader {
            name: "requeue",
            types: "",
            sql: REQUEUE,
            args: "1, '{356600,356602}', 2".to_owned(),
            reads: &["zn_job__id__pk"],
        },
        Reader {
            name: "queue depth",
            types: "(int4)",
            sql: across::QUEUE_DEPTH_BODY,
            args: "1000".to_owned(),
            reads: &["zn_job__ready__ix", "zn_job__running__ix"],
        },
        Reader {
            name: "due tenants",
            types: "(int8, int8, int8, int4, int4)",
            sql: across::DUE_TENANTS_BODY,
            args: "NULL, NULL, NULL, 100, 1000".to_owned(),
            reads: &["zn_job__ready__ix", "zn_job__running__ix"],
        },
    ]
}

/// The plan of `reader` executed with its arguments in tenant 1's transaction under
/// `plan_cache_mode = mode` (`force_custom_plan`: the arguments planned in as values;
/// `force_generic_plan`: the plan a prepared statement keeps), rolled back. Not run: `EXPLAIN` only,
/// without costs, so two plans compare by their shape (nodes, indexes, conditions), never by cost
/// and row estimates that move when the statistics do (#765).
async fn plan_of(c: &Client, reader: &Reader, mode: &str) -> Result<String> {
    explained(c, reader, mode, "COSTS OFF").await
}

/// [`plan_of`] under other `EXPLAIN` options (`ANALYZE` runs the statement; the rollback undoes it).
async fn explained(c: &Client, reader: &Reader, mode: &str, options: &str) -> Result<String> {
    c.batch_execute("BEGIN").await?;
    c.batch_execute(&format!(
        "SELECT set_config('{TENANT_SETTING}', '1', true); SET LOCAL plan_cache_mode = {mode}; \
         PREPARE zn_t_reader{} AS {}",
        reader.types, reader.sql
    ))
    .await?;
    let rows = c
        .query(
            &format!("EXPLAIN ({options}) EXECUTE zn_t_reader({})", reader.args),
            &[],
        )
        .await;
    c.batch_execute("ROLLBACK; DEALLOCATE ALL").await?;
    Ok(rows?
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Whether `zn_job__state__ix` is in the catalog.
async fn state_index_present(c: &Client) -> Result<bool> {
    Ok(c.query_one(
        "SELECT EXISTS (SELECT 1 FROM pg_indexes WHERE indexname = $1)",
        &[&STATE_INDEX],
    )
    .await?
    .get(0))
}

#[tokio::test]
async fn no_statement_reads_the_state_index_and_its_drop_keeps_every_plan() -> Result {
    let (_t, c, m) = every_state().await?;
    assert!(
        state_index_present(&c).await?,
        "the fixture holds the index"
    );
    // The busy probes read parked jobs too, by their own index (#994).
    m.apply(&parked_kind()?).await?;
    let modes = ["force_custom_plan", "force_generic_plan"];
    let mut before = Vec::new();
    for reader in readers() {
        for mode in modes {
            let plan = plan_of(&c, &reader, mode).await?;
            assert!(
                !plan.contains(STATE_INDEX),
                "{} ({mode}) reads {STATE_INDEX}:\n{plan}",
                reader.name
            );
            for index in reader.reads {
                assert!(
                    plan.contains(index),
                    "{} ({mode}) does not read {index}:\n{plan}",
                    reader.name
                );
            }
            before.push(plan);
        }
    }
    // The contract: the index leaves, and every plan stays as it was.
    m.apply(&FrameworkMigration {
        id: "jobs-0009-drop-state-ix",
        ops: zn_sql::queue::state_index_drop()?,
    })
    .await?;
    assert!(!state_index_present(&c).await?, "the drop left the index");
    let mut after = Vec::new();
    for reader in readers() {
        for mode in modes {
            after.push(plan_of(&c, &reader, mode).await?);
        }
    }
    assert_eq!(before, after, "a plan moved when the index left");
    // Run again (a retry of the step, or the step over a fresh install), the drop is a no-op.
    for op in zn_sql::queue::state_index_drop()? {
        m.apply_op(&op).await?;
    }
    m.unlock().await?;
    // The busy check still reads under its bound with the index gone.
    let sql = bound(BUSY_KINDS, 10, r#"["none", "run:3", "work"]"#, "[]");
    buffers(&c, &sql).await?;
    let (busy, plan) = buffers(&c, &sql).await?;
    assert!(busy < MOST, "the busy check read {busy} buffers:\n{plan}");
    Ok(())
}

// ── how long until the first burial of a job no worker runs | barren back-off (#776) ──

/// A database as [`queue_with`] builds it, holding for tenant 1 100,000 ready jobs of three kinds no
/// worker here runs, due one to eleven minutes ago (inside an hour's grace), vacuumed.
async fn unrun() -> Result<(TestDb, Client)> {
    queue_with(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
         SELECT 1, 'left:' || (g % 3), '{}', 5, now() - make_interval(secs => 60 + g % 600) \
         FROM generate_series(1, 100000) AS g",
    )
    .await
}

/// The burial time of [`LEASE`] (its last column, milliseconds) in tenant 1's transaction after
/// `setup`, rolled back.
async fn bury_in(c: &Client, setup: &str, sql: &str) -> Result<Option<i64>> {
    c.batch_execute("BEGIN").await?;
    c.execute(
        &format!("SELECT set_config('{TENANT_SETTING}', '1', true)"),
        &[],
    )
    .await?;
    let rows = match c.batch_execute(setup).await {
        Ok(()) => c.query(sql, &[]).await,
        Err(e) => Err(e),
    };
    c.batch_execute("ROLLBACK").await?;
    let rows = rows?;
    let first = rows.first().ok_or("the lease answered no row")?;
    Ok(first.get(13))
}

#[tokio::test]
async fn a_lease_that_took_nothing_says_when_its_first_unrun_job_is_buried() -> Result {
    let (_t, c) = unrun().await?;
    let work = r#"["work"]"#;
    let lease = unhandled(10, work, 3600, 100);
    // The oldest of the three kinds' jobs is due 659 seconds ago (`g % 600` reaches 599): buried
    // when the hour's grace runs out, 2,941 seconds from now less the time the test took since
    // (the youngest job would give 3,540 seconds; the bound below leaves ten minutes for the test).
    let ms = bury_in(&c, "", &lease)
        .await?
        .ok_or("no burial time for a tenant with only unrun kinds")?;
    assert!(
        (2_341_000..=2_941_000).contains(&ms),
        "first burial in {ms} ms, not about 2,941 s"
    );
    // The walk of the three kinds is one descent each, never the 100,000 jobs.
    buffers(&c, &lease).await?;
    let (read, plan) = buffers(&c, &lease).await?;
    assert!(
        read < MOST,
        "a lease beside 100,000 unrun jobs read {read} buffers:\n{plan}"
    );
    let walk = cte_buffers(&plan, "dk")?;
    assert!(
        walk < MOST,
        "the walk of 3 kinds read {walk} buffers:\n{plan}"
    );
    // No burial time when the lease took a job, when a due job is of a kind the worker runs (its
    // lease limit at 0: as a tenant at its share), when a lease ran out (its jobs are leased or
    // buried at another time), when the walk reached its `$10` kinds, or with no grace.
    let due = "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
               VALUES (1, 'work', '{}', 5, now() - interval '1 second')";
    assert_eq!(bury_in(&c, due, &lease).await?, None, "a job was leased");
    let none = unhandled(0, work, 3600, 100);
    assert_eq!(
        bury_in(&c, due, &none).await?,
        None,
        "a due job of its own kind"
    );
    let later = "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
                 VALUES (1, 'work', '{}', 5, now() + interval '1 hour')";
    assert!(
        bury_in(&c, later, &none).await?.is_some(),
        "a job of its own kind not yet due"
    );
    let ran_out = "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, attempts, state, \
                   run_at, lease_until, lease_token) VALUES (1, 'left:0', '{}', 5, 1, 'running', \
                   now() - interval '1 hour', now() - interval '1 second', 'gone')";
    assert_eq!(bury_in(&c, ran_out, &lease).await?, None, "a lease ran out");
    let two = unhandled(10, work, 3600, 100).replace("< 1000::int8", "< 2::int8");
    let two = two.replace(">= 1000::int8", ">= 2::int8");
    assert_ne!(two, lease, "the walk's bound was not replaced");
    assert_eq!(
        bury_in(&c, "", &two).await?,
        None,
        "the walk reached its bound"
    );
    assert_eq!(
        bury_in(&c, "", &bound(LEASE, 10, work, "[]")).await?,
        None,
        "no grace"
    );
    Ok(())
}

// ── a suspended tenant's jobs parked | parked jobs (#753) ──

/// The statements that read the `parked` index: the unpark page, the lease that parks (no kind
/// leased but upkeep, `backlog` and the expired `gone:0` known, so parked; it reads its own) and the
/// listing of the tenants holding parked jobs.
fn parked_readers(parked: &'static [&'static str]) -> Vec<Reader> {
    vec![
        Reader {
            name: "unpark",
            types: "",
            sql: UNPARK,
            args: "1, 1000".to_owned(),
            reads: parked,
        },
        Reader {
            name: "lease that parks",
            types: "",
            sql: LEASE,
            args: r#"1, 10, 30, '["zn.sweep"]', 0, '[]', 100, '["backlog", "gone:0", "zn.sweep"]', 3600, 1000, true"#
                .to_owned(),
            reads: &["zn_job__kind_ready__ix", "zn_job__kind_lease__ix"],
        },
        Reader {
            name: "parked tenants",
            types: "(int8, int4)",
            sql: across::PARKED_TENANTS_BODY,
            args: "NULL, 10000".to_owned(),
            reads: parked,
        },
    ]
}

/// `jobs-0010-parked` moves no plan of the queue's readers (its index holds parked jobs only; the two
/// that probe parked jobs by kind, [`reads_parked`], have their own test and index), and once parked
/// jobs exist the unpark and the listing read its index, the parking lease the per-kind indexes, in
/// both plan modes; the widened check refuses an unknown state still.
#[tokio::test]
async fn the_parked_index_serves_the_unpark_and_moves_no_other_plan() -> Result {
    let (_t, c, m) = every_state().await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0009-drop-state-ix",
        ops: zn_sql::queue::state_index_drop()?,
    })
    .await?;
    let modes = ["force_custom_plan", "force_generic_plan"];
    let mut before = Vec::new();
    for reader in readers().into_iter().filter(|r| !reads_parked(r)) {
        for mode in modes {
            before.push(plan_of(&c, &reader, mode).await?);
        }
    }
    m.apply(&FrameworkMigration {
        id: "jobs-0010-parked",
        ops: zn_sql::queue::parked_states()?,
    })
    .await?;
    m.unlock().await?;
    let mut after = Vec::new();
    for reader in readers().into_iter().filter(|r| !reads_parked(r)) {
        for mode in modes {
            after.push(plan_of(&c, &reader, mode).await?);
        }
    }
    assert_eq!(before, after, "a plan moved when the parked index came");
    c.batch_execute(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, run_at) \
         SELECT 1, 'backlog', '{}', 3, 'parked', now() FROM generate_series(1, 20000); \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, run_at) \
         SELECT t, 'probe', '{}', 3, 'parked', now() FROM generate_series(2, 51) AS t",
    )
    .await?;
    c.batch_execute("VACUUM (ANALYZE) zn_job").await?;
    for reader in parked_readers(&[PARKED_INDEX]) {
        for mode in modes {
            let plan = plan_of(&c, &reader, mode).await?;
            for index in reader.reads {
                assert!(
                    plan.contains(index),
                    "{} ({mode}) does not read {index}:\n{plan}",
                    reader.name
                );
            }
            assert!(
                !plan.contains("Seq Scan"),
                "{} ({mode}):\n{plan}",
                reader.name
            );
        }
    }
    let refused = c
        .batch_execute(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state) \
             VALUES (1, 'x', '{}', 3, 'asleep')",
        )
        .await;
    assert!(
        refused
            .err()
            .and_then(|e| e.code().map(|s| s.code().to_owned()))
            .is_some_and(|code| code == "23514"),
        "an unknown state is refused"
    );
    Ok(())
}

/// `jobs-0010-parked` validates its widened check while writers write: the validation's lock
/// (`SHARE UPDATE EXCLUSIVE`) neither waits on a transaction inserting into the queue nor makes it
/// wait, and the same transaction may add a parked row after it. The lock timeout is a hang guard.
#[tokio::test]
async fn jobs_0010_validates_with_writers() -> Result {
    let (t, c, m) = every_state().await?;
    m.unlock().await?;
    let statements: Vec<String> = zn_sql::queue::parked_states()?
        .iter()
        .flat_map(zn_sql::ddl::DdlOp::statements)
        .collect();
    let [widen, validate, _index] = statements.as_slice() else {
        return Err(format!("three statements expected: {statements:?}").into());
    };
    c.batch_execute(widen).await?;
    let (writer, conn) = tokio_postgres::connect(t.owner_url(), NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    writer
        .batch_execute(
            "BEGIN; INSERT INTO zn_job (tenant_id, kind, payload, max_attempts) \
             VALUES (1, 'during', '{}', 3)",
        )
        .await?;
    c.batch_execute("SET lock_timeout = '30s'").await?;
    c.batch_execute(validate).await?;
    writer
        .batch_execute(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state) \
             VALUES (1, 'during', '{}', 3, 'parked'); COMMIT",
        )
        .await?;
    let validated: bool = c
        .query_one(
            "SELECT convalidated FROM pg_constraint WHERE conname = 'zn_job__state__ck'",
            &[],
        )
        .await?
        .get(0);
    assert!(validated, "the check is validated");
    Ok(())
}

// ── a parked job counts as pending: its probe reads its own index | #994 ──

fn parked_kind() -> Result<FrameworkMigration> {
    Ok(FrameworkMigration {
        id: "jobs-0014-parked-kind",
        ops: zn_sql::queue::parked_kind_index()?,
    })
}

/// Whether `reader` is one of the two that probe the parked jobs of a kind.
fn reads_parked(reader: &Reader) -> bool {
    reader.sql == BUSY_KINDS || reader.sql == FIRINGS
}

/// Beside 100,000 parked jobs of one kind the busy check and a tick's firings probe a kind with none
/// through `zn_job__parked_kind__ix` in both plan modes, once the statistics know the parked jobs
/// (before that the planner may tie it with `zn_job__parked__ix`, decisions 2.3); a kind with parked
/// jobs is busy; the index moves no plan of a reader that reads no parked job; and those of the
/// parked jobs ([`parked_readers`]), with both parked indexes there, read one of the two (the lease
/// its per-kind ones) and never the whole table.
#[tokio::test]
async fn the_busy_and_firing_probes_never_walk_the_parked_jobs() -> Result {
    let (_t, c, m) = every_state().await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0009-drop-state-ix",
        ops: zn_sql::queue::state_index_drop()?,
    })
    .await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0010-parked",
        ops: zn_sql::queue::parked_states()?,
    })
    .await?;
    let modes = ["force_custom_plan", "force_generic_plan"];
    let others = async || -> Result<Vec<String>> {
        let mut plans = Vec::new();
        for reader in readers().into_iter().filter(|r| !reads_parked(r)) {
            for mode in modes {
                plans.push(plan_of(&c, &reader, mode).await?);
            }
        }
        Ok(plans)
    };
    let before = others().await?;
    m.apply(&parked_kind()?).await?;
    m.unlock().await?;
    assert_eq!(before, others().await?, "a plan moved when the index came");
    c.batch_execute(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, run_at) \
         SELECT 1, 'aside', '{}', 3, 'parked', now() FROM generate_series(1, 100000); \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, run_at) \
         SELECT t, 'probe', '{}', 3, 'parked', now() FROM generate_series(2, 51) AS t",
    )
    .await?;
    c.batch_execute("VACUUM (ANALYZE) zn_job").await?;
    for reader in readers().into_iter().filter(reads_parked) {
        for mode in modes {
            let plan = plan_of(&c, &reader, mode).await?;
            assert!(
                plan.contains("zn_job__parked_kind__ix") && !plan.contains("Seq Scan on zn_job"),
                "{} ({mode}):\n{plan}",
                reader.name
            );
        }
    }
    for reader in parked_readers(&[PARKED_INDEX]) {
        for mode in modes {
            let plan = plan_of(&c, &reader, mode).await?;
            for index in reader.reads {
                let either = *index == PARKED_INDEX && plan.contains("zn_job__parked_kind__ix");
                assert!(
                    plan.contains(index) || either,
                    "{} ({mode}) does not read {index}:\n{plan}",
                    reader.name
                );
            }
            assert!(
                !plan.contains("Seq Scan"),
                "{} ({mode}):\n{plan}",
                reader.name
            );
        }
    }
    for sql in [
        bound(BUSY_KINDS, 10, r#"["none"]"#, "[]"),
        bound(BUSY_KINDS, 10, r#"["aside"]"#, "[]"),
        firings("none"),
        firings("aside"),
    ] {
        buffers(&c, &sql).await?;
        let (read, plan) = buffers(&c, &sql).await?;
        assert!(read < MOST, "read {read} buffers:\n{plan}");
    }
    assert_eq!(busy_of(&c, r#"["none", "aside"]"#).await?, ["aside"]);
    Ok(())
}

// ── pages written by place, whatever the statistics know | #1028 ──

/// The older parked index, which `jobs-0010-parked` builds and `jobs-0015-drop-parked-ix` drops.
const PARKED_INDEX: &str = "zn_job__parked__ix";

/// A database with the queue's indexes as this release leaves them and `zn_guard`; empty, never
/// analyzed and never by itself. The owner's connection, then the application role's: row-level
/// security adds its condition to the plans.
async fn released() -> Result<(TestDb, Client, Client)> {
    let t = TestDb::new("sqlplan", "SELECT 1").await?;
    let app = AppRole::new(id(
        &std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned())
    ))?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for (id, ops) in [
        ("jobs-0001-queue", zn_sql::queue::tables(&app)?),
        ("jobs-0002-lease", zn_sql::queue::lease_indexes()?),
        ("jobs-0003-purge", zn_sql::queue::purge_index()?),
        (
            "jobs-0004-lease-kinds",
            zn_sql::queue::lease_kind_indexes()?,
        ),
        ("jobs-0007-dead-kind", zn_sql::queue::dead_kind_index()?),
        (
            "jobs-0008-running-kind",
            zn_sql::queue::running_kind_index()?,
        ),
        (
            "jobs-0009-drop-state-ix",
            zn_sql::queue::state_index_drop()?,
        ),
        ("jobs-0010-parked", zn_sql::queue::parked_states()?),
        ("jobs-0014-parked-kind", zn_sql::queue::parked_kind_index()?),
        (
            "jobs-0015-drop-parked-ix",
            zn_sql::queue::parked_index_drop()?,
        ),
    ] {
        m.apply(&FrameworkMigration { id, ops }).await?;
    }
    for entry in zn_sql::wave::framework_migrations(&app)? {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    let mut clients = Vec::new();
    for url in [t.owner_url(), t.app_url()] {
        let (client, conn) = tokio_postgres::connect(url, NoTls).await?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        clients.push(client);
    }
    let (Some(app), Some(owner)) = (clients.pop(), clients.pop()) else {
        return Err("two connections expected".into());
    };
    owner
        .batch_execute("ALTER TABLE zn_job SET (autovacuum_enabled = off)")
        .await?;
    Ok((t, owner, app))
}

/// Without the older index the one by kind serves every statement that reads parked jobs, in both
/// plan modes: the unpark page, the listing of the tenants holding some, the busy check and a tick's
/// firings. The tenant holds a fifth of the table, where an unpark page in any other order reads the
/// whole table instead. The drop run again is a no-op.
#[tokio::test]
async fn the_parked_kind_index_serves_the_unpark_and_the_listing() -> Result {
    let (_t, c, m) = every_state().await?;
    for (id, ops) in [
        (
            "jobs-0009-drop-state-ix",
            zn_sql::queue::state_index_drop()?,
        ),
        ("jobs-0010-parked", zn_sql::queue::parked_states()?),
        ("jobs-0014-parked-kind", zn_sql::queue::parked_kind_index()?),
    ] {
        m.apply(&FrameworkMigration { id, ops }).await?;
    }
    c.batch_execute(
        "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, run_at) \
         SELECT 1, 'aside', '{}', 3, 'parked', now() FROM generate_series(1, 100000); \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, run_at) \
         SELECT t, 'probe', '{}', 3, 'parked', now() FROM generate_series(2, 51) AS t",
    )
    .await?;
    c.batch_execute("VACUUM (ANALYZE) zn_job").await?;
    m.apply(&FrameworkMigration {
        id: "jobs-0015-drop-parked-ix",
        ops: zn_sql::queue::parked_index_drop()?,
    })
    .await?;
    for op in zn_sql::queue::parked_index_drop()? {
        m.apply_op(&op).await?;
    }
    m.unlock().await?;
    let left: i64 = c
        .query_one(
            "SELECT count(*) FROM pg_indexes WHERE indexname = $1",
            &[&PARKED_INDEX],
        )
        .await?
        .get(0);
    assert_eq!(left, 0, "the drop left the index");
    let modes = ["force_custom_plan", "force_generic_plan"];
    for reader in parked_readers(&["zn_job__parked_kind__ix"]) {
        for mode in modes {
            let plan = plan_of(&c, &reader, mode).await?;
            assert!(
                reader.reads.iter().all(|index| plan.contains(index))
                    && !plan.contains("Seq Scan on zn_job"),
                "{} ({mode}):\n{plan}",
                reader.name
            );
        }
    }
    for reader in readers().into_iter().filter(reads_parked) {
        for mode in modes {
            let plan = plan_of(&c, &reader, mode).await?;
            assert!(
                plan.contains("zn_job__parked_kind__ix") && !plan.contains("Seq Scan on zn_job"),
                "{} ({mode}):\n{plan}",
                reader.name
            );
        }
    }
    Ok(())
}

/// What the statistics know of the queue when the tenant's jobs arrive: the case and the script that
/// makes it. The first is a table never analyzed, so it comes first; in the last one the jobs are
/// analyzed after they arrive ([`FRESH`]).
const KNOWN: [(&str, &str); 5] = [
    ("nothing", ""),
    (
        "the tenant before them",
        "TRUNCATE zn_job RESTART IDENTITY; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts) \
         SELECT 1, 'work', '{}', 3 FROM generate_series(1, 1000); ANALYZE zn_job",
    ),
    (
        "fifty large tenants, not this one",
        "TRUNCATE zn_job RESTART IDENTITY; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, finished_at) \
         SELECT 2 + g % 50, 'other', '{}', 3, (ARRAY['ready', 'done', 'dead'])[1 + g % 3], \
         CASE WHEN g % 3 > 0 THEN now() - interval '1 day' END \
         FROM generate_series(1, 300000) AS g; ANALYZE zn_job",
    ),
    (
        "one job of each of 20,000 tenants",
        "TRUNCATE zn_job RESTART IDENTITY; \
         INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, finished_at) \
         SELECT 1 + g, 'other', '{}', 3, 'done', now() - interval '1 day' \
         FROM generate_series(1, 20000) AS g; ANALYZE zn_job",
    ),
    (FRESH, "TRUNCATE zn_job RESTART IDENTITY"),
];

/// The case of [`KNOWN`] whose statistics hold the jobs themselves.
const FRESH: &str = "the jobs themselves";

/// Tenant 1's jobs, loaded after the script of their case: 5,000 parked, 5,000 `done` past their
/// week and 5,000 `dead` inside their month.
const ARRIVED: &str = "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state, \
     finished_at) SELECT 1, 'work', '{}', 3, s, CASE s WHEN 'done' THEN now() - interval '8 days' \
     WHEN 'dead' THEN now() - interval '1 day' END \
     FROM unnest(ARRAY['parked', 'done', 'dead']) AS s, generate_series(1, 5000)";

/// The most rows one node returned from the table `zn_job` over all its runs, in a plan of `EXPLAIN
/// (ANALYZE)`. A bitmap's index part is left out: it reads the entries once and returns no row.
fn most_rows(plan: &str) -> Result<f64> {
    let mut most = 0.0_f64;
    for line in plan.lines().filter(|l| l.contains(" on zn_job ")) {
        let Some((_, counts)) = line.split_once("rows=") else {
            continue;
        };
        let Some((rows, loops)) = counts.split_once(" loops=") else {
            continue;
        };
        let rows: f64 = rows.parse()?;
        let loops: f64 = loops.trim_end_matches(')').parse()?;
        most = most.max(rows * loops);
    }
    Ok(most)
}

/// Whatever the statistics know of the tenant, the unpark and the purge read their page once, from no
/// more than the tenant's 5,000 jobs of its state, and fetch each of its rows by its place, and the
/// requeue tests its ids as a constant list. With a state on the outer statement old statistics make
/// the page the inner side of the join, read once per job of the tenant (70 s at 300,000 parked jobs);
/// without the two constants fresh ones make it a hash join over the whole table. Buffers do not show
/// the first: the good and the bad plan read the same pages. A writer's statement is planned per call,
/// so the requeue's constant list is checked on the custom plan, the one that runs.
#[tokio::test]
async fn a_page_is_written_by_place_whatever_the_statistics_know() -> Result {
    let (_t, owner, app) = released().await?;
    for sql in [UNPARK, PURGE] {
        // One constant alone keeps these plans, so the text is checked too.
        assert!(
            sql.contains(r#"SELECT ctid AS "at", 1 AS "a", 1 AS "b" FROM"#)
                && sql.ends_with(r#"AND g.ctid = m."at" AND m."a" = 1 AND m."b" = 1"#),
            "{sql}"
        );
    }
    let ran = "ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF";
    let week = 7 * 86_400;
    let pages = [
        ("unpark", UNPARK, "1, 1000".to_owned()),
        ("purge", PURGE, format!("1, {week}, {}, 1000", 30 * 86_400)),
    ]
    .map(|(name, sql, args)| Reader {
        name,
        types: "",
        sql,
        args,
        reads: &[],
    });
    for (known, script) in KNOWN {
        owner.batch_execute(script).await?;
        owner.batch_execute(ARRIVED).await?;
        if known == FRESH {
            owner.batch_execute("ANALYZE zn_job").await?;
        }
        for page in &pages {
            for mode in ["force_custom_plan", "force_generic_plan"] {
                let plan = explained(&app, page, mode, ran).await?;
                let once = plan
                    .lines()
                    .any(|l| l.contains("CTE Scan on m ") && l.ends_with("loops=1)"));
                assert!(
                    once && plan.contains("Tid Scan on zn_job g") && most_rows(&plan)? <= 5000.0,
                    "{} ({mode}), statistics of {known}:\n{plan}",
                    page.name
                );
            }
        }
        let ids: String = owner
            .query_one(
                "SELECT '{' || string_agg(id::text, ',') || '}' FROM (SELECT id FROM zn_job \
                 WHERE tenant_id = 1 AND state = 'dead' ORDER BY id LIMIT 500) AS d",
                &[],
            )
            .await?
            .get(0);
        let requeue = Reader {
            name: "requeue",
            types: "",
            sql: REQUEUE,
            args: format!("1, '{ids}', 500"),
            reads: &[],
        };
        let plan = explained(&app, &requeue, "force_custom_plan", ran).await?;
        assert!(
            plan.contains("= ANY ('{") && most_rows(&plan)? <= 500.0,
            "requeue, statistics of {known}:\n{plan}"
        );
    }
    Ok(())
}
