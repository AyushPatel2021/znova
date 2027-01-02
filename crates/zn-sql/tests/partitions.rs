//! Time partitions against Postgres 18 (docs/decisions.md 7.7 slice 1), on a test-only partitioned
//! table (`zn_t_log`; no framework table is partitioned yet):
//!
//! 1. partitions are made ahead without blocking a writer on the parent, an index declared later is
//!    built on every older partition and attached, and a second run changes nothing in four
//!    statements (two catalog reads between the two `SET`s of its statement timeout); there is
//!    never a DEFAULT partition;
//! 2. a detach stopped half way stays pending and the next run finishes it; its table is dropped
//!    only once past the retention, oldest first with the detached ones, and a plain table that
//!    only holds a partition's name (no partition mark) is never dropped;
//! 3. a pending detach that cannot finish (an old snapshot outlives the statement timeout) fails
//!    alone: next month is still made;
//! 4. expired partitions are detached and dropped while a writer inserts into the current one;
//! 5. an index declared in the run that expires old partitions is built on those too, so the
//!    parent's index ends valid; when that build fails, nothing expires until it succeeds; a parent
//!    index left invalid with every partition's index attached is reported (`ZN-M153`);
//! 6. a DEFAULT partition, a partition named outside the pattern and a stray table holding a name to
//!    make are refused (`ZN-M153`), and nothing else is held back;
//! 7. a parent index whose lock a writer holds gives up after its few short tries, reported, and
//!    the next run makes it; default privileges granting a new partition to another role refuse it
//!    (`ZN-M153`) and leave the table short;
//! 8. across a year end, from a fixed December, with a `CHECK` on the parent: every row lands in
//!    its month and the parent's `CHECK` holds on every partition;
//! 9. as `zn_app`, a direct `SELECT`, `INSERT`, `UPDATE` or `DELETE` on a partition answers `42501`,
//!    every partition forces row-level security with the tenant policy, and reads through the
//!    parent see only the tenant's own rows in every partition;
//! 10. the probe an install run's first statement carries says the step has work for a missing
//!     table, a missing month, a missing or invalid parent index, a DEFAULT partition and a pending
//!     detach, and has none once a run made everything, so an idle install run skips the step.
mod common;

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use common::id;
use zn_sql::admin::Admin;
use zn_sql::control::migrator::{Due, Report, Work};
use zn_sql::control::{ConcurrentLock, Migrator};
use zn_sql::ddl::{AppRole, Check, Column, ColumnType, NamedCheck, TableColumn};
use zn_sql::partition::{Ahead, Keep, Month, PartitionError, StatementLimit, Table, TableIndex};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const INDEX: TableIndex = TableIndex {
    name: "zn_t_log__kind__ix",
    columns: &["tenant_id", "kind", "at"],
    unique: false,
};

/// The test table without its index, then with it.
const BARE: Table = Table {
    name: "zn_t_log",
    key: "at",
    primary_key: "zn_t_log__pk",
    key_columns: &["tenant_id", "at", "seq"],
    indexes: &[],
    keep: Some(Keep {
        var: "ZN_T_LOG_KEEP_MONTHS",
        default: 12,
        min: 1,
        max: 1200,
    }),
};
const LOG: Table = Table {
    indexes: &[INDEX],
    ..BARE
};

fn role() -> AppRole {
    let name = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    AppRole::new(id(&name)).unwrap_or_else(|e| panic!("{e}"))
}

fn plain(name: &str, ty: ColumnType) -> TableColumn {
    TableColumn::Plain(Column {
        name: id(name),
        ty,
        not_null: true,
        default: None,
    })
}

/// A fresh database with the parent of `zn_t_log`, and the owner's connection.
async fn setup() -> Result<(TestDb, Admin)> {
    setup_with(vec![]).await
}

/// [`setup`] with `checks` on the parent.
async fn setup_with(checks: Vec<NamedCheck>) -> Result<(TestDb, Admin)> {
    let t = TestDb::new("sql", "SELECT 1").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let parent = LOG.create(
        vec![
            plain("tenant_id", ColumnType::Bigint),
            plain("at", ColumnType::Timestamptz),
            plain("seq", ColumnType::Bigint),
            plain("kind", ColumnType::Text),
        ],
        checks,
        &role(),
    )?;
    owner.script(&parent.unit()).await?;
    Ok((t, owner))
}

/// A migrator holding the migration lock, with a short DDL lock timeout.
async fn migrator(t: &TestDb) -> Result<Migrator> {
    migrator_waiting(t, 500).await
}

async fn migrator_waiting(t: &TestDb, lock_timeout_ms: u32) -> Result<Migrator> {
    // The concurrent steps wait as long as the others, at least the shortest wait allowed: a
    // test's locker stops a detach within a second, and a longer wait stays longer.
    let concurrent = lock_timeout_ms.max(ConcurrentLock::MIN_MS);
    let m = Migrator::connect(t.owner_url(), lock_timeout_ms)
        .await?
        .with_concurrent_lock(ConcurrentLock::new(concurrent.into())?);
    m.lock().await?;
    Ok(m)
}

type Run = std::result::Result<Report, Box<(Report, PartitionError)>>;

/// A run with the default statement timeout; an error when anything failed (the first failure).
async fn run(m: &Migrator, table: Table, ahead: u32, now: Month, keep: Option<u32>) -> Run {
    run_limited(m, table, ahead, now, keep, StatementLimit::DEFAULT).await
}

