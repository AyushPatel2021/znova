//! The relaxed columns against Postgres 18 (docs/decisions.md section 3 "A field made optional
//! during a rolling deploy"): the owner records, forgets and marks them, the control connection
//! reads them a keyset page at a time, and a read trusting a view sends its trusted statement only
//! on a leased scanner and only before the view's instant, as `zn_app`.
#![allow(clippy::unwrap_used)]
mod common;

use std::error::Error;
use std::time::{Duration, Instant};

use common::{items, setup, text};
use zn_sql::admin::Admin;
use zn_sql::control::{
    self, Control, Mark, Migrator, RelaxedColumn, RelaxedPage, ReleasePhase, Seen,
};
use zn_sql::db::{Db, DbConfig, ReadRows, Sent, Trust};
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

/// The documents of a new release.
fn documents() -> control::migrator::NewRelease {
    control::migrator::NewRelease {
        state: serde_json::json!({}),
        steps: serde_json::json!({"v": 1}),
        held: serde_json::json!([]),
        loose: serde_json::json!([]),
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
        ops: [
            control::release_tables()?,
            control::migrator::release_numbered_column()?,
            control::migrator::release_sync_column()?,
            control::migrator::release_ids_column()?,
            control::migrator::release_steps_column()?,
            control::migrator::release_held_columns()?,
        ]
        .concat(),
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
    // A server of G 30 s, range statements of 8 s and the 1 s margin.
    let columns = |after: Option<RelaxedColumn>, limit: u32| {
        let c = &c;
        async move {
            Ok::<_, zn_sql::DbError>(
                c.relaxed_columns(after.as_ref(), limit, 30_000, 9_000)
                    .await?
                    .columns,
            )
        }
    };
    // No mark yet: nothing to trust, whatever the server's G.
    assert_eq!(
        c.relaxed_columns(None, 10, 30_000, 9_000).await?,
        RelaxedPage {
            until: None,
            trust_ms: None,
            columns: vec![]
        }
    );
    m.record_relaxed(5, &[]).await?;
    m.record_relaxed(5, &[col("b", "x"), col("a", "y"), col("a", "y")])
        .await?;
    assert_eq!(columns(None, 10).await?, [col("a", "y"), col("b", "x")]);
    // One keyset page at a time, after the last row of the one before.
    let first = columns(None, 1).await?;
    assert_eq!(first, [col("a", "y")]);
    let second = columns(first.last().cloned(), 1).await?;
    assert_eq!(second, [col("b", "x")]);
    assert_eq!(columns(second.last().cloned(), 1).await?, Vec::new());
    for bad in [0, control::MAX_RELAXED_LIMIT + 1] {
        let refused = c
            .relaxed_columns(None, bad, 30_000, 9_000)
            .await
            .err()
            .map(|e| e.code());
        assert_eq!(refused, Some("ZN-S390"), "{bad}");
    }
    // Recorded again by a later release, a column outlives the earlier release's contract.
    m.record_relaxed(7, &[col("a", "y")]).await?;
    m.prune_relaxed(5, &[]).await?;
    assert_eq!(columns(None, 10).await?, [col("a", "y")]);
    // What is kept stays in the same statement, whatever its release.
    m.record_relaxed(6, &[col("b", "x")]).await?;
    m.prune_relaxed(7, &[col("b", "x"), col("b", "x"), col("c", "z")])
        .await?;
    assert_eq!(columns(None, 10).await?, [col("b", "x")]);
    m.prune_relaxed(7, &[]).await?;
    assert_eq!(columns(None, 10).await?, Vec::new());
    // The application role reads neither table.
    let app = Control::connect(t.app_url()).await?;
    let denied = app.relaxed_columns(None, 10, 30_000, 9_000).await.err();
    assert_eq!(denied.as_ref().and_then(|e| e.sqlstate()), Some("42501"));
    Ok(())
}

#[tokio::test]
async fn the_mark_caps_the_trust_and_a_lowered_wait_keeps_the_one_before_as_the_floor() -> Result {
    let (t, m) = migrated().await?;
    let c = Control::connect(t.owner_url()).await?;
    let (latest, mark) = m.latest_releases_marked(3).await?;
    assert_eq!((latest.len(), mark), (0, None));
    assert_eq!(
        m.latest_releases_held(3).await?,
        (vec![], false),
        "none, unlocked"
    );
    m.set_relaxed_mark(3, 30_000).await?;
    let marked = m.latest_releases_marked(3).await?.1;
    assert_eq!(
        marked,
        Some(Mark {
            release: 3,
            wait_ms: 30_000,
            floor_ms: 30_000
        })
    );
    // Trusted from the read's start for the lesser G less the statement timeout and the margin.
    let trust = |own: i64| {
        let c = &c;
        async move {
            let page = c.relaxed_columns(None, 10, own, 9_000).await?;
            assert!(page.until.is_some(), "an instant with the trust");
            Ok::<_, zn_sql::DbError>(page.trust_ms)
        }
    };
    assert_eq!(trust(30_000).await?, Some(21_000));
    assert_eq!(trust(20_000).await?, Some(11_000), "the server's shorter G");
    assert_eq!(
        trust(60_000).await?,
        Some(21_000),
        "never more than the stored G"
    );
    // A lowered G: servers trust the lower one at once, a run still waits the one before.
    m.set_relaxed_mark(3, 10_000).await?;
    assert_eq!(trust(60_000).await?, Some(1_000));
    assert_eq!(
        m.latest_releases_marked(3).await?.1,
        Some(Mark {
            release: 3,
            wait_ms: 10_000,
            floor_ms: 30_000
        })
    );
    // Raised again: the floor is the new G; the same G again changes nothing.
    m.set_relaxed_mark(3, 40_000).await?;
    m.set_relaxed_mark(3, 40_000).await?;
    assert_eq!(
        m.latest_releases_marked(3)
            .await?
            .1
            .map(|k| (k.wait_ms, k.floor_ms)),
        Some((40_000, 40_000))
    );
    // The floor of a lowered G lasts that G and the margin, then goes.
    m.set_relaxed_mark(3, 500).await?;
    m.set_relaxed_mark(3, 100).await?;
    assert_eq!(
        m.latest_releases_marked(3).await?.1.map(|k| k.floor_ms),
        Some(40_000),
        "the 40 s before the 500 ms are still the floor"
    );

    let id = m
        .insert_release_marked((ReleasePhase::Expanding, "sha", "key"), documents(), 30_000)
        .await?;
    let (latest, marked) = m.latest_releases_marked(3).await?;
    assert_eq!(marked.map(|k| (k.release, k.wait_ms)), Some((id, 30_000)));
    assert_eq!(
        latest.first().map(|r| (r.id, r.phase)),
        Some((id, ReleasePhase::Expanding))
    );
    // A run's finish moves the phase and marks in one statement.
    m.set_relaxed_mark(1, 30_000).await?;
    m.set_release_phase_marked(id, ReleasePhase::Expanded, id, 30_000)
        .await?;
    let (latest, marked) = m.latest_releases_marked(3).await?;
    assert_eq!(marked.map(|k| k.release), Some(id));
    assert_eq!(
        latest.first().map(|r| (r.id, r.phase)),
        Some((id, ReleasePhase::Expanded))
    );
    assert_eq!(m.latest_releases(3).await?, latest, "the same releases");

    // The database's clock: a wait from now has not passed, none has.
    let from = m.database_clock().await?;
    let (left, seen) = m.relax_wait_left(&from, 60_000).await?;
    assert!(left > 0 && left <= 60_000, "{left}");
    assert_eq!(seen, unlocked(0), "this session holds no lock");
    seen_on_the_run_session(&t, &m, &from).await
}

#[tokio::test]
async fn a_lowered_wait_stops_being_the_floor_after_its_length_and_the_margin() -> Result {
    let (_t, m) = migrated().await?;
    m.set_relaxed_mark(1, 500).await?;
    m.set_relaxed_mark(1, 100).await?;
    let floor = || async { Ok::<_, zn_sql::DbError>(m.latest_releases_marked(1).await?.1) };
    assert_eq!(floor().await?.map(|k| k.floor_ms), Some(500));
    // 500 ms and the 1 s margin; slept a little longer, a lower bound only.
    tokio::time::sleep(Duration::from_millis(1_700)).await;
    assert_eq!(
        floor().await?.map(|k| (k.wait_ms, k.floor_ms)),
        Some((100, 100))
    );
    Ok(())
}

/// Items of tenant 1 named `name`, or all of them, in id order, as a read.
fn named(filter: Cond) -> Read {
    let mut root = items(1, &["id", "name"], filter);
    root.limit = Some(10);
    Read {
        root,
        refs: vec![],
        files: Vec::new(),
        nested: vec![],
        count: None,
        names: Names::default(),
        keyset: None,
        arms: Vec::new(),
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

/// A clone of the items with the guard and the relaxed tables, and the database's instant `g_ms`
/// from now (the mark's G, no statement timeout or margin kept), read as a server does.
async fn guarded(g_ms: i64) -> Result<(TestDb, String)> {
    let t = TestDb::new("sql", &setup()).await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let app = zn_sql::ddl::AppRole::new(zn_sql::Ident::new(&app)?)?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(&FrameworkMigration {
        id: "test-0001-relaxed",
        ops: [
            control::relaxed_tables()?,
            vec![control::relaxed_guard(&app)?],
        ]
        .concat(),
    })
    .await?;
    m.unlock().await?;
    m.set_relaxed_mark(1, g_ms).await?;
    let page = Control::connect(t.owner_url())
        .await?
        .relaxed_columns(None, 1, g_ms, 0)
        .await?;
    let until = page.until.ok_or("an instant")?;
    Ok((t, until))
}

#[tokio::test]
async fn a_trusted_read_goes_out_only_on_a_leased_scanner_before_its_instant() -> Result {
    let (t, until) = guarded(60_000).await?;
    let trusted = named(name_is("bob"));
    let closed = named(Cond::True);
    let all = vec![text("ada"), text("bob"), None];
    let ahead = Trust {
        until: Instant::now() + Duration::from_secs(60),
        until_db: &until,
    };

    let (rows, sent) = t.db().read_trusting(&trusted, &closed, ahead).await?;
    assert_eq!(
        sent,
        Sent::Trusted,
        "a range read on a scanner before the instant"
    );
    assert_eq!(names(&rows), [text("bob")]);

    let passed = Trust {
        until: Instant::now(),
        until_db: &until,
    };
    let (rows, sent) = t.db().read_trusting(&trusted, &closed, passed).await?;
    assert_eq!(
        sent,
        Sent::Closed,
        "this machine's instant passed: the closed read"
    );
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
    assert_eq!(sent, Sent::Closed, "a point read");
    assert_eq!(names(&rows), [text("bob")]);

    // A pool without scanners reads ranges on its readers: the closed read.
    let mut config = DbConfig::new(t.app_url().to_owned());
    config.readers = 1;
    config.writers = 1;
    config.scanners = 0;
    let unleased = Db::connect(&config).await?;
    let (rows, sent) = unleased.read_trusting(&trusted, &closed, ahead).await?;
    assert_eq!(sent, Sent::Closed, "no scanner");
    assert_eq!(names(&rows), all);
    Ok(())
}

#[tokio::test]
async fn the_database_refuses_a_trusted_page_past_its_instant_and_the_closed_one_goes_out() -> Result
{
    // A mark of 1 ms: the database's instant is 1 ms after the read, long past by the page.
    let (t, until) = guarded(1).await?;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let trusted = named(name_is("bob"));
    let closed = named(Cond::True);
    // This machine's clock still says trusted: only the database's guard stops it.
    let ahead = Trust {
        until: Instant::now() + Duration::from_secs(60),
        until_db: &until,
    };
    let (rows, sent) = t.db().read_trusting(&trusted, &closed, ahead).await?;
    assert_eq!(sent, Sent::Refused);
    assert_eq!(names(&rows), [text("ada"), text("bob"), None]);
    // A trusted page that matches no row is refused too: the guard runs once per statement, not
    // per row, so a guard moved into the rows' filter would let this one through empty.
    let (rows, sent) = t
        .db()
        .read_trusting(&named(name_is("nobody")), &closed, ahead)
        .await?;
    assert_eq!(sent, Sent::Refused, "an empty trusted page");
    assert_eq!(names(&rows), [text("ada"), text("bob"), None]);
    Ok(())
}

#[tokio::test]
async fn a_page_whose_instant_passes_while_it_waits_for_a_scanner_sends_the_closed_read() -> Result
{
    let (t, until) = guarded(60_000).await?;
    let mut config = DbConfig::new(t.app_url().to_owned());
    config.readers = 1;
    config.writers = 1;
    config.scanners = 1;
    config.waits.connection = Duration::from_secs(20);
    let db = Db::connect(&config).await?;
    // The only scanner waits on a lock the owner holds; the page queues behind it.
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    owner
        .script("BEGIN; LOCK TABLE demo_item IN ACCESS EXCLUSIVE MODE")
        .await?;
    let trusted = named(name_is("bob"));
    let closed = named(Cond::True);
    let holder = db.read(&closed);
    let soon = Trust {
        until: Instant::now() + Duration::from_millis(300),
        until_db: &until,
    };
    let page = async {
        // Asked once the blocker holds the scanner.
        tokio::time::sleep(Duration::from_millis(100)).await;
        db.read_trusting(&trusted, &closed, soon).await
    };
    let release = async {
        // Released only after the page's instant passed: a lower bound, no ceiling.
        tokio::time::sleep(Duration::from_millis(600)).await;
        owner.script("COMMIT").await
    };
    let (held, paged, released) = tokio::join!(holder, page, release);
    released?;
    held?;
    let (rows, sent) = paged?;
    assert_eq!(
        sent,
        Sent::Closed,
        "picked after the wait, past the instant"
    );
    assert_eq!(names(&rows), [text("ada"), text("bob"), None]);
    Ok(())
}

/// unlocked: `older` servers seen by a session that does not hold the run's lock.
fn unlocked(older: i64) -> Seen {
    Seen {
        older,
        own_session: false,
    }
}

/// What a run sees: older servers by their name only (a server of this framework is none), and
/// its own session only while it holds the lock; another session holding it, as a backend a
/// transaction pooler picked would, reads as not the run's.
async fn seen_on_the_run_session(t: &TestDb, m: &Migrator, from: &str) -> Result {
    let named = |name: &str| format!("{} application_name={name}", t.owner_url());
    let older = Admin::connect(&named(control::OLDER_SERVER_APPLICATION)).await?;
    let current = Admin::connect(&named(control::SERVER_APPLICATION)).await?;
    m.lock().await?;
    let locked = Seen {
        older: 1,
        own_session: true,
    };
    assert_eq!(m.relax_wait_left(from, 0).await?, (0, locked));
    assert_eq!(m.older_servers_seen().await?, locked);
    // The releases read a run makes right after the lock carries the same tripwire.
    let (latest, held) = m.latest_releases_held(3).await?;
    assert_eq!((latest, held), (m.latest_releases(3).await?, true));
    m.unlock().await?;
    assert!(!m.latest_releases_held(3).await?.1, "unlocked");
    let other = Migrator::connect(t.owner_url(), 2000).await?;
    other.lock().await?;
    assert_eq!(
        m.older_servers_seen().await?,
        unlocked(1),
        "another session's lock"
    );
    assert!(
        !m.latest_releases_held(3).await?.1,
        "another session's lock"
    );
    other.unlock().await?;
    drop((older, current));
    Ok(())
}

/// A release's steps come back on every read and go once it is contracted, on both writes of the
/// phase (docs/decisions.md 5 "The recorded steps", #985).
#[tokio::test]
async fn a_releases_steps_come_back_until_it_is_contracted() -> Result {
    let (_t, m) = migrated().await?;
    let steps = || async { Ok::<_, zn_sql::DbError>(m.latest_releases(1).await?[0].steps.clone()) };
    let record =
        || m.insert_release_marked((ReleasePhase::Expanding, "sha", "key"), documents(), 30_000);
    let kept = Some(serde_json::json!({"v": 1}));
    let id = record().await?;
    m.set_release_phase_marked(id, ReleasePhase::Expanded, id, 30_000)
        .await?;
    assert_eq!(steps().await?, kept);
    let latest = m.latest_releases(1).await?;
    assert_eq!(m.latest_releases_marked(1).await?.0, latest);
    assert_eq!(m.latest_releases_held(1).await?.0, latest);
    m.set_release_phase_marked(id, ReleasePhase::Contracted, id, 30_000)
        .await?;
    assert_eq!(steps().await?, None);
    let second = record().await?;
    m.set_release_phase(second, ReleasePhase::Expanded).await?;
    assert_eq!(steps().await?, kept);
    m.set_release_phase(second, ReleasePhase::Contracted)
        .await?;
    assert_eq!(steps().await?, None);
    Ok(())
}

/// A release's held bridges and loose columns come back on every read. One an older framework
/// recorded has no held ones, and takes the loose columns of the newest release that has some
/// (docs/decisions.md 5 "The columns of a release row", #1083).
#[tokio::test]
async fn an_older_frameworks_release_keeps_the_loose_columns_before_it() -> Result {
    use serde_json::json;
    let (t, m) = migrated().await?;
    let older = |sha: &'static str| m.insert_release(ReleasePhase::Expanded, sha, json!({}));
    let record = |held, loose| {
        let new = control::migrator::NewRelease {
            held,
            loose,
            ..documents()
        };
        m.insert_release_marked((ReleasePhase::Expanded, "new", "key"), new, 30_000)
    };
    older("first").await?;
    assert_eq!(m.latest_releases(1).await?[0].loose, None, "none has any");
    record(json!(["one"]), json!(["a"])).await?;
    record(json!([]), json!(["b"])).await?;
    for sha in ["x", "y", "z"] {
        older(sha).await?;
    }
    let (b, a) = (Some(json!(["b"])), Some(json!(["a"])));
    let latest = m.latest_releases(6).await?;
    let read: Vec<_> = latest
        .iter()
        .map(|r| (r.held.clone(), r.loose.clone()))
        .collect();
    assert_eq!(
        read,
        [
            (None, b.clone()),
            (None, b.clone()),
            (None, b.clone()),
            (Some(json!([])), b),
            (Some(json!(["one"])), a),
            (None, None),
        ]
    );
    assert_eq!(m.latest_releases_marked(6).await?.0, latest);
    assert_eq!(m.latest_releases_held(6).await?.0, latest);
    // A release that says "none" ends it: an empty list is an answer, null is not.
    record(json!([]), json!([])).await?;
    older("after").await?;
    assert_eq!(m.latest_releases(1).await?[0].loose, Some(json!([])));
    drop(t);
    Ok(())
}
