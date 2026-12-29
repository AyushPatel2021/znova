//! Resuming a framework migration applied op by op: after a run that stopped part way, every op
//! already in place is skipped (tables, link tables, columns, foreign keys, checks, valid indexes)
//! and only the rest runs, so the entry completes and is recorded.
mod common;

use std::error::Error;

use common::id;
use zn_sql::DbError;
use zn_sql::admin::Admin;
use zn_sql::control::Migrator;
use zn_sql::ddl::{
    AppRole, Check, Column, ColumnType, CreateTable, DdlOp, ForeignKey, FrameworkMigration,
    Identity, Index, NamedCheck, OnDelete, PrimaryKey, TableColumn,
};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn plain(name: &str, ty: ColumnType, not_null: bool) -> TableColumn {
    TableColumn::Plain(Column {
        name: id(name),
        ty,
        not_null,
        default: None,
    })
}

fn max_chars(name: &str, max: u32) -> NamedCheck {
    NamedCheck {
        name: id(name),
        check: Check::MaxChars {
            column: id("name"),
            max,
        },
    }
}

/// A tenant table, its link table, a column, a foreign key, a check, a dropped check and an index.
fn ops(app: &AppRole) -> Vec<DdlOp> {
    vec![
        DdlOp::CreateTable(CreateTable {
            table: id("zn_probe"),
            columns: vec![
                plain("tenant_id", ColumnType::Bigint, true),
                TableColumn::Identity(Identity {
                    column: id("id"),
                    sequence: id("zn_probe__id__seq"),
                    start: 1,
                    generated: zn_sql::ddl::Generated::Always,
                }),
                plain("name", ColumnType::Text, false),
            ],
            primary_key: PrimaryKey {
                name: id("zn_probe__pk"),
                columns: vec![id("tenant_id"), id("id")],
            },
            checks: vec![],
            app_role: app.clone(),
        }),
        DdlOp::CreateLinkTable {
            table: id("zn_probe__links"),
            source: id("source"),
            target: id("target"),
            primary_key: id("zn_probe__links__pk"),
            app_role: app.clone(),
        },
        DdlOp::AddColumn {
            table: id("zn_probe"),
            column: Column {
                name: id("extra"),
                ty: ColumnType::Text,
                not_null: false,
                default: None,
            },
        },
        DdlOp::AddForeignKey(ForeignKey {
            table: id("zn_probe__links"),
            name: id("zn_probe__links__source__fk"),
            columns: vec![id("tenant_id"), id("source")],
            ref_table: id("zn_probe"),
            ref_columns: vec![id("tenant_id"), id("id")],
            on_delete: OnDelete::Cascade,
            replace: false,
        }),
        DdlOp::AddCheck {
            table: id("zn_probe"),
            check: max_chars("zn_probe__name__ck", 40),
            replace: false,
        },
        DdlOp::DropConstraint {
            table: id("zn_probe"),
            name: id("zn_probe__old__ck"),
        },
        DdlOp::CreateIndex(Index {
            name: id("zn_probe__extra__ix"),
            table: id("zn_probe"),
            columns: vec![id("extra")],
            unique: false,
            desc_nulls_last: Vec::new(),
        }),
    ]
}