async fn run_limited(
    m: &Migrator,
    table: Table,
    ahead: u32,
    now: Month,
    keep: Option<u32>,
    statement: StatementLimit,
) -> Run {
    let app = role();
    let kept = keep.map(|k| LOG.keep.map(|keep| keep.months(k)));
    let kept: Vec<(&str, zn_sql::partition::KeepMonths)> = match kept {
        Some(Some(Ok(k))) => vec![(LOG.name, k)],
        _ => vec![],
    };
    let tables = [table];
    let work = Work {
        tables: &tables,
        app_role: &app,
        ahead: Ahead::new(ahead).map_err(|e| Box::new((Report::default(), e)))?,
        now,
        keep: &kept,
        parent_lock: std::time::Duration::from_millis(100),
        statement,
    };
    let mut report = Report::default();
    match m.partitions(&work, &mut report).await {
        Ok(()) => match report.failed.first().cloned() {
            None => Ok(report),
            Some(e) => Err(Box::new((report, e))),
        },
        Err(e) => Err(Box::new((report, e))),
    }
}

/// Fails with `message` unless `sql` (a boolean query) holds, as the owner.
async fn holds(owner: &Admin, sql: &str, message: &str) -> Result {
    owner
        .script(&format!(
            "DO $$ BEGIN IF NOT ({sql}) THEN RAISE EXCEPTION '{}'; END IF; END $$",
            message.replace('\'', "''")
        ))
        .await
        .map_err(|e| format!("{message}: {e}"))?;
    Ok(())
}

/// The partitions of `zn_t_log` are exactly `months`, none pending and none DEFAULT.
async fn partitions_are(owner: &Admin, months: &[Month]) -> Result {
    let names: Vec<String> = months
        .iter()
        .map(|m| format!("'{}'", LOG.partition_name(*m)))
        .collect();
    let list = if names.is_empty() {
        "NULL".to_owned()
    } else {
        names.join(", ")
    };
    holds(
        owner,
        &format!(
            "(SELECT coalesce(array_agg(c.relname::text ORDER BY c.relname), '{{}}') \
             FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
             WHERE i.inhparent = 'zn_t_log'::regclass AND NOT i.inhdetachpending) \
             = coalesce(ARRAY[{list}]::text[], '{{}}') \
             AND NOT EXISTS (SELECT 1 FROM pg_inherits WHERE inhparent = 'zn_t_log'::regclass \
             AND inhdetachpending) \
             AND (SELECT partdefid FROM pg_partitioned_table \
             WHERE partrelid = 'zn_t_log'::regclass) = 0"
        ),
        &format!("the partitions differ from {list}"),
    )
    .await
}

fn months(from: Month, count: u32) -> Vec<Month> {
    (0..count).map(|i| from.plus(i)).collect()
}

fn insert(tenant: i64, at: &str, seq: i64) -> String {
    format!(
        "BEGIN; SET LOCAL zn.tenant_id = '{tenant}'; \
         INSERT INTO zn_t_log (tenant_id, at, seq, kind) VALUES ({tenant}, '{at}', {seq}, 'k'); COMMIT"
    )
}

#[tokio::test]
async fn partitions_are_made_ahead_without_blocking_writers_and_a_second_run_changes_nothing()
-> Result {
    let (t, owner) = setup().await?;
    let now = Month::now();
    let m = migrator(&t).await?;
    let first = run(&m, BARE, 3, now, None).await.map_err(|b| b.1)?;
    let made = months(now, 4);
    assert_eq!(
        first.made,
        made.iter()
            .map(|m| LOG.partition_name(*m))
            .collect::<Vec<_>>()
    );
    assert!(
        first.indexed.is_empty() && first.dropped.is_empty(),
        "{first:?}"
    );
    partitions_are(&owner, &made).await?;
    // A writer holds the parent (ROW EXCLUSIVE) in an open transaction while more months are made:
    // attaching takes SHARE UPDATE EXCLUSIVE, so the run never waits for it (lock timeout 500 ms).
    let writer = Admin::connect(t.app_url()).await?;
    writer
        .script(
            "BEGIN; SET LOCAL zn.tenant_id = '1'; \
             INSERT INTO zn_t_log (tenant_id, at, seq, kind) VALUES (1, now(), 1, 'k')",
        )
        .await?;
    let more = run(&m, BARE, 6, now, None).await.map_err(|b| b.1)?;
    assert_eq!(more.made.len(), 3, "{more:?}");
    writer.script("COMMIT").await?;
    let made = months(now, 7);
    partitions_are(&owner, &made).await?;
    // An index declared later: ON ONLY the parent, then built and attached on every partition.
    let indexed = run(&m, LOG, 6, now, None).await.map_err(|b| b.1)?;
    assert_eq!(indexed.indexed.len(), 1 + made.len(), "{indexed:?}");
    assert_eq!(indexed.indexed[0], "zn_t_log__kind__ix");
    holds(
        &owner,
        "(SELECT indisvalid FROM pg_index WHERE indexrelid = 'zn_t_log__kind__ix'::regclass) \
         AND (SELECT count(*) FROM pg_inherits WHERE inhparent = 'zn_t_log__kind__ix'::regclass) = 7",
        "the parent index is not valid with every partition attached",
    )
    .await?;
    // Nothing left to do: the statement timeout set with the two catalog reads in one round trip,
    // the timeout put back in a second, and no DDL.
    let (again, sent) = measure(run(&m, LOG, 6, now, None)).await;
    let again = again.map_err(|b| b.1)?;
    assert!(again.is_empty(), "{again:?}");
    Budget {
        statements: 4,
        round_trips: 2,
    }
    .check("a partition run with nothing to do", sent)?;
    // A month later, one more partition, made with its index attached.
    let later = run(&m, LOG, 6, now.plus(1), None).await.map_err(|b| b.1)?;
    assert_eq!(later.made, [LOG.partition_name(now.plus(7))]);
    assert!(later.indexed.is_empty(), "made with its index: {later:?}");
    holds(
        &owner,
        "(SELECT indisvalid FROM pg_index WHERE indexrelid = 'zn_t_log__kind__ix'::regclass) \
         AND (SELECT count(*) FROM pg_inherits WHERE inhparent = 'zn_t_log__kind__ix'::regclass) = 8",
        "the new partition's index is not attached",
    )
    .await?;
    m.unlock().await?;
    Ok(())
}

