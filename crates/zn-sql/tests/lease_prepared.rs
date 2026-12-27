//! The prepared job lease against Postgres 18, as `zn_app` (docs/decisions.md 2.3 "Leases",
//! *Prepared lease*, #661; rules 17 and 20): with one writer, every visit's lease after the first
//! binds the statement the first one prepared, so N visits send their statements as before and one
//! prepare in all; a mixed wave, a later wave and a wave that also commits run it unnamed; a result
//! type changed under the prepared statement (`0A000`) makes the opening wave resend itself once,
//! and the lease answers. Counted with the meter and the pool's wave counters, never timed.
mod common;

use std::error::Error;
use std::time::Duration;

use common::id;
use zn_sql::admin::Admin;
use zn_sql::control::Migrator;
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_sql::query::TenantId;
use zn_sql::queue::{self, Ask, Release};
use zn_sql::{Db, DbConfig, End, Item, Opening, Wave};
use zn_testkit::{Counts, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const T1: TenantId = TenantId(1);

/// What one visit sends: `BEGIN` with its settings (one statement), the lease, `COMMIT`.
const VISIT: u32 = 4;

/// A database with the queue (`jobs-0001-queue`, `jobs-0002-lease`, `jobs-0004-lease-kinds`) holding
/// 20 ready `work` jobs of tenant 1, and a pool of one writer as `zn_app`.
async fn queue() -> Result<(TestDb, Db)> {
    let t = TestDb::new("sqlprep", "SELECT 1").await?;
    let app = AppRole::new(id(
        &std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned())
    ))?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for (id, ops) in [
        ("jobs-0001-queue", queue::tables(&app)?),
        ("jobs-0002-lease", queue::lease_indexes()?),
        ("jobs-0004-lease-kinds", queue::lease_kind_indexes()?),
    ] {
        m.apply(&FrameworkMigration { id, ops }).await?;
    }
    m.unlock().await?;
    Admin::connect(t.owner_url())
        .await?
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, run_at) \
             SELECT 1, 'work', '{}', 5, now() - interval '1 second' FROM generate_series(1, 20)",
        )
        .await?;
    let db = Db::connect(&DbConfig::jobs(t.app_url(), 1)).await?;
    Ok((t, db))
}

fn kinds() -> Vec<String> {
    vec!["work".to_owned()]
}

/// One `work` job at a time.
fn ask(kinds: &[String]) -> Ask<'_> {
    Ask {
        limit: 1,
        kinds,
        effect_limit: 0,
        effect_kinds: &[],
        lease: Duration::from_secs(30),
        bury: 10,
        unhandled: None,
        park: false,
    }
}

/// A worker's visit: the lease in the opening wave, then `COMMIT`; how many jobs it leased.
async fn visit(db: &Db) -> Result<usize> {
    let kinds = kinds();
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(queue::lease_item(T1, &ask(&kinds))));
    let (tx, answers) = db.open(T1, Opening::default(), wave).await?;
    let leased = queue::leases_of(answers.get(at))?;
    tx.commit().await?;
    Ok(leased.jobs.len())
}

/// `n` visits, counted: each leases one job.
async fn visits(db: &Db, n: usize) -> Result<Counts> {
    let (leased, sent) = measure(async {
        let mut leased = Vec::new();
        for _ in 0..n {
            leased.push(visit(db).await?);
        }
        Ok::<_, Box<dyn Error>>(leased)
    })
    .await;
    assert_eq!(leased?, vec![1; n]);
    Ok(sent)
}

#[tokio::test]
async fn a_lease_is_prepared_once_per_connection() -> Result {
    let (_t, db) = queue().await?;
    let kinds = kinds();
    // A wave that also commits (`Db::write`), the lease alone in it, runs it unnamed: its `COMMIT`
    // rides the same message, so a stale statement could not be resent there. First, on the fresh
    // connection, where a prepared run would prepare.
    let (written, sent) = measure(async {
        let mut wave = Wave::new();
        let at = wave.push(Item::Fixed(queue::lease_item(T1, &ask(&kinds))));
        let answers = db.write(T1, Opening::default(), wave, End::Commit).await?;
        Ok::<_, Box<dyn Error>>(queue::leases_of(answers.get(at))?.jobs.len())
    })
    .await;
    assert_eq!((written?, sent.prepares), (1, 0), "{sent}");
    assert_eq!(db.waves().prepared, 0);
    let sent = visits(&db, 6).await?;
    // Statements and round trips as an unprepared lease sends them; the first visit prepares in the
    // same pipeline, the five after it bind the prepared statement.
    assert_eq!(
        (sent.statements, sent.round_trips, sent.prepares),
        (6 * VISIT, 12, 1),
        "{sent}"
    );
    assert_eq!(db.waves().prepared, 1);
    // A later wave of an open transaction runs the lease unnamed (no prepare, no plan mode).
    let (later, sent) = measure(async {
        let tx = db.begin(T1).await?;
        let mut wave = Wave::new();
        let at = wave.push(Item::Fixed(queue::lease_item(T1, &ask(&kinds))));
        let answers = tx.send(wave).await?;
        let leased = queue::leases_of(answers.get(at))?.jobs.len();
        tx.commit().await?;
        Ok::<_, Box<dyn Error>>(leased)
    })
    .await;
    assert_eq!((later?, sent.prepares), (1, 0), "{sent}");
    // So does an opening wave holding another statement beside it.
    let (mixed, sent) = measure(async {
        let mut wave = Wave::new();
        let at = wave.push(Item::Fixed(queue::lease_item(T1, &ask(&kinds))));
        wave.push(Item::Fixed(queue::release_item(
            T1,
            0,
            "none",
            &Release::Complete,
        )));
        let (tx, answers) = db.open(T1, Opening::default(), wave).await?;
        let leased = queue::leases_of(answers.get(at))?.jobs.len();
        tx.commit().await?;
        Ok::<_, Box<dyn Error>>(leased)
    })
    .await;
    assert_eq!((mixed?, sent.prepares), (1, 0), "{sent}");
    assert_eq!(db.waves().prepared, 1);
    // And the prepared statement still serves the next visit.
    let sent = visits(&db, 1).await?;
    assert_eq!((sent.statements, sent.prepares), (VISIT, 0), "{sent}");
    Ok(())
}

#[tokio::test]
async fn a_lease_whose_prepared_statement_went_stale_is_resent_once() -> Result {
    let (t, db) = queue().await?;
    visits(&db, 2).await?;
    assert_eq!(db.waves().prepared, 1);
    // A migration changes the type of a column the lease returns: the prepared statement's result
    // type no longer holds, and its next run is refused with `0A000`.
    Admin::connect(t.owner_url())
        .await?
        .script("ALTER TABLE zn_job ALTER COLUMN kind TYPE varchar")
        .await?;
    let failed = db.waves().failed;
    let sent = visits(&db, 1).await?;
    // The opening wave failed on the stale statement and was sent again on the same connection,
    // its `ROLLBACK` and `BEGIN` in one message, as a miss: one round trip and one prepare more.
    assert_eq!(
        (sent.statements, sent.round_trips, sent.prepares),
        (2 * VISIT, 3, 1),
        "{sent}"
    );
    assert_eq!(db.waves().failed, failed + 1);
    assert_eq!(db.waves().prepared, 2);
    // From then on the new statement is bound again.
    let sent = visits(&db, 2).await?;
    assert_eq!((sent.statements, sent.prepares), (2 * VISIT, 0), "{sent}");
    Ok(())
}
