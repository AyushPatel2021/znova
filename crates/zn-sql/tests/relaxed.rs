//! The relaxed columns against Postgres 18 (docs/decisions.md section 3 "A field made optional
//! during a rolling deploy"): the owner records, forgets and marks them, the control connection
//! reads them a keyset page at a time, and a read trusting a view sends its trusted statement only
//! on a leased scanner and only before the view's instant, as `zn_app`.
#![allow(clippy::unwrap_used)]
mod common;

use std::error::Error;
use std::time::{Duration, Instant};

use common::{items, setup, text};
use zn_sql::control::{self, Control, Migrator, RelaxedColumn, ReleasePhase};
use zn_sql::db::{Db, DbConfig, ReadRows};
use zn_sql::ddl::FrameworkMigration;
use zn_sql::query::{CmpOp, Cond, Names, Read, Value};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn col(table: &str, column: &str) -> RelaxedColumn {
    RelaxedColumn {
        table: table.to_owned(),
        column: column.to_owned(),
    }
}

/// A clone with the release tables and the relaxed tables, and its owner migrator (unlocked).
async fn migrated() -> Result<(TestDb, Migrator)> {
    let t = TestDb::new("sql", "SELECT 1").await?;
    // A deployment sets no default privileges: the owner's tables reach `zn_app` only by a grant.
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    zn_sql::admin::Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM {app}"
        ))
        .await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(&FrameworkMigration {
        id: "test-0001-release",
        ops: control::release_tables()?,
    })
    .await?;
    m.apply(&FrameworkMigration {
        id: "test-0002-relaxed",
        ops: control::relaxed_tables()?,
    })
    .await?;
    m.unlock().await?;
    Ok((t, m))
}

#[tokio::test]
async fn relaxed_columns_are_recorded_paged_forgotten_and_marked() -> Result {
    let (t, m) = migrated().await?;
    let c = Control::connect(t.owner_url()).await?;
    assert_eq!(c.relaxed_columns(None, 10).await?, Vec::new());
    m.record_relaxed(5, &[]).await?;
    m.record_relaxed(5, &[col("b", "x"), col("a", "y"), col("a", "y")])
        .await?;
    assert_eq!(
        c.relaxed_columns(None, 10).await?,
        [col("a", "y"), col("b", "x")]
    );
    // One keyset page at a time, after the last row of the one before.
    let first = c.relaxed_columns(None, 1).await?;
    assert_eq!(first, [col("a", "y")]);
    let second = c.relaxed_columns(first.last(), 1).await?;
    assert_eq!(second, [col("b", "x")]);
    assert_eq!(c.relaxed_columns(second.last(), 1).await?, Vec::new());
    for bad in [0, control::MAX_RELAXED_LIMIT + 1] {
        let refused = c.relaxed_columns(None, bad).await.err().map(|e| e.code());
        assert_eq!(refused, Some("ZN-S390"), "{bad}");
    }
    // Recorded again by a later release, a column outlives the earlier release's contract.
    m.record_relaxed(7, &[col("a", "y")]).await?;
    m.prune_relaxed(5).await?;
    assert_eq!(c.relaxed_columns(None, 10).await?, [col("a", "y")]);
    m.prune_relaxed(7).await?;
    assert_eq!(c.relaxed_columns(None, 10).await?, Vec::new());

    assert_eq!(m.relaxed_mark().await?, None);
    m.set_relaxed_mark(3).await?;
    assert_eq!(m.relaxed_mark().await?, Some(3));
    let id = m
        .insert_release_marked(ReleasePhase::Expanding, "sha", serde_json::json!({}))
        .await?;
    assert_eq!(
        m.relaxed_mark().await?,
        Some(id),
        "marked in the same statement"
    );
    let latest = m.latest_releases(1).await?;
    assert_eq!(
        latest.first().map(|r| (r.id, r.phase)),
        Some((id, ReleasePhase::Expanding))
    );
    // A run's finish moves the phase and marks in one statement.
    m.set_relaxed_mark(1).await?;
    m.set_release_phase_marked(id, ReleasePhase::Expanded, id)
        .await?;
    assert_eq!(m.relaxed_mark().await?, Some(id));
    let latest = m.latest_releases(1).await?;
    assert_eq!(
        latest.first().map(|r| (r.id, r.phase)),
        Some((id, ReleasePhase::Expanded))
    );
    // The application role reads neither table.
    let app = Control::connect(t.app_url()).await?;
    let denied = app.relaxed_columns(None, 10).await.err();
    assert_eq!(denied.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    Ok(())
}

/// Items of tenant 1 named `name`, or all of them, in id order, as a read.
fn named(filter: Cond) -> Read {
    let mut root = items(1, &["id", "name"], filter);
    root.limit = Some(10);
    Read {
        root,
        refs: vec![],
        nested: vec![],
        count: None,
        names: Names::default(),
        keyset: None,
    }
}

fn name_is(name: &str) -> Cond {
    Cond::Cmp {
        col: common::col("l", "name"),
        op: CmpOp::Eq,
        value: Value::Text(name.to_owned()),
    }
}

fn names(r: &ReadRows) -> Vec<Option<Value>> {
    r.rows.iter().map(|row| row.columns[1].clone()).collect()
}

#[tokio::test]
async fn a_trusted_read_goes_out_only_on_a_leased_scanner_before_its_instant() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let trusted = named(name_is("bob"));
    let closed = named(Cond::True);
    let all = vec![text("ada"), text("bob"), None];
    let ahead = Instant::now() + Duration::from_secs(60);

    let (rows, sent) = t.db().read_trusting(&trusted, &closed, ahead).await?;
    assert!(sent, "a range read on a scanner before the instant");
    assert_eq!(names(&rows), [text("bob")]);

    let (rows, sent) = t
        .db()
        .read_trusting(&trusted, &closed, Instant::now())
        .await?;
    assert!(!sent, "the instant passed: the closed read");
    assert_eq!(names(&rows), all);

    // A point read rides a shared reader: the closed read, whatever the instant.
    let by_id = |extra: Cond| {
        named(Cond::And(vec![
            Cond::Cmp {
                col: common::col("l", "id"),
                op: CmpOp::Eq,
                value: Value::Int(2),
            },
            extra,
        ]))
    };
    let (rows, sent) = t
        .db()
        .read_trusting(&by_id(name_is("ada")), &by_id(Cond::True), ahead)
        .await?;
    assert!(!sent, "a point read");
    assert_eq!(names(&rows), [text("bob")]);

    // A pool without scanners reads ranges on its readers: the closed read.
    let mut config = DbConfig::new(t.app_url().to_owned());
    config.readers = 1;
    config.writers = 1;
    config.scanners = 0;
    let unleased = Db::connect(&config).await?;
    let (rows, sent) = unleased.read_trusting(&trusted, &closed, ahead).await?;
    assert!(!sent, "no scanner");
    assert_eq!(names(&rows), all);
    Ok(())
}