#[tokio::test]
async fn a_detach_stopped_half_way_is_finished_by_the_next_run() -> Result {
    let (t, owner) = setup().await?;
    let start = Month::new(2030, 1).ok_or("month")?;
    let m = migrator(&t).await?;
    run(&m, LOG, 3, start, None).await.map_err(|b| b.1)?;
    // Another session holds a lock on the parent, so the detach's second phase, which waits for
    // every older locker, runs out of its lock timeout and leaves the partition pending.
    let reader = Admin::connect(t.owner_url()).await?;
    reader
        .script("BEGIN; LOCK TABLE zn_t_log IN ACCESS SHARE MODE")
        .await?;
    let now = start.plus(3);
    let (stopped, error) = match run(&m, LOG, 1, now, Some(1)).await {
        Ok(r) => return Err(format!("the detach should have stopped: {r:?}").into()),
        Err(e) => *e,
    };
    assert_eq!(error.code(), "ZN-M154", "{error}");
    assert!(
        error.to_string().contains("detaching an expired partition"),
        "{error}"
    );
    assert!(stopped.detached.is_empty(), "{stopped:?}");
    holds(
        &owner,
        "EXISTS (SELECT 1 FROM pg_inherits WHERE inhrelid = 'zn_t_log_p203001'::regclass \
         AND inhdetachpending)",
        "the partition is not detach pending",
    )
    .await?;
    reader.script("ROLLBACK").await?;
    // The next run (an install run: no retention) finishes it and drops nothing: the detached
    // table waits for a run with the retention.
    let next = run(&m, LOG, 1, now, None).await.map_err(|b| b.1)?;
    assert_eq!(next.finalized, ["zn_t_log_p203001"]);
    assert!(
        next.dropped.is_empty() && next.detached.is_empty() && next.made.is_empty(),
        "{next:?}"
    );
    holds(
        &owner,
        "to_regclass('zn_t_log_p203001') IS NOT NULL \
         AND NOT (SELECT relispartition FROM pg_class WHERE oid = 'zn_t_log_p203001'::regclass)",
        "the finished partition is not left detached",
    )
    .await?;
    // A plain table that only holds a partition's name, past the retention: never dropped.
    owner
        .script("CREATE TABLE zn_t_log_p202901 (x int)")
        .await?;
    // `zn maintain` with the retention: the detached table and the other expired month go, oldest
    // first.
    let maintain = run(&m, LOG, 1, now, Some(1)).await.map_err(|b| b.1)?;
    assert_eq!(maintain.detached, ["zn_t_log_p203002"]);
    assert_eq!(maintain.dropped, ["zn_t_log_p203001", "zn_t_log_p203002"]);
    partitions_are(&owner, &months(start.plus(2), 3)).await?;
    holds(
        &owner,
        "to_regclass('zn_t_log_p202901') IS NOT NULL",
        "a table without the partition mark was dropped",
    )
    .await?;
    // A detached table left by a crash before its drop is dropped once past the retention, in
    // month order with the partition detached beside it.
    owner
        .script("ALTER TABLE zn_t_log DETACH PARTITION zn_t_log_p203003")
        .await?;
    let orphan = run(&m, LOG, 1, now.plus(2), Some(1))
        .await
        .map_err(|b| b.1)?;
    assert_eq!(orphan.detached, ["zn_t_log_p203004"]);
    assert_eq!(orphan.dropped, ["zn_t_log_p203003", "zn_t_log_p203004"]);
    // The drop guard refuses a table without the mark even when asked for it by name.
    let refused = owner
        .script(
            &zn_sql::ddl::DdlOp::DropDetached {
                table: id("zn_t_log_p202901"),
            }
            .unit(),
        )
        .await
        .err();
    assert_eq!(refused.as_ref().and_then(|e| e.sqlstate()), Some("ZN153"));
    m.unlock().await?;
    Ok(())
}

