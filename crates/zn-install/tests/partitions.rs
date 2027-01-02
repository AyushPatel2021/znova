//! The upgrade from a release that declares no partitioned table, then: every install run makes the
//! partitions of the current month and `Options::partitions_ahead`
//! months of each partitioned framework table (docs/decisions.md 7.7 slice 1), against Postgres 18:
//! a fresh run makes them, a second run changes nothing, a run with more months ahead adds only the
//! missing ones, a failed step that leaves the current and next months in place is reported in the
//! outcome without failing the run, a run of an older binary on a newer database makes them too, and a table whose migration has not run (no partition for the
//! current month can be made) refuses the run with `ZN-M153`. The table is
//! a test-only one (`zn_t_log`); the partition work itself is proved in zn-sql's `tests/partitions.rs`.
mod common;

use common::{Result, Shop, T1, T2, app_role, database};
use zn_install::{Executor, Options};
use zn_sql::Ident;
use zn_sql::control::Migrator;
use zn_sql::ddl::{Column, ColumnType, FrameworkMigration, TableColumn};
use zn_sql::partition::{Ahead, Month, Table};

const LOG: Table = Table {
    name: "zn_t_log",
    key: "at",
    primary_key: "zn_t_log__pk",
    key_columns: &["tenant_id", "at", "seq"],
    indexes: &[],
    keep: None,
};
static TABLES: [Table; 1] = [LOG];
static MISSING: [Table; 1] = [Table {
    name: "zn_t_none",
    ..LOG
}];

fn plain(name: &str, ty: ColumnType) -> Result<TableColumn> {
    Ok(TableColumn::Plain(Column {
        name: Ident::new(name)?,
        ty,
        not_null: true,
        default: None,
    }))
}

#[tokio::test]
async fn every_install_run_makes_the_partitions_ahead_and_a_second_run_changes_nothing() -> Result {
    let (t, executor) = database().await?;
    let parent = LOG.create(
        vec![
            plain("tenant_id", ColumnType::Bigint)?,
            plain("at", ColumnType::Timestamptz)?,
            plain("seq", ColumnType::Bigint)?,
        ],
        vec![],
        &app_role()?,
    )?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.apply(&FrameworkMigration {
        id: "test-0001-log",
        ops: vec![parent],
    })
    .await?;
    m.unlock().await?;
    let path = common::ModulePath::new()?;
    let v1 = path.shop(Shop::V1)?;
    // The release before: no partitioned table declared, so its run makes none (no statement).
    let executor = executor.with_partitioned(&[]);
    let previous = executor.run(&v1, &[T1, T2], &Options::default()).await?;
    assert!(previous.partitions.is_empty(), "{:?}", previous.partitions);
    // This release declares the table: its first run makes the months, its second nothing.
    let executor = executor.with_partitioned(&TABLES);
    let now = Month::now();
    let first = executor.run(&v1, &[T1, T2], &Options::default()).await?;
    let names = |from: u32, to: u32| -> Vec<String> {
        (from..=to)
            .map(|i| LOG.partition_name(now.plus(i)))
            .collect()
    };
    assert_eq!(
        first.partitions.made,
        names(0, 3),
        "the default 3 months ahead"
    );
    let second = executor.run(&v1, &[T1, T2], &Options::default()).await?;
    assert!(second.partitions.is_empty(), "{:?}", second.partitions);
    let more = Options {
        partitions_ahead: Ahead::new(5)?,
        ..Options::default()
    };
    let third = executor.run(&v1, &[T1, T2], &more).await?;
    assert_eq!(third.partitions.made, names(4, 5));
    assert!(executor.run(&v1, &[T1], &more).await?.partitions.is_empty());
    // An older binary on a newer database plans nothing, and still makes the coming months (#986).
    let older = Executor::new(t.owner_url(), app_role()?, t.db().clone())
        .with_partitioned(&TABLES)
        .with_framework(&["test-0001-log"]);
    let further = Options {
        partitions_ahead: Ahead::new(6)?,
        ..Options::default()
    };
    let served = older.run(&v1, &[T1], &further).await?;
    assert!(served.older && !served.newer.is_empty());
    assert_eq!(served.partitions.made, names(6, 6));
    // A stray table holding a later month's name: that step fails, the run does not.
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let stray = LOG.partition_name(now.plus(7));
    owner
        .script(&format!("CREATE TABLE {stray} (x int)"))
        .await?;
    let further = Options {
        partitions_ahead: Ahead::new(8)?,
        ..Options::default()
    };
    let hiccup = executor.run(&v1, &[T1], &further).await?;
    assert_eq!(hiccup.partitions.made, names(8, 8));
    assert_eq!(hiccup.partitions.failed.len(), 1, "{:?}", hiccup.partitions);
    assert_eq!(hiccup.partitions.failed[0].code(), "ZN-M153");
    assert!(
        hiccup.partitions.short.is_empty(),
        "{:?}",
        hiccup.partitions
    );
    owner.script(&format!("DROP TABLE {stray}")).await?;
    // A partitioned table whose migration has not run refuses the run with the partition code.
    let refused = executor
        .with_partitioned(&MISSING)
        .run(&v1, &[T1], &Options::default())
        .await
        .err()
        .map(|e| (e.code(), e.to_string()));
    let (code, text) = refused.ok_or("a missing partitioned table was accepted")?;
    assert_eq!(code, "ZN-M153");
    assert!(
        text.starts_with("ZN-M153: partitioned table zn_t_none: it does not exist"),
        "{text}"
    );
    Ok(())
}