/// Fails with `message` unless `sql` (a boolean query) holds, as the owner.
async fn holds(owner: &Admin, sql: &str, message: &str) -> Result {
    owner
        .script(&format!(
            "DO $$ BEGIN IF NOT ({sql}) THEN RAISE EXCEPTION '{message}'; END IF; END $$"
        ))
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_resumed_entry_skips_every_op_already_in_place() -> Result {
    let t = TestDb::new("sql", "SELECT 1").await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let app = AppRole::new(id(&app))?;
    let owner = Admin::connect(t.owner_url()).await?;
    let all = ops(&app);
    // The earlier run got through every op but the drop, plus the check that drop removes. Any op
    // run again would fail: the tables, column, constraints and index exist.
    for (i, op) in all.iter().enumerate() {
        if !matches!(op, DdlOp::DropConstraint { .. }) {
            owner
                .script(&op.unit())
                .await
                .map_err(|e| format!("{i}: {e}"))?;
        }
    }
    let old = DdlOp::AddCheck {
        table: id("zn_probe"),
        check: max_chars("zn_probe__old__ck", 80),
        replace: false,
    };
    owner.script(&old.unit()).await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    let entry = FrameworkMigration {
        id: "test-0001-probe",
        ops: all,
    };
    m.apply(&entry).await?;
    holds(
        &owner,
        "NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'zn_probe__old__ck')",
        "the old check was not dropped",
    )
    .await?;
    // Nothing is left to do now: the drop finds its constraint gone and is skipped too.
    let again = FrameworkMigration {
        id: "test-0002-again",
        ops: entry.ops.clone(),
    };
    m.apply(&again).await?;
    assert_eq!(m.applied().await?, ["test-0001-probe", "test-0002-again"]);
    m.unlock().await?;
    Ok(())
}

/// `apply_op` says whether the op ran, and refuses to build an index over another relation of the
/// same name (`IF NOT EXISTS` would pass silently and leave the index unbuilt).
#[tokio::test]
async fn an_index_name_held_by_another_relation_is_refused() -> Result {
    let t = TestDb::new("sql", "SELECT 1").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script("CREATE TABLE zn_probe (name text); CREATE TABLE zn_probe__name__ix (x int)")
        .await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    let index = DdlOp::CreateIndex(Index {
        name: id("zn_probe__name__ix"),
        table: id("zn_probe"),
        columns: vec![id("name")],
        unique: false,
        desc_nulls_last: Vec::new(),
    });
    let refused = m.apply_op(&index).await.err();
    assert_eq!(refused.as_ref().and_then(|e| e.sqlstate()), Some("42P07"));
    owner
        .script(
            "DROP TABLE zn_probe__name__ix; CREATE TABLE zn_other (name text); \
             CREATE INDEX zn_probe__name__ix ON zn_other (name)",
        )
        .await?;
    let elsewhere = m.apply_op(&index).await.err();
    assert_eq!(
        elsewhere.as_ref().and_then(|e| e.sqlstate()),
        Some("42P07"),
        "an index of another table is not ours"
    );
    owner.script("DROP INDEX zn_probe__name__ix").await?;
    assert!(m.apply_op(&index).await?, "built");
    assert!(!m.apply_op(&index).await?, "in place: skipped");
    m.unlock().await?;
    Ok(())
}

#[tokio::test]
async fn a_lock_held_by_another_session_is_refused_after_the_wait_and_taken_once_released() -> Result
{
    use std::time::{Duration, Instant};
    use zn_sql::control::LockWait;
    let t = TestDb::new("sql", "SELECT 1").await?;
    let holder = Migrator::connect(t.owner_url(), 2000).await?;
    holder.lock().await?;
    let wait = LockWait::new(LockWait::MIN_MS)?;
    let waiter = Migrator::connect(t.owner_url(), 2000)
        .await?
        .with_lock_wait(wait);
    let started = Instant::now();
    let refused = waiter.lock().await;
    let took = started.elapsed();
    let Err(error) = refused else {
        return Err("a held lock was taken".into());
    };
    assert_eq!(error.code(), "ZN-S395", "{error}");
    // Lower bound only: the wait is never cut short.
    assert!(took >= Duration::from_millis(LockWait::MIN_MS), "{took:?}");
    let DbError::MigrationLockBusy { waited_ms } = error else {
        return Err(format!("unexpected {error}").into());
    };
    assert!(waited_ms >= LockWait::MIN_MS, "{waited_ms}");
    // The holder lets go: the same waiter now takes it at once.
    holder.unlock().await?;
    waiter.lock().await?;
    waiter.unlock().await?;
    Ok(())
}

// ── concurrent steps wait longer (decisions 5 "Concurrent steps wait longer") ──

/// A table of 1,000 rows and a concurrent index on it to build.
async fn probe_with_rows(owner: &Admin) -> Result<DdlOp> {
    owner
        .script(
            "CREATE TABLE zn_probe (tenant_id bigint NOT NULL, name text); \
             INSERT INTO zn_probe SELECT 1, 'n' || g FROM generate_series(1, 1000) AS g; \
             CREATE TABLE zn_other (x int)",
        )
        .await?;
    Ok(DdlOp::CreateIndex(Index {
        name: id("zn_probe__name__ix"),
        table: id("zn_probe"),
        columns: vec![id("tenant_id"), id("name")],
        unique: false,
        desc_nulls_last: Vec::new(),
    }))
}

/// A session holding a `REPEATABLE READ` snapshot, which every concurrent index build started
/// after it waits for; a transaction id spent after it, so the build's own snapshot is newer.
async fn old_snapshot(t: &TestDb, owner: &Admin) -> Result<Admin> {
    let reader = Admin::connect(t.owner_url()).await?;
    reader
        .script("BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM zn_probe")
        .await?;
    owner.script("CREATE TABLE zn_bump (x int)").await?;
    Ok(reader)
}

/// The migrator's session sent `SET lock_timeout` to `ms` last: the owner's other connections
/// never send one, so this finds the migrator's idle session in `pg_stat_activity`.
async fn ddl_lock_timeout_put_back(owner: &Admin, ms: u32) -> Result {
    holds(
        owner,
        &format!(
            "EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
             AND state = 'idle' AND query = 'SET lock_timeout = ''{ms}ms''')"
        ),
        "the DDL lock timeout was not put back",
    )
    .await
}