#[tokio::test]
async fn a_pending_detach_that_cannot_finish_still_lets_next_month_be_made() -> Result {
    let (t, owner) = setup().await?;
    let start = Month::new(2030, 1).ok_or("month")?;
    let m = migrator(&t).await?;
    run(&m, LOG, 1, start, None).await.map_err(|b| b.1)?;
    // A detach stopped half way, as above: a locker outlives its lock timeout.
    let reader = Admin::connect(t.owner_url()).await?;
    reader
        .script("BEGIN; LOCK TABLE zn_t_log IN ACCESS SHARE MODE")
        .await?;
    let (stopped, error) = match run(&m, LOG, 1, start.plus(2), Some(1)).await {
        Ok(r) => return Err(format!("the detach should have stopped: {r:?}").into()),
        Err(e) => *e,
    };
    assert_eq!(error.code(), "ZN-M154", "{error}");
    assert_eq!(
        stopped.made,
        ["zn_t_log_p203003", "zn_t_log_p203004"],
        "made before the detach"
    );
    assert!(stopped.short.is_empty(), "{stopped:?}");
    reader.script("ROLLBACK").await?;
    m.unlock().await?;
    drop(m);
    // An old snapshot: FINALIZE waits for every snapshot older than its own, past the statement
    // timeout of the run (the lock timeout set longer, so the statement timeout is what stops it).
    let m = migrator_waiting(&t, 10_000).await?;
    let old = Admin::connect(t.owner_url()).await?;
    old.script("BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 1 FROM pg_class LIMIT 1")
        .await?;
    owner.script("CREATE TABLE zn_t_bump (x int)").await?;
    let limit = StatementLimit::new(StatementLimit::MIN_MS)?;
    let (report, error) = match run_limited(&m, LOG, 1, start.plus(3), None, limit).await {
        Ok(r) => return Err(format!("FINALIZE should have timed out: {r:?}").into()),
        Err(e) => *e,
    };
    assert_eq!(error.code(), "ZN-M154", "{error}");
    assert!(
        error.to_string().contains("finishing a pending detach"),
        "{error}"
    );
    assert!(
        matches!(&error, PartitionError::Step { error, .. } if error.sqlstate() == Some("57014")),
        "{error:?}"
    );
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(
        report.made,
        ["zn_t_log_p203005"],
        "next month is made first"
    );
    assert!(
        report.short.is_empty() && report.finalized.is_empty(),
        "{report:?}"
    );
    holds(
        &owner,
        "EXISTS (SELECT 1 FROM pg_inherits WHERE inhrelid = 'zn_t_log_p203001'::regclass \
         AND inhdetachpending)",
        "the partition is not detach pending any more",
    )
    .await?;
    old.script("ROLLBACK").await?;
    let next = run_limited(&m, LOG, 1, start.plus(3), None, limit)
        .await
        .map_err(|b| b.1)?;
    assert_eq!(next.finalized, ["zn_t_log_p203001"]);
    m.unlock().await?;
    Ok(())
}

#[tokio::test]
async fn an_index_declared_in_the_run_that_expires_partitions_ends_valid() -> Result {
    let (t, owner) = setup().await?;
    let start = Month::new(2032, 1).ok_or("month")?;
    let m = migrator(&t).await?;
    run(&m, BARE, 3, start, None).await.map_err(|b| b.1)?;
    let report = run(&m, LOG, 1, start.plus(2), Some(1))
        .await
        .map_err(|b| b.1)?;
    assert_eq!(report.indexed[0], "zn_t_log__kind__ix");
    assert!(
        report
            .indexed
            .contains(&"zn_t_log__kind__ix_p203201".to_owned()),
        "built on the expiring partition too: {report:?}"
    );
    assert_eq!(report.dropped, ["zn_t_log_p203201"]);
    holds(
        &owner,
        "(SELECT indisvalid FROM pg_index WHERE indexrelid = 'zn_t_log__kind__ix'::regclass) \
         AND (SELECT count(*) FROM pg_inherits WHERE inhparent = 'zn_t_log__kind__ix'::regclass) = 3",
        "the parent index is not valid after the expiry",
    )
    .await?;
    m.unlock().await?;
    Ok(())
}

