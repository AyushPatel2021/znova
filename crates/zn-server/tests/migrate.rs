//! The framework-migration runner against Postgres 18: an entry the server cancels to break a
//! deadlock (`40P01`) rolled back and left nothing behind, so it is tried again and applies once the
//! other session lets go, like an entry whose table locks were busy (`55P03`).

use std::error::Error;
use std::time::{Duration, Instant};

use zn_server::migrate::{Retry, run_with};
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::ddl::{Column, ColumnType, DdlOp, FrameworkMigration};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn add_column(table: &str) -> Result<DdlOp> {
    Ok(DdlOp::AddColumn {
        table: Ident::new(table)?,
        column: Column {
            name: Ident::new("added")?,
            ty: ColumnType::Bigint,
            not_null: false,
            default: None,
        },
    })
}

/// Whether some session waits for a lock on `table`.
async fn someone_waits_on(probe: &Admin, table: &str) -> bool {
    let check = format!(
        "DO $zn$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted \
         AND relation = '{table}'::regclass) THEN RAISE EXCEPTION 'nobody waits'; END IF; END $zn$"
    );
    probe.script(&check).await.is_ok()
}

#[test]
fn an_entry_that_loses_a_deadlock_is_tried_again() -> Result {
    zn_sql::block_on(async {
        let t = TestDb::new(
            "migrate",
            "CREATE TABLE dl_first (id bigint); CREATE TABLE dl_second (id bigint);",
        )
        .await?;
        // One entry, one transaction: it locks dl_first, then dl_second.
        let lists = vec![vec![FrameworkMigration {
            id: "test-0001-deadlock",
            ops: vec![add_column("dl_first")?, add_column("dl_second")?],
        }]];
        let holder = Admin::connect(t.owner_url()).await?;
        holder
            .script("BEGIN; LOCK TABLE dl_second IN ACCESS EXCLUSIVE MODE")
            .await?;
        let url = t.owner_url().to_owned();
        let retry = Retry {
            attempts: 5,
            first_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(1),
        };
        // A lock timeout far above the server's deadlock check (1 s), so only a deadlock ends a wait.
        let runner = tokio::spawn(async move {
            run_with(
                &url,
                &lists,
                60_000,
                retry,
                zn_sql::control::LockWait::DEFAULT,
                zn_sql::control::ConcurrentLock::DEFAULT,
            )
            .await
            .map(|ids| ids.len())
        });
        let probe = Admin::connect(t.owner_url()).await?;
        let waited = Instant::now();
        while !someone_waits_on(&probe, "dl_second").await {
            assert!(
                waited.elapsed() < Duration::from_secs(20),
                "the runner never blocked"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The runner holds dl_first and waits for dl_second; asking for dl_first closes the cycle.
        // The runner has waited longer, so its deadlock check fires first and cancels its entry.
        let cycle = Instant::now();
        holder
            .script("LOCK TABLE dl_first IN ACCESS EXCLUSIVE MODE")
            .await?;
        assert!(
            cycle.elapsed() < Duration::from_secs(30),
            "granted by the deadlock check, not the lock timeout"
        );
        holder.script("ROLLBACK").await?;
        let applied = runner.await??;
        assert_eq!(applied, 1, "applied on a later try");
        probe
            .script("SELECT added FROM dl_first; SELECT added FROM dl_second")
            .await?;
        Ok(())
    })?
}

#[test]
fn a_runner_gives_up_with_a_code_when_another_holds_the_migration_lock() -> Result {
    use zn_server::migrate::{MigrateError, run_waiting};
    use zn_sql::control::{LockWait, Migrator};
    zn_sql::block_on(async {
        let t = TestDb::new("migrate", "SELECT 1").await?;
        let holder = Migrator::connect(t.owner_url(), 2000).await?;
        holder.lock().await?;
        let lists = vec![vec![FrameworkMigration {
            id: "test-0001-never",
            ops: vec![],
        }]];
        let started = Instant::now();
        let refused = run_waiting(
            t.owner_url(),
            &lists,
            LockWait::new(LockWait::MIN_MS)?,
            zn_sql::control::ConcurrentLock::DEFAULT,
        )
        .await;
        // Lower bound only.
        assert!(started.elapsed() >= Duration::from_millis(LockWait::MIN_MS));
        let Err(MigrateError::Ledger(e)) = refused else {
            return Err(format!("expected the lock to be refused, got {refused:?}").into());
        };
        assert_eq!(e.code(), "ZN-S395", "{e}");
        // Once released, the same call applies the entry.
        holder.unlock().await?;
        let applied = run_waiting(
            t.owner_url(),
            &lists,
            LockWait::DEFAULT,
            zn_sql::control::ConcurrentLock::DEFAULT,
        )
        .await?;
        assert_eq!(applied, ["test-0001-never"]);
        Ok(())
    })?
}