fn index_valid() -> &'static str {
    "EXISTS (SELECT 1 FROM pg_index WHERE indexrelid = to_regclass('zn_probe__name__ix') \
     AND indisvalid)"
}

/// The measured failure of the review of 2026-12-19: a reader holding its snapshot 8 s, which the
/// server's range statement and transaction timeouts allow, failed `CREATE INDEX CONCURRENTLY`
/// with `55P03` under the 3 s DDL `lock_timeout` after its whole build. Under the concurrent lock
/// wait the build waits the reader out and ends valid; the DDL `lock_timeout` is back after it, so
/// an op in a transaction on a busy table still gives up within it.
#[tokio::test]
async fn a_concurrent_build_outwaits_a_snapshot_held_past_the_ddl_lock_timeout() -> Result {
    use std::time::Duration;
    use zn_sql::control::ConcurrentLock;
    let t = TestDb::new("sql", "SELECT 1").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let index = probe_with_rows(&owner).await?;
    let reader = old_snapshot(&t, &owner).await?;
    let m = Migrator::connect(t.owner_url(), 3000)
        .await?
        .with_concurrent_lock(ConcurrentLock::DEFAULT);
    m.lock().await?;
    let reader_lets_go = async {
        // Past the DDL lock timeout the build is still waiting for the reader's snapshot.
        tokio::time::sleep(Duration::from_secs(4)).await;
        holds(
            &owner,
            "EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
             AND query LIKE 'CREATE INDEX CONCURRENTLY%' AND wait_event_type = 'Lock')",
            "the build is not waiting for the reader",
        )
        .await?;
        holds(&owner, &format!("NOT {}", index_valid()), "valid too early").await?;
        tokio::time::sleep(Duration::from_secs(4)).await;
        reader.script("COMMIT").await?;
        Ok::<(), Box<dyn Error>>(())
    };
    let (built, released) = tokio::join!(m.apply_op(&index), reader_lets_go);
    released?;
    assert!(built?, "the build ran");
    holds(&owner, index_valid(), "the index is not valid").await?;
    ddl_lock_timeout_put_back(&owner, 3000).await?;
    // An op in a transaction on a table another session holds: the DDL wait, never ten minutes.
    let holder = Admin::connect(t.owner_url()).await?;
    holder
        .script("BEGIN; LOCK TABLE zn_other IN ACCESS EXCLUSIVE MODE")
        .await?;
    let column = DdlOp::AddColumn {
        table: id("zn_other"),
        column: Column {
            name: id("y"),
            ty: ColumnType::Text,
            not_null: false,
            default: None,
        },
    };
    let busy = tokio::time::timeout(Duration::from_secs(60), m.apply_op(&column))
        .await
        .map_err(|_| "the op waited past the DDL lock timeout")?;
    assert_eq!(
        busy.err().as_ref().and_then(DbError::sqlstate),
        Some("55P03")
    );
    holder.script("ROLLBACK").await?;
    m.unlock().await?;
    Ok(())
}

/// A concurrent build still stopped by its (here shortest) lock wait leaves the index `INVALID`,
/// and the DDL `lock_timeout` is put back after the failure too; once the reader is gone the
/// retry drops the invalid index and builds it, again under the concurrent wait and putting the
/// DDL one back.
#[tokio::test]
async fn the_ddl_lock_timeout_is_put_back_after_a_concurrent_step_that_fails() -> Result {
    use zn_sql::control::ConcurrentLock;
    let t = TestDb::new("sql", "SELECT 1").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let index = probe_with_rows(&owner).await?;
    let reader = old_snapshot(&t, &owner).await?;
    let m = Migrator::connect(t.owner_url(), 500)
        .await?
        .with_concurrent_lock(ConcurrentLock::new(ConcurrentLock::MIN_MS.into())?);
    m.lock().await?;
    let failed = m.apply_op(&index).await.err();
    assert_eq!(
        failed.as_ref().and_then(DbError::sqlstate),
        Some("55P03"),
        "{failed:?}"
    );
    holds(
        &owner,
        "EXISTS (SELECT 1 FROM pg_index WHERE indexrelid = to_regclass('zn_probe__name__ix') \
         AND NOT indisvalid)",
        "the failed build left no invalid index",
    )
    .await?;
    ddl_lock_timeout_put_back(&owner, 500).await?;
    reader.script("COMMIT").await?;
    assert!(m.apply_op(&index).await?, "rebuilt");
    holds(&owner, index_valid(), "the rebuilt index is not valid").await?;
    ddl_lock_timeout_put_back(&owner, 500).await?;
    m.unlock().await?;
    Ok(())
}