#[tokio::test]
async fn a_year_end_from_a_fixed_december_puts_every_row_in_its_month_under_the_parent_check()
-> Result {
    let kind_check = NamedCheck {
        name: id("zn_t_log__kind__ck"),
        check: Check::MaxChars {
            column: id("kind"),
            max: 8,
        },
    };
    let (t, owner) = setup_with(vec![kind_check]).await?;
    let december = Month::new(2030, 12).ok_or("month")?;
    let m = migrator(&t).await?;
    let report = run(&m, LOG, 2, december, None).await.map_err(|b| b.1)?;
    assert_eq!(
        report.made,
        ["zn_t_log_p203012", "zn_t_log_p203101", "zn_t_log_p203102"]
    );
    assert!(report.short.is_empty(), "{report:?}");
    m.unlock().await?;
    let app = Admin::connect(t.app_url()).await?;
    let rows = [
        ("2030-12-01 00:00:00+00", "zn_t_log_p203012"),
        ("2030-12-31 23:59:59.999999+00", "zn_t_log_p203012"),
        ("2031-01-01 00:00:00+00", "zn_t_log_p203101"),
        ("2031-01-01 00:59:59+01", "zn_t_log_p203012"),
        ("2031-02-28 23:59:59.999999+00", "zn_t_log_p203102"),
    ];
    for (seq, (at, _)) in (1..).zip(rows) {
        app.script(&insert(1, at, seq)).await?;
    }
    for (seq, (_, partition)) in (1..).zip(rows) {
        holds(
            &owner,
            &format!(
                "(SELECT tableoid::regclass::text FROM zn_t_log WHERE seq = {seq}) = '{partition}'"
            ),
            &format!("row {seq} is not in {partition}"),
        )
        .await?;
    }
    for p in ["zn_t_log_p203012", "zn_t_log_p203101", "zn_t_log_p203102"] {
        holds(
            &owner,
            &format!(
                "EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = '{p}'::regclass \
                 AND conname = 'zn_t_log__kind__ck' AND contype = 'c') \
                 AND NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = '{p}'::regclass \
                 AND conname = 'zn_partition_bounds')"
            ),
            &format!("{p} lacks the parent's CHECK or keeps its bounds CHECK"),
        )
        .await?;
    }
    let refused = app
        .script(
            "BEGIN; SET LOCAL zn.tenant_id = '1'; INSERT INTO zn_t_log (tenant_id, at, seq, kind) \
             VALUES (1, '2031-01-15 00:00:00+00', 99, 'longer than eight'); COMMIT",
        )
        .await
        .err();
    let _ = app.script("ROLLBACK").await;
    assert_eq!(refused.as_ref().and_then(|e| e.sqlstate()), Some("23514"));
    let outside = app
        .script(&insert(1, "2031-03-01 00:00:00+00", 100))
        .await
        .err();
    let _ = app.script("ROLLBACK").await;
    assert_eq!(
        outside.as_ref().and_then(|e| e.sqlstate()),
        Some("23514"),
        "no partition for March and no DEFAULT"
    );
    Ok(())
}

#[tokio::test]
async fn expired_partitions_go_while_a_writer_inserts_into_the_current_one() -> Result {
    let (t, owner) = setup().await?;
    let now = Month::now();
    let m = migrator(&t).await?;
    run(&m, LOG, 6, now.minus(3), None).await.map_err(|b| b.1)?;
    partitions_are(&owner, &months(now.minus(3), 7)).await?;
    let stop = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicU32::new(0));
    let writer = Admin::connect(t.app_url()).await?;
    let task = {
        let (stop, written) = (Arc::clone(&stop), Arc::clone(&written));
        tokio::spawn(async move {
            let mut seq = 0;
            while !stop.load(Ordering::Relaxed) {
                seq += 1;
                writer.script(&insert(1, "now", seq)).await?;
                written.fetch_add(1, Ordering::Relaxed);
            }
            Ok::<(), zn_sql::DbError>(())
        })
    };
    while written.load(Ordering::Relaxed) < 5 && !task.is_finished() {
        tokio::task::yield_now().await;
    }
    let maintain = run(&m, LOG, 3, now, Some(1)).await.map_err(|b| b.1)?;
    let before = written.load(Ordering::Relaxed);
    while written.load(Ordering::Relaxed) < before + 5 && !task.is_finished() {
        tokio::task::yield_now().await;
    }
    stop.store(true, Ordering::Relaxed);
    task.await??;
    let gone = [
        LOG.partition_name(now.minus(3)),
        LOG.partition_name(now.minus(2)),
    ];
    assert_eq!(maintain.detached, gone);
    assert_eq!(maintain.dropped, gone);
    partitions_are(&owner, &months(now.minus(1), 5)).await?;
    let total = written.load(Ordering::Relaxed);
    holds(
        &owner,
        &format!("(SELECT count(*) FROM zn_t_log) = {total}"),
        "an insert was lost",
    )
    .await?;
    m.unlock().await?;
    Ok(())
}

#[tokio::test]
async fn a_default_partition_a_foreign_name_and_a_stray_table_are_refused() -> Result {
    let (t, owner) = setup().await?;
    let now = Month::now();
    let m = migrator(&t).await?;
    let missing = run(
        &m,
        Table {
            name: "zn_t_none",
            ..LOG
        },
        3,
        now,
        None,
    )
    .await;
    let (report, error) = *missing.err().ok_or("a missing table was accepted")?;
    assert_eq!(error.code(), "ZN-M153", "{error}");
    assert_eq!(report.short, ["zn_t_none"]);
    assert_eq!(report.fatal(), Some(error));
    owner
        .script("CREATE TABLE zn_t_log_default PARTITION OF zn_t_log DEFAULT")
        .await?;
    let refused = run(&m, LOG, 3, now, None).await;
    let (report, error) = *refused.err().ok_or("a DEFAULT partition was accepted")?;
    assert_eq!(error.code(), "ZN-M153", "{error}");
    assert!(error.to_string().contains("DEFAULT"), "{error}");
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(report.short, ["zn_t_log"]);
    owner.script("DROP TABLE zn_t_log_default").await?;
    owner
        .script(
            "CREATE TABLE zn_t_log_other PARTITION OF zn_t_log \
             FOR VALUES FROM ('2001-01-01 00:00:00+00') TO ('2001-02-01 00:00:00+00')",
        )
        .await?;
    let foreign = run(&m, LOG, 3, now, None).await;
    assert_eq!(foreign.map_err(|b| b.1.code()).err(), Some("ZN-M153"));
    owner.script("DROP TABLE zn_t_log_other").await?;
    owner
        .script(&format!(
            "CREATE TABLE {} (x int)",
            LOG.partition_name(now.plus(1))
        ))
        .await?;
    let stray = run(&m, LOG, 3, now, None).await;
    let (report, error) = *stray.err().ok_or("a stray table was accepted")?;
    assert_eq!(error.code(), "ZN-M153", "{error}");
    assert_eq!(
        report.made,
        [
            LOG.partition_name(now),
            LOG.partition_name(now.plus(2)),
            LOG.partition_name(now.plus(3))
        ],
        "the months around it"
    );
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.short, ["zn_t_log"], "next month is missing");
    assert_eq!(report.fatal(), Some(error));
    partitions_are(&owner, &[now, now.plus(2), now.plus(3)]).await?;
    m.unlock().await?;
    Ok(())
}

