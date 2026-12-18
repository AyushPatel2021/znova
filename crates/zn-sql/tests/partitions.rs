//! Time partitions against Postgres 18 (docs/decisions.md 7.7 slice 1), on a test-only partitioned
//! table (`zn_t_log`; no framework table is partitioned yet):
//!
//! 1. partitions are made ahead without blocking a writer on the parent, an index declared later is
//!    built on every older partition and attached, and a second run changes nothing in two catalog
//!    statements; there is never a DEFAULT partition;
//! 2. a detach stopped half way stays pending and the next run finishes it, then the partition past
//!    the retention is detached and dropped;
//! 3. expired partitions are detached and dropped while a writer inserts into the current one;
//! 4. a DEFAULT partition, a partition named outside the pattern and a stray table holding a name to
//!    make are refused (`ZN-M153`), and nothing is changed;
//! 5. as `zn_app`, a direct `SELECT`, `INSERT`, `UPDATE` or `DELETE` on a partition answers `42501`,
//!    every partition forces row-level security with the tenant policy, and reads through the
//!    parent see only the tenant's own rows in every partition.
mod common;

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use common::id;
use zn_sql::admin::Admin;
use zn_sql::control::Migrator;
use zn_sql::control::migrator::{Report, Work};
use zn_sql::ddl::{AppRole, Column, ColumnType, TableColumn};
use zn_sql::partition::{Ahead, Keep, Month, Table, TableIndex};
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
    let t = TestDb::new("sql", "SELECT 1").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let parent = LOG.create(
        vec![
            plain("tenant_id", ColumnType::Bigint),
            plain("at", ColumnType::Timestamptz),
            plain("seq", ColumnType::Bigint),
            plain("kind", ColumnType::Text),
        ],
        vec![],
        &role(),
    )?;
    owner.script(&parent.unit()).await?;
    Ok((t, owner))
}

/// A migrator holding the migration lock, with a short DDL lock timeout.
async fn migrator(t: &TestDb) -> Result<Migrator> {
    let m = Migrator::connect(t.owner_url(), 500).await?;
    m.lock().await?;
    Ok(m)
}

async fn run(
    m: &Migrator,
    table: Table,
    ahead: u32,
    now: Month,
    keep: Option<u32>,
) -> std::result::Result<Report, Box<(Report, zn_sql::partition::PartitionError)>> {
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
    };
    let mut report = Report::default();
    match m.partitions(&work, &mut report).await {
        Ok(()) => Ok(report),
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
    // Nothing left to do: two catalog statements and no DDL.
    let (again, sent) = measure(run(&m, LOG, 6, now, None)).await;
    let again = again.map_err(|b| b.1)?;
    assert!(again.is_empty(), "{again:?}");
    Budget {
        statements: 2,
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
    // The next run (an install run: no retention) finishes it first and drops it, nothing else.
    let next = run(&m, LOG, 1, now, None).await.map_err(|b| b.1)?;
    assert_eq!(next.finalized, ["zn_t_log_p203001"]);
    assert_eq!(next.dropped, ["zn_t_log_p203001"]);
    assert!(next.detached.is_empty() && next.made.is_empty(), "{next:?}");
    holds(
        &owner,
        "to_regclass('zn_t_log_p203001') IS NULL",
        "the finished partition is not dropped",
    )
    .await?;
    // `zn maintain` with the retention: the other expired month goes, oldest first.
    let maintain = run(&m, LOG, 1, now, Some(1)).await.map_err(|b| b.1)?;
    assert_eq!(maintain.detached, ["zn_t_log_p203002"]);
    assert_eq!(maintain.dropped, ["zn_t_log_p203002"]);
    partitions_are(&owner, &months(start.plus(2), 3)).await?;
    // A detached table left by a crash before its drop is dropped once past the retention.
    owner
        .script("ALTER TABLE zn_t_log DETACH PARTITION zn_t_log_p203003")
        .await?;
    let orphan = run(&m, LOG, 1, now.plus(2), Some(1))
        .await
        .map_err(|b| b.1)?;
    assert_eq!(orphan.dropped, ["zn_t_log_p203004", "zn_t_log_p203003"]);
    m.unlock().await?;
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
    assert_eq!(missing.map_err(|b| b.1.code()).err(), Some("ZN-M153"));
    owner
        .script("CREATE TABLE zn_t_log_default PARTITION OF zn_t_log DEFAULT")
        .await?;
    let refused = run(&m, LOG, 3, now, None).await;
    let (report, error) = *refused.err().ok_or("a DEFAULT partition was accepted")?;
    assert_eq!(error.code(), "ZN-M153", "{error}");
    assert!(error.to_string().contains("DEFAULT"), "{error}");
    assert!(report.is_empty(), "{report:?}");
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
        [LOG.partition_name(now)],
        "the month before it"
    );
    partitions_are(&owner, &[now]).await?;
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