#[tokio::test]
async fn partitions_answer_42501_directly_and_isolate_tenants_through_the_parent() -> Result {
    let (t, owner) = setup().await?;
    let start = Month::new(2031, 1).ok_or("month")?;
    let m = migrator(&t).await?;
    run(&m, LOG, 2, start, None).await.map_err(|b| b.1)?;
    m.unlock().await?;
    let app = Admin::connect(t.app_url()).await?;
    for (i, month) in months(start, 3).into_iter().enumerate() {
        let at = month.literal();
        let seq = i64::try_from(i)?;
        app.script(&insert(1, &at, seq)).await?;
        app.script(&insert(2, &at, seq)).await?;
    }
    for month in months(start, 3) {
        let p = LOG.partition_name(month);
        holds(
            &owner,
            &format!(
                "(SELECT relrowsecurity AND relforcerowsecurity FROM pg_class \
                 WHERE oid = '{p}'::regclass) \
                 AND EXISTS (SELECT 1 FROM pg_policy WHERE polrelid = '{p}'::regclass \
                 AND polname = 'tenant')"
            ),
            "a partition lacks forced row-level security",
        )
        .await?;
        for sql in [
            format!("SELECT * FROM {p}"),
            format!("UPDATE {p} SET kind = 'x'"),
            format!("DELETE FROM {p}"),
            format!(
                "INSERT INTO {p} (tenant_id, at, seq, kind) VALUES (1, '{}', 99, 'k')",
                month.literal()
            ),
        ] {
            let e = app
                .script(&format!(
                    "BEGIN; SET LOCAL zn.tenant_id = '1'; {sql}; COMMIT"
                ))
                .await
                .err();
            let _ = app.script("ROLLBACK").await;
            assert_eq!(
                e.as_ref().and_then(|e| e.sqlstate()),
                Some("42501"),
                "{sql}"
            );
        }
    }
    // Through the parent each tenant sees its own three rows, one per partition, and changes only
    // its own.
    for tenant in [1, 2] {
        app.script(&format!(
            "BEGIN; SET LOCAL zn.tenant_id = '{tenant}'; \
             DO $$ BEGIN IF (SELECT count(*) FROM zn_t_log) <> 3 \
             OR EXISTS (SELECT 1 FROM zn_t_log WHERE tenant_id <> {tenant}) \
             THEN RAISE EXCEPTION 'tenant {tenant} sees other rows'; END IF; END $$; \
             UPDATE zn_t_log SET kind = 'mine'; COMMIT"
        ))
        .await?;
    }
    holds(
        &owner,
        "(SELECT count(*) FROM zn_t_log WHERE kind = 'mine') = 6",
        "an update reached another tenant's rows",
    )
    .await?;
    app.script(
        "BEGIN; DO $$ BEGIN IF (SELECT count(*) FROM zn_t_log) <> 0 \
         THEN RAISE EXCEPTION 'rows without a tenant'; END IF; END $$; COMMIT",
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_busy_parent_and_default_privileges_hold_back_only_their_own_steps() -> Result {
    let (t, owner) = setup().await?;
    let start = Month::new(2033, 1).ok_or("month")?;
    let m = migrator(&t).await?;
    run(&m, BARE, 1, start, None).await.map_err(|b| b.1)?;
    // A writer holds the parent open: `CREATE INDEX ON ONLY` wants SHARE, waits its short lock
    // wait on each try and gives up; the months are made all the same.
    let writer = Admin::connect(t.app_url()).await?;
    writer
        .script(
            "BEGIN; SET LOCAL zn.tenant_id = '1'; \
             INSERT INTO zn_t_log (tenant_id, at, seq, kind) VALUES (1, '2033-01-02', 1, 'k')",
        )
        .await?;
    let (report, error) = match run(&m, LOG, 2, start, None).await {
        Ok(r) => return Err(format!("the parent index should have given up: {r:?}").into()),
        Err(e) => *e,
    };
    assert_eq!(error.code(), "ZN-M154", "{error}");
    let text = error.to_string();
    assert!(
        text.contains("making an index on the parent (writers held the parent through 4 tries"),
        "{text}"
    );
    assert_eq!(report.made, ["zn_t_log_p203303"]);
    assert!(
        report.indexed.is_empty() && report.short.is_empty(),
        "{report:?}"
    );
    writer.script("COMMIT").await?;
    let next = run(&m, LOG, 2, start, None).await.map_err(|b| b.1)?;
    assert_eq!(
        next.indexed.len(),
        4,
        "the parent's and three partitions': {next:?}"
    );
    // Default privileges of the owner grant every new table to another role: a new partition is
    // refused and rolled back, so the table is left short.
    owner
        .script("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO pg_monitor")
        .await?;
    let (report, error) = match run(&m, LOG, 3, start, None).await {
        Ok(r) => return Err(format!("a granted partition was accepted: {r:?}").into()),
        Err(e) => *e,
    };
    assert_eq!(error.code(), "ZN-M153", "{error}");
    assert!(
        error
            .to_string()
            .contains("grants rights to a role besides its owner"),
        "{error}"
    );
    assert!(
        report.made.is_empty() && report.short.is_empty(),
        "{report:?}"
    );
    holds(
        &owner,
        "to_regclass('zn_t_log_p203304') IS NULL",
        "the refused partition was kept",
    )
    .await?;
    let short = run(&m, LOG, 3, start.plus(2), None).await;
    let (report, _) = *short.err().ok_or("a granted partition was accepted")?;
    assert_eq!(report.short, ["zn_t_log"], "next month refused: {report:?}");
    owner
        .script("ALTER DEFAULT PRIVILEGES REVOKE SELECT ON TABLES FROM pg_monitor")
        .await?;
    m.unlock().await?;
    Ok(())
}

const UNIQUE: TableIndex = TableIndex {
    name: "zn_t_log__kind__ux",
    columns: &["tenant_id", "kind", "at"],
    unique: true,
};
const UNIQUE_LOG: Table = Table {
    indexes: &[UNIQUE],
    ..BARE
};

#[tokio::test]
async fn a_failed_index_build_holds_back_the_expiry_until_it_succeeds() -> Result {
    let (t, owner) = setup().await?;
    let start = Month::new(2034, 1).ok_or("month")?;
    let m = migrator(&t).await?;
    run(&m, BARE, 3, start, None).await.map_err(|b| b.1)?;
    // Two rows the unique index refuses, in the partition about to expire.
    let app = Admin::connect(t.app_url()).await?;
    app.script(&insert(1, "2034-01-10 00:00:00+00", 1)).await?;
    app.script(&insert(1, "2034-01-10 00:00:00+00", 2)).await?;
    let (report, error) = match run(&m, UNIQUE_LOG, 1, start.plus(2), Some(1)).await {
        Ok(r) => return Err(format!("the unique build should have failed: {r:?}").into()),
        Err(e) => *e,
    };
    assert_eq!(error.code(), "ZN-M154", "{error}");
    assert!(
        error.to_string().contains("building a partition index"),
        "{error}"
    );
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert!(
        report.detached.is_empty() && report.dropped.is_empty(),
        "nothing expires while the parent's index cannot become valid: {report:?}"
    );
    holds(
        &owner,
        "NOT (SELECT indisvalid FROM pg_index WHERE indexrelid = 'zn_t_log__kind__ux'::regclass) \
         AND to_regclass('zn_t_log_p203401') IS NOT NULL",
        "the expiring partition went while the parent's index is invalid",
    )
    .await?;
    owner
        .script("DELETE FROM zn_t_log_p203401 WHERE seq = 2")
        .await?;
    let next = run(&m, UNIQUE_LOG, 1, start.plus(2), Some(1))
        .await
        .map_err(|b| b.1)?;
    assert!(
        next.indexed
            .contains(&"zn_t_log__kind__ux_p203401".to_owned()),
        "{next:?}"
    );
    assert_eq!(next.dropped, ["zn_t_log_p203401"]);
    holds(
        &owner,
        "(SELECT indisvalid FROM pg_index WHERE indexrelid = 'zn_t_log__kind__ux'::regclass)",
        "the parent's index is not valid after the retry",
    )
    .await?;
    m.unlock().await?;
    Ok(())
}

#[tokio::test]
async fn a_parent_index_invalid_with_every_partition_index_attached_is_reported() -> Result {
    let (t, owner) = setup().await?;
    let start = Month::new(2035, 1).ok_or("month")?;
    let m = migrator(&t).await?;
    run(&m, BARE, 2, start, None).await.map_err(|b| b.1)?;
    // The state a drop of a partition without its index leaves: the parent's index invalid while
    // every partition left has its index attached.
    owner
        .script(
            "CREATE INDEX zn_t_log__kind__ix ON ONLY zn_t_log (tenant_id, kind, at); \
             CREATE INDEX zn_t_log__kind__ix_p203502 ON zn_t_log_p203502 (tenant_id, kind, at); \
             ALTER INDEX zn_t_log__kind__ix ATTACH PARTITION zn_t_log__kind__ix_p203502; \
             CREATE INDEX zn_t_log__kind__ix_p203503 ON zn_t_log_p203503 (tenant_id, kind, at); \
             ALTER INDEX zn_t_log__kind__ix ATTACH PARTITION zn_t_log__kind__ix_p203503; \
             ALTER TABLE zn_t_log DETACH PARTITION zn_t_log_p203501; \
             DROP TABLE zn_t_log_p203501",
        )
        .await?;
    let (report, error) = match run(&m, LOG, 1, start.plus(1), None).await {
        Ok(r) => return Err(format!("the invalid index should be reported: {r:?}").into()),
        Err(e) => *e,
    };
    assert_eq!(error.code(), "ZN-M153", "{error}");
    assert!(
        error.to_string().contains(
            "index zn_t_log__kind__ix is not valid though every partition's index is attached"
        ),
        "{error}"
    );
    assert!(report.is_empty() && report.short.is_empty(), "{report:?}");
    m.unlock().await?;
    Ok(())
}

/// A reader holding the parent past the DDL lock timeout (500 ms here) no longer stops an expired
/// partition's `DETACH ... CONCURRENTLY`: under the concurrent lock wait it waits the reader out,
/// within the run's statement timeout, and the partition is detached and dropped in the same run
/// (decisions 5 "Concurrent steps wait longer").
#[tokio::test]
async fn a_detach_outwaits_a_reader_held_past_the_ddl_lock_timeout() -> Result {
    use std::time::Duration;
    let (t, owner) = setup().await?;
    let start = Month::new(2030, 1).ok_or("month")?;
    let m = migrator(&t)
        .await?
        .with_concurrent_lock(ConcurrentLock::new(30_000)?);
    run(&m, LOG, 3, start, None).await.map_err(|b| b.1)?;
    let reader = Admin::connect(t.owner_url()).await?;
    reader
        .script("BEGIN; LOCK TABLE zn_t_log IN ACCESS SHARE MODE")
        .await?;
    let reader_lets_go = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        holds(
            &owner,
            "EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
             AND query LIKE 'ALTER TABLE%DETACH PARTITION%' AND wait_event_type = 'Lock')",
            "the detach is not waiting for the reader",
        )
        .await?;
        reader.script("ROLLBACK").await?;
        Ok::<(), Box<dyn Error>>(())
    };
    let (ran, released) = tokio::join!(run(&m, LOG, 1, start.plus(3), Some(1)), reader_lets_go);
    released?;
    let ran = ran.map_err(|b| b.1)?;
    let expired = ["zn_t_log_p203001", "zn_t_log_p203002"];
    assert_eq!(ran.detached, expired, "{ran:?}");
    assert_eq!(ran.dropped, expired, "{ran:?}");
    holds(
        &owner,
        "NOT EXISTS (SELECT 1 FROM pg_inherits WHERE inhdetachpending)",
        "a detach was left pending",
    )
    .await?;
    m.unlock().await?;
    Ok(())
}

#[tokio::test]
async fn the_probe_of_an_install_runs_first_statement_says_when_the_step_has_work() -> Result {
    let (t, owner) = setup().await?;
    let now = Month::now();
    let m = migrator(&t).await?;
    m.ensure_ledger().await?;
    m.apply(&zn_sql::ddl::FrameworkMigration {
        id: "test-0001-release",
        ops: [
            zn_sql::control::release_tables()?,
            zn_sql::control::migrator::release_numbered_column()?,
            zn_sql::control::migrator::release_ids_column()?,
            zn_sql::control::migrator::release_steps_column()?,
            zn_sql::control::migrator::release_held_columns()?,
        ]
        .concat(),
    })
    .await?;
    let ahead = Ahead::new(3)?;
    let due = async |table: Table| -> Result<bool> {
        let start = m
            .latest_releases_held_due(3, &Due::of(&[table], ahead, now), None)
            .await?;
        assert!(start.held, "the run holds its lock");
        assert!(start.unknown.is_empty(), "no list, nothing compared");
        Ok(start.due)
    };
    // No table, nothing to do; then the parent alone has no partition and no index.
    let none = m.latest_releases_held_due(3, &Due::none(), None).await?;
    assert!(!none.due);
    assert!(
        due(Table {
            name: "zn_t_none",
            ..LOG
        })
        .await?,
        "a missing table"
    );
    assert!(due(LOG).await?, "no partition yet");
    run(&m, LOG, 3, now, None).await.map_err(|b| b.1)?;
    assert!(!due(LOG).await?, "everything made");
    assert!(!due(BARE).await?, "no index declared");
    assert!(
        due(Table {
            name: "zn_t_log_p200001",
            ..LOG
        })
        .await?,
        "a table that is not partitioned"
    );
    // A month further ahead than the run made, the index missing or not valid, a DEFAULT.
    let further = Due::of(&[LOG], Ahead::new(4)?, now);
    assert!(
        m.latest_releases_held_due(3, &further, None).await?.due,
        "a month missing"
    );
    owner.script("DROP INDEX zn_t_log__kind__ix").await?;
    assert!(due(LOG).await?, "the parent's index is missing");
    // Made ON ONLY the parent, it is not valid until every partition's index is attached.
    owner
        .script("CREATE INDEX zn_t_log__kind__ix ON ONLY zn_t_log (tenant_id, kind, at)")
        .await?;
    assert!(due(LOG).await?, "the parent's index is not valid");
    run(&m, LOG, 3, now, None).await.map_err(|b| b.1)?;
    assert!(!due(LOG).await?, "made again");
    owner
        .script("CREATE TABLE zn_t_log_default PARTITION OF zn_t_log DEFAULT")
        .await?;
    assert!(due(LOG).await?, "a DEFAULT partition");
    owner.script("DROP TABLE zn_t_log_default").await?;
    // A detach a reader stopped half way stays pending.
    let reader = Admin::connect(t.owner_url()).await?;
    reader
        .script("BEGIN; LOCK TABLE zn_t_log IN ACCESS SHARE MODE")
        .await?;
    let gone = run(&m, LOG, 3, now.plus(13), Some(1)).await;
    reader.script("ROLLBACK").await?;
    assert!(gone.is_err(), "the detach should have stopped");
    assert!(due(LOG).await?, "a pending detach");
    m.unlock().await?;
    Ok(())
}
