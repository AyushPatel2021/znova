//! Connection lanes and their limits against Postgres 18, as `zn_app` (`docs/decisions.md` section 8,
//! "Limits per lane"): each lane's bounds as the server applies them, a slow point read ending in its
//! own bound without holding up the reader, a dropped range read and a dropped transaction stopping
//! on the server, lock and idle bounds, writer and scanner waits with the per-tenant share, an
//! opening for one transaction, one reconnect for many callers, and what a lost or refused commit
//! reports.
mod common;

use std::error::Error;
use std::time::{Duration, Instant};

use common::{col, id, setup, table, text};
use zn_sql::query::{CmpOp, Cond, Delete, Insert, Select, TenantId, Value};
use zn_sql::{CommitWatch, Db, DbConfig, DbError, Limits, Opening, Waits};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// The shared schema plus `slow(seconds)` and views that sleep per row or show the session's bounds.
fn schema() -> String {
    setup()
        + r"
CREATE FUNCTION slow(seconds float8) RETURNS int8 LANGUAGE sql VOLATILE
  AS 'SELECT 1::int8 FROM pg_sleep(seconds)';
CREATE VIEW demo_slow WITH (security_invoker = true) AS
  SELECT i.tenant_id, i.id, slow(3) AS waited FROM demo_item AS i;
CREATE VIEW demo_half WITH (security_invoker = true) AS
  SELECT i.tenant_id, i.id, slow(0.5) AS waited FROM demo_item AS i;
CREATE VIEW demo_stuck WITH (security_invoker = true) AS
  SELECT i.tenant_id, i.id, slow(20) AS waited FROM demo_item AS i;
CREATE VIEW demo_settings WITH (security_invoker = true) AS
  SELECT i.tenant_id, i.id,
    (SELECT setting FROM pg_settings WHERE name = 'statement_timeout') AS statement_ms,
    (SELECT setting FROM pg_settings WHERE name = 'lock_timeout') AS lock_ms,
    (SELECT setting FROM pg_settings WHERE name = 'idle_in_transaction_session_timeout') AS idle_ms,
    (SELECT setting FROM pg_settings WHERE name = 'transaction_timeout') AS transaction_ms,
    (SELECT setting FROM pg_settings WHERE name = 'client_connection_check_interval') AS check_ms,
    current_setting('jit') AS jit
  FROM demo_item AS i;
CREATE FUNCTION refuse_at_commit() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.email = 'refused@commit' THEN
    RAISE EXCEPTION 'refused at commit' USING ERRCODE = '23514';
  END IF;
  IF NEW.email = 'slow@commit' THEN
    PERFORM pg_sleep(0.6);
  END IF;
  IF NEW.email = 'locked@commit' THEN
    PERFORM 1 FROM demo_item WHERE tenant_id = 1 AND id = 3 FOR UPDATE;
  END IF;
  RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER refuse_at_commit AFTER INSERT ON demo_item
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refuse_at_commit();
"
}

/// A read of `view` for tenant 1: by id 1 (a point read) or the first row (a range read).
fn read(view: &str, columns: &[&str], point: bool) -> Select {
    let filter = if point {
        Cond::Cmp {
            col: col("l", "id"),
            op: CmpOp::Eq,
            value: Value::Int(1),
        }
    } else {
        Cond::True
    };
    Select {
        tenant: TenantId(1),
        from: table(view, "l"),
        columns: columns.iter().map(|c| col("l", c)).collect(),
        filter,
        order: vec![],
        limit: Some(1),
        offset: None,
    }
}

fn for_tenant(mut q: Select, tenant: i64) -> Select {
    q.tenant = TenantId(tenant);
    q
}

const SETTINGS: [&str; 6] = [
    "statement_ms",
    "lock_ms",
    "idle_ms",
    "transaction_ms",
    "check_ms",
    "jit",
];

fn texts(rows: &[Vec<Option<Value>>]) -> Vec<String> {
    rows.first().map_or_default(|r| {
        r.iter()
            .map(|v| match v {
                Some(Value::Text(s)) => s.clone(),
                other => format!("{other:?}"),
            })
            .collect()
    })
}

/// A pool of `application` (so a test can find its sessions) with `f` applied to the request
/// defaults.
async fn pool(t: &TestDb, application: &str, f: impl FnOnce(&mut DbConfig)) -> Result<Db> {
    let mut c = DbConfig::requests(format!("{} application_name={application}", t.app_url()));
    f(&mut c);
    Ok(Db::connect(&c).await?)
}

/// A plain owner connection, to watch sessions and hold locks.
async fn owner(t: &TestDb) -> Result<tokio_postgres::Client> {
    let (client, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(client)
}

/// Polls `sql` (one `int8`) every 20 ms until it answers `want` or `within` passes; how long it took.
async fn until(
    c: &tokio_postgres::Client,
    sql: &str,
    application: &str,
    want: i64,
    within: Duration,
) -> Result<Option<Duration>> {
    let started = Instant::now();
    while started.elapsed() < within {
        let n: i64 = c.query_one(sql, &[&application]).await?.try_get(0)?;
        if n == want {
            return Ok(Some(started.elapsed()));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(None)
}

const ACTIVE: &str = "SELECT count(*) FROM pg_stat_activity \
     WHERE application_name = $1 AND state = 'active'";

fn sqlstate(e: &DbError) -> Option<&str> {
    e.sqlstate()
}

#[tokio::test]
async fn each_lane_runs_on_its_own_bounds() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    // A connection string trying to loosen a bound loses: the lane's options come after its own.
    let url = format!("{} options='-c statement_timeout=1'", t.app_url());
    let db = Db::connect(&DbConfig::requests(url)).await?;
    let point = db.select(&read("demo_settings", &SETTINGS, true)).await?;
    assert_eq!(texts(&point), ["2000", "1000", "15000", "0", "1000", "off"]);
    let range = db.select(&read("demo_settings", &SETTINGS, false)).await?;
    assert_eq!(texts(&range), ["8000", "1000", "15000", "0", "1000", "off"]);
    let tx = db.begin(TenantId(1)).await?;
    let write = tx.select(&read("demo_settings", &SETTINGS, true)).await?;
    tx.rollback().await?;
    assert_eq!(
        texts(&write),
        ["5000", "2000", "15000", "12000", "1000", "off"]
    );
    // The job and install pools carry theirs.
    let jobs = Db::connect(&DbConfig::jobs(t.app_url(), 2)).await?;
    let tx = jobs.begin(TenantId(1)).await?;
    let job = tx.select(&read("demo_settings", &SETTINGS, true)).await?;
    tx.rollback().await?;
    assert_eq!(
        texts(&job),
        ["30000", "5000", "60000", "295000", "1000", "off"]
    );
    let install = Db::connect(&DbConfig::install(t.app_url())).await?;
    let all = install
        .select(&read("demo_settings", &SETTINGS, false))
        .await?;
    assert_eq!(texts(&all), ["600000", "5000", "60000", "0", "5000", "off"]);
    // The control and owner connections read theirs back when they open.
    zn_sql::control::Control::connect_with(t.owner_url(), Limits::CONTROL).await?;
    zn_sql::admin::Admin::connect_with(t.owner_url(), Limits::ADMIN).await?;
    let refused = zn_sql::admin::Admin::connect_with(
        t.owner_url(),
        Limits {
            lock: Duration::ZERO,
            ..Limits::ADMIN
        },
    )
    .await
    .err()
    .map(|e| e.code());
    assert_eq!(refused, Some("ZN-S326"));
    Ok(())
}

#[tokio::test]
async fn a_slow_point_read_ends_at_its_bound_and_the_reader_answers_right_after() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "pointslow", |c| {
        c.readers = 1;
        c.scanners = 0;
    })
    .await?;
    let started = Instant::now();
    let q = read("demo_slow", &["waited"], true);
    let slow = db.select(&q);
    let after = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let r = db.ping().await;
        (r, started.elapsed())
    };
    let (slow, (ping, answered)) = tokio::join!(slow, after);
    let failed = started.elapsed();
    assert_eq!(
        slow.as_ref().err().and_then(sqlstate),
        Some("57014"),
        "{slow:?}"
    );
    assert!(ping.is_ok(), "{ping:?}");
    // The ping queued behind the slow read on the one reader, and answered as soon as it ended.
    assert!(
        answered >= Duration::from_millis(1900) && answered < Duration::from_millis(2600),
        "ping answered after {answered:?}"
    );
    assert!(failed < Duration::from_millis(2600), "{failed:?}");
    assert_eq!(db.lanes().point.statement_timeouts, 1);
    Ok(())
}

#[tokio::test]
async fn a_dropped_range_read_stops_on_the_server() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "droprange", |c| {
        c.readers = 1;
        c.writers = 1;
        c.scanners = 1;
        c.waits.per_tenant = 1;
    })
    .await?;
    let watch = owner(&t).await?;
    let cut = tokio::time::timeout(
        Duration::from_millis(100),
        db.select(&read("demo_stuck", &["waited"], false)),
    )
    .await;
    assert!(cut.is_err(), "the read was cut off by the timeout");
    let gone = until(&watch, ACTIVE, "droprange", 0, Duration::from_millis(1500)).await?;
    assert!(gone.is_some(), "the stuck read still runs on the server");
    // The scanner came back in the background: the next range read finds one.
    let next = db
        .select(&read("demo_settings", &["statement_ms"], false))
        .await?;
    assert_eq!(texts(&next), ["8000"]);
    assert!(db.lanes().range.reopens >= 1);
    Ok(())
}

#[tokio::test]
async fn a_dropped_transaction_releases_its_row_lock() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "droptx", |c| c.scanners = 0).await?;
    let tx = db.begin(TenantId(1)).await?;
    let deleted = tx
        .delete(&Delete {
            tenant: TenantId(1),
            from: table("demo_item", "l"),
            ids: vec![2],
            filter: Cond::True,
        })
        .await?;
    assert_eq!(deleted, 1);
    // A statement still running when the request is cut off, then the transaction dropped.
    let cut = tokio::time::timeout(
        Duration::from_millis(100),
        tx.select(&read("demo_stuck", &["waited"], true)),
    )
    .await;
    assert!(cut.is_err());
    drop(tx);
    let watch = owner(&t).await?;
    let started = Instant::now();
    let mut free = false;
    while started.elapsed() < Duration::from_millis(1500) {
        let probe = "BEGIN; SELECT 1 FROM demo_item WHERE tenant_id = 1 AND id = 2 FOR UPDATE NOWAIT; ROLLBACK";
        if watch.batch_execute(probe).await.is_ok() {
            free = true;
            break;
        }
        watch.batch_execute("ROLLBACK").await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(free, "the row lock outlived its dropped transaction");
    Ok(())
}

#[tokio::test]
async fn a_held_row_lock_fails_a_write_within_the_lock_bound() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "rowlock", |c| c.scanners = 0).await?;
    let holder = owner(&t).await?;
    holder
        .batch_execute("BEGIN; SELECT 1 FROM demo_item WHERE tenant_id = 1 AND id = 1 FOR UPDATE")
        .await?;
    let tx = db.begin(TenantId(1)).await?;
    let started = Instant::now();
    let refused = tx
        .delete(&Delete {
            tenant: TenantId(1),
            from: table("demo_item", "l"),
            ids: vec![1],
            filter: Cond::True,
        })
        .await
        .err();
    let took = started.elapsed();
    assert_eq!(
        refused.as_ref().and_then(sqlstate),
        Some("55P03"),
        "{refused:?}"
    );
    assert!(
        took >= Duration::from_millis(1900) && took < Duration::from_millis(2600),
        "{took:?}"
    );
    tx.rollback().await.ok();
    holder.batch_execute("ROLLBACK").await?;
    assert_eq!(db.lanes().write.lock_timeouts, 1);
    Ok(())
}

#[tokio::test]
async fn every_writer_leased_refuses_after_the_wait() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "busy", |c| {
        c.writers = 2;
        c.scanners = 0;
        c.waits.per_tenant = 1;
    })
    .await?;
    let (a, b) = (db.begin(TenantId(1)).await?, db.begin(TenantId(2)).await?);
    let started = Instant::now();
    let refused = db.begin(TenantId(3)).await.err();
    let took = started.elapsed();
    assert_eq!(refused.as_ref().map(DbError::code), Some("ZN-S327"));
    assert!(
        took >= Duration::from_millis(1000) && took < Duration::from_millis(1500),
        "{took:?}"
    );
    // The message names the lane and the wait, never the tenant.
    let text = refused.map_or_default(|e| e.to_string());
    assert!(
        text.contains("writer") && !text.contains("tenant"),
        "{text}"
    );
    drop((a, b));
    let lanes = db.lanes();
    assert_eq!((lanes.write.busy, lanes.write.size), (1, 2));
    assert!(lanes.write.wait_total >= Duration::from_millis(1000));
    Ok(())
}

#[tokio::test]
async fn a_tenant_at_its_share_waits_while_another_gets_the_last_writer() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "share", |c| {
        c.writers = 3;
        c.scanners = 0;
        c.waits = Waits {
            connection: Duration::from_secs(3),
            per_tenant: 2,
        };
    })
    .await?;
    let first = db.begin(TenantId(1)).await?;
    let _second = db.begin(TenantId(1)).await?;
    let third = tokio::spawn({
        let db = db.clone();
        async move { db.begin(TenantId(1)).await.map(|tx| tx.tenant()) }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!third.is_finished(), "tenant 1 holds its share of 2");
    let started = Instant::now();
    let other = db.begin(TenantId(2)).await?;
    assert!(started.elapsed() < Duration::from_millis(200));
    assert_eq!(db.lanes().write.in_use, 3);
    first.commit().await?;
    assert_eq!(third.await??, TenantId(1));
    other.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn range_reads_share_the_scanners_and_leave_the_readers_free() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "scanners", |c| {
        c.readers = 1;
        c.writers = 1;
        c.scanners = 2;
        c.waits.per_tenant = 1;
    })
    .await?;
    let slow = tokio::spawn({
        let db = db.clone();
        async move {
            db.select(&read("demo_slow", &["waited"], false))
                .await
                .map(|r| r.len())
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Tenant 1 holds its share of the scanners: its next range read waits, then is refused.
    let started = Instant::now();
    let refused = db
        .select(&read("demo_settings", &["statement_ms"], false))
        .await
        .err();
    assert_eq!(refused.map(|e| e.code()), Some("ZN-S327"));
    assert!(started.elapsed() >= Duration::from_millis(1000));
    // Another tenant gets the other scanner at once, and a point read is not behind the slow one.
    let started = Instant::now();
    db.select(&for_tenant(
        read("demo_settings", &["statement_ms"], false),
        2,
    ))
    .await?;
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
    let started = Instant::now();
    db.select(&read("demo_settings", &["statement_ms"], true))
        .await?;
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(slow.await??, 1);
    assert_eq!(db.lanes().range.busy, 1);
    Ok(())
}

#[tokio::test]
async fn an_opening_raises_a_bound_for_one_transaction_only() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "opening", |c| {
        c.scanners = 0;
        c.write.statement = Duration::from_millis(200);
    })
    .await?;
    let half = read("demo_half", &["waited"], true);
    let tx = db.begin(TenantId(1)).await?;
    let e = tx.select(&half).await.err();
    assert_eq!(e.as_ref().and_then(sqlstate), Some("57014"));
    drop(tx);
    let raised = Opening {
        statement: Some(Duration::from_secs(2)),
        lock: Some(Duration::from_millis(300)),
        ..Opening::default()
    };
    let tx = db.begin_with(TenantId(1), raised).await?;
    assert_eq!(tx.select(&half).await?.len(), 1);
    let shown = tx
        .select(&read("demo_settings", &SETTINGS[..2], true))
        .await?;
    assert_eq!(texts(&shown), ["2000", "300"]);
    tx.commit().await?;
    // The next transaction on the same connection is back on the lane's bounds.
    let tx = db.begin(TenantId(1)).await?;
    let shown = tx
        .select(&read("demo_settings", &SETTINGS[..2], true))
        .await?;
    assert_eq!(texts(&shown), ["200", "2000"]);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn an_idle_or_overlong_transaction_is_ended_by_the_server() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let idle = pool(&t, "idle", |c| {
        c.scanners = 0;
        c.write.idle_in_transaction = Duration::from_millis(300);
    })
    .await?;
    let tx = idle.begin(TenantId(1)).await?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let ended = tx
        .select(&read("demo_settings", &["statement_ms"], true))
        .await
        .err();
    assert!(matches!(ended, Some(DbError::Ended(_))), "{ended:?}");
    assert!(tx.commit().await.is_err());
    let long = pool(&t, "overlong", |c| {
        c.scanners = 0;
        c.write.transaction = Some(Duration::from_millis(700));
    })
    .await?;
    let tx = long.begin(TenantId(1)).await?;
    let mut ended = None;
    for _ in 0..10 {
        if let Err(e) = tx.select(&read("demo_half", &["waited"], true)).await {
            ended = Some(e);
            break;
        }
    }
    assert!(matches!(&ended, Some(DbError::Ended(_))), "{ended:?}");
    assert_eq!(ended.map(|e| e.code()), Some("ZN-S320"));
    Ok(())
}

#[tokio::test]
async fn five_callers_on_a_closed_reader_cause_one_reconnect() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "reopen", |c| {
        c.readers = 1;
        c.writers = 1;
        c.scanners = 0;
    })
    .await?;
    let watch = owner(&t).await?;
    watch
        .execute(
            "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity WHERE application_name = $1",
            &[&"reopen"],
        )
        .await?;
    let q = read("demo_settings", &["statement_ms"], true);
    let (r1, r2, r3, r4, r5) = tokio::join!(
        db.select(&q),
        db.select(&q),
        db.select(&q),
        db.select(&q),
        db.select(&q)
    );
    for r in [r1, r2, r3, r4, r5] {
        assert_eq!(texts(&r?), ["2000"]);
    }
    assert_eq!(db.lanes().point.reopens, 1);
    Ok(())
}

/// Sessions of `application` now.
async fn sessions(c: &tokio_postgres::Client, application: &str) -> Result<i64> {
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE application_name = $1";
    Ok(c.query_one(sql, &[&application]).await?.try_get(0)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storm_of_dropped_leases_never_opens_more_than_the_lanes() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "storm", |c| {
        c.readers = 1;
        c.writers = 2;
        c.scanners = 2;
        c.waits = Waits {
            connection: Duration::from_secs(3),
            per_tenant: 1,
        };
    })
    .await?;
    let watch = owner(&t).await?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Samples the pool's connections (open or opening) every millisecond while the storm runs.
    // This reads the census, the very counter under test, so it only shows the pool agrees with
    // itself; the server-side count of sessions below is the real proof.
    let sampler = tokio::spawn({
        let (stop, db) = (stop.clone(), db.clone());
        async move {
            let (mut range, mut write) = (0, 0);
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let lanes = db.lanes();
                range = range.max(lanes.range.open);
                write = write.max(lanes.write.open);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            (range, write)
        }
    });
    let (one, two) = (
        for_tenant(read("demo_stuck", &["waited"], false), 1),
        for_tenant(read("demo_stuck", &["waited"], false), 2),
    );
    let cut = Duration::from_millis(40);
    for _ in 0..8 {
        // Every lease dropped mid-statement: each one closes its connection and asks for a refill
        // while the next lease asks for a connection of its own.
        let write = |tenant: i64| {
            let db = db.clone();
            async move {
                let tx = db.begin(TenantId(tenant)).await?;
                tx.select(&read("demo_stuck", &["waited"], true)).await?;
                Ok::<_, DbError>(())
            }
        };
        let (_, _, _, _, _, _) = tokio::join!(
            tokio::time::timeout(cut, db.select(&one)),
            tokio::time::timeout(cut, db.select(&two)),
            tokio::time::timeout(cut, db.select(&one)),
            tokio::time::timeout(cut, db.select(&two)),
            tokio::time::timeout(cut, write(1)),
            tokio::time::timeout(cut, write(2)),
        );
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    // Every lease was dropped, yet the pool never held or opened more than each lane's size.
    assert_eq!(sampler.await?, (2, 2));
    let lanes = db.lanes();
    assert!(lanes.range.reopens >= 2, "the lane did reopen: {lanes:?}");
    // On the server a dropped lease's backend lives on until its client check notices (1 s);
    // after that the pool's sessions are the lanes' again: 1 reader + 2 writers + 2 scanners.
    let settled = until(
        &watch,
        "SELECT (CASE WHEN count(*) <= 5 THEN 1 ELSE 0 END)::int8 FROM pg_stat_activity WHERE application_name = $1",
        "storm",
        1,
        Duration::from_secs(3),
    )
    .await?;
    assert!(
        settled.is_some(),
        "abandoned backends outlived their client check"
    );
    // And it still serves.
    let next = db
        .select(&read("demo_settings", &["statement_ms"], false))
        .await?;
    assert_eq!(texts(&next), ["8000"]);
    Ok(())
}

#[tokio::test]
async fn a_dropped_migrator_leaves_no_session_behind() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let url = format!("{} application_name=migdrop", t.owner_url());
    let m = zn_sql::control::Migrator::connect(&url, 3000).await?;
    let watch = owner(&t).await?;
    assert_eq!(sessions(&watch, "migdrop").await?, 1);
    drop(m);
    let gone = until(
        &watch,
        "SELECT count(*) FROM pg_stat_activity WHERE application_name = $1",
        "migdrop",
        0,
        Duration::from_millis(1500),
    )
    .await?;
    assert!(gone.is_some(), "the migrator's session outlived it");
    Ok(())
}

#[tokio::test]
async fn a_connection_lost_at_commit_leaves_the_outcome_unknown() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "lostcommit", |c| {
        c.readers = 1;
        c.writers = 1;
        c.scanners = 0;
    })
    .await?;
    let tx = db.begin(TenantId(1)).await?;
    tx.select(&read("demo_settings", &["statement_ms"], true))
        .await?;
    let watch = owner(&t).await?;
    watch
        .execute(
            "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity WHERE application_name = $1",
            &[&"lostcommit"],
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let e = tx.commit().await.err();
    // Never "nothing committed": a commit lost on its way may have committed.
    assert!(matches!(e, Some(DbError::CommitUnknown(_))), "{e:?}");
    assert_eq!(e.as_ref().map(DbError::code), Some("ZN-S329"));
    assert_eq!(e.and_then(|e| e.retry_after()), None);
    // The lane recovers, and a lost ROLLBACK rolled back either way.
    let tx = db.begin(TenantId(1)).await?;
    watch
        .execute(
            "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity WHERE application_name = $1",
            &[&"lostcommit"],
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let e = tx.rollback().await.err();
    assert!(matches!(e, Some(DbError::Ended(_))), "{e:?}");
    let tx = db.begin(TenantId(1)).await?;
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_read_behind_a_schema_change_is_not_a_record_conflict() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "readlock", |c| {
        c.readers = 1;
        c.writers = 1;
        c.scanners = 1;
        c.waits.per_tenant = 1;
    })
    .await?;
    let holder = owner(&t).await?;
    holder
        .batch_execute("BEGIN; LOCK TABLE demo_item IN ACCESS EXCLUSIVE MODE")
        .await?;
    let point = db
        .select(&read("demo_settings", &["statement_ms"], true))
        .await
        .err();
    let range = db
        .select(&read("demo_settings", &["statement_ms"], false))
        .await
        .err();
    holder.batch_execute("ROLLBACK").await?;
    assert!(
        matches!(
            &point,
            Some(DbError::ReadLocked {
                lane: zn_sql::Lane::Point,
                ..
            })
        ),
        "{point:?}"
    );
    assert!(
        matches!(
            &range,
            Some(DbError::ReadLocked {
                lane: zn_sql::Lane::Range,
                ..
            })
        ),
        "{range:?}"
    );
    // Retries still see a lock timeout, and the answer may say when to retry.
    assert_eq!(point.as_ref().and_then(sqlstate), Some("55P03"));
    assert_eq!(
        range.and_then(|e| e.retry_after()),
        Some(Duration::from_secs(1))
    );
    let lanes = db.lanes();
    assert_eq!(
        (lanes.point.lock_timeouts, lanes.range.lock_timeouts),
        (1, 1)
    );
    Ok(())
}

/// Terminates the sessions of `application` from another thread while this one blocks, so this
/// (current-thread) runtime cannot see them close before it sends its next statement.
fn terminate_unseen(owner_url: String, application: &'static str) -> Result {
    let killed = std::thread::spawn(move || {
        zn_sql::block_on(async move {
            let (c, conn) = tokio_postgres::connect(&owner_url, tokio_postgres::NoTls).await?;
            tokio::spawn(conn);
            c.execute(
                "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity \
                 WHERE application_name = $1",
                &[&application],
            )
            .await
        })
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    })
    .join()
    .map_err(|_| "the terminating thread panicked")?;
    Ok(killed.map(drop)?)
}

#[tokio::test]
async fn a_dead_idle_writer_on_a_full_lane_is_replaced_at_begin() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "deadwriter", |c| {
        c.readers = 1;
        c.writers = 1;
        c.scanners = 0;
    })
    .await?;
    for _ in 0..3 {
        // The one writer is open and idle; its session is killed unseen, so it still reads as
        // open and `BEGIN` meets the dead session. The dead connection must give its place back
        // so the new one opens at once, not wait for a peer the full lane cannot have (`ZN-S320`
        // after the connect bound).
        db.begin(TenantId(1)).await?.rollback().await?;
        terminate_unseen(t.owner_url().to_owned(), "deadwriter")?;
        let started = Instant::now();
        let tx = db.begin(TenantId(1)).await?;
        tx.rollback().await?;
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }
    let write = db.lanes().write;
    assert_eq!((write.open, write.reopens), (1, 3), "{write:?}");
    Ok(())
}

#[tokio::test]
async fn a_commit_the_server_refuses_keeps_its_connection() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "refused", |c| {
        c.readers = 1;
        c.writers = 1;
        c.scanners = 0;
    })
    .await?;
    let tx = db.begin(TenantId(1)).await?;
    tx.insert(&Insert {
        tenant: TenantId(1),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("email"), id("group")],
        computed: Vec::new(),
        rows: vec![vec![text("refused@commit"), None]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    let e = tx.commit().await.err();
    // A deferred check refused at COMMIT: rolled back, reported as the server's error.
    assert_eq!(e.as_ref().and_then(sqlstate), Some("23514"), "{e:?}");
    assert_eq!(e.map(|e| e.code()), Some("ZN-S321"));
    // The healthy session went back to the lane: nothing reopened.
    let tx = db.begin(TenantId(1)).await?;
    tx.rollback().await?;
    let write = db.lanes().write;
    assert_eq!((write.reopens, write.open), (0, 1), "{write:?}");
    let watch = owner(&t).await?;
    let saved: i64 = watch
        .query_one(
            "SELECT count(*) FROM demo_item WHERE email = 'refused@commit'",
            &[],
        )
        .await?
        .try_get(0)?;
    assert_eq!(saved, 0);
    Ok(())
}

/// One row of `demo_item` for tenant 1 with `email`.
fn one_item(email: &str) -> Insert {
    Insert {
        tenant: TenantId(1),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("email"), id("group")],
        computed: Vec::new(),
        rows: vec![vec![text(email), None]],
        returning: vec![],
        money: Vec::new(),
    }
}

#[tokio::test]
async fn a_commit_whose_caller_is_cancelled_runs_to_its_answer() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "cutcommit", |c| {
        c.readers = 1;
        c.writers = 1;
        c.scanners = 0;
    })
    .await?;
    // A rollback under a watch sends no COMMIT.
    let quiet = CommitWatch::default();
    quiet
        .watch(async { db.begin(TenantId(1)).await?.rollback().await })
        .await?;
    assert!(!quiet.sent());
    // The caller gives up 100 ms into a COMMIT that takes 600 ms (a deferred trigger sleeps).
    let tx = db.begin(TenantId(1)).await?;
    tx.insert(&one_item("slow@commit")).await?;
    let watch = CommitWatch::default();
    let cut = tokio::time::timeout(Duration::from_millis(100), watch.watch(tx.commit())).await;
    assert!(cut.is_err(), "the commit answered before the cut: {cut:?}");
    assert!(watch.sent(), "the watch saw the COMMIT go out");
    // The COMMIT was not cut short: it commits, and its connection goes back to the lane.
    let owner = owner(&t).await?;
    let saved = until(
        &owner,
        "SELECT count(*) FROM demo_item WHERE email = $1",
        "slow@commit",
        1,
        Duration::from_secs(3),
    )
    .await?;
    assert!(
        saved.is_some(),
        "the cancelled caller's commit did not finish"
    );
    let tx = db.begin(TenantId(1)).await?;
    tx.rollback().await?;
    let write = db.lanes().write;
    assert_eq!((write.reopens, write.open), (0, 1), "{write:?}");
    Ok(())
}

// ── a transaction lost to a deadlock | #762 ──

/// A raw session holds row 1 and waits for row 2, which a write transaction holds; when the
/// transaction then asks for row 1, Postgres ends the deadlock by rolling it back (`40P01`): the
/// raw session waits out a minute before it looks, so the transaction, at the default second, is
/// always the one chosen. The write lane counts it as a deadlock, never as a lock timeout, and it
/// is retried in a second like one.
#[tokio::test]
async fn a_write_lost_to_a_deadlock_is_counted_and_retried_like_a_lock_wait() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "deadlock", |c| c.scanners = 0).await?;
    let (holder, conn) = tokio_postgres::connect(
        &format!("{} application_name=deadlock_holder", t.owner_url()),
        tokio_postgres::NoTls,
    )
    .await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    holder
        .batch_execute(
            "BEGIN; SET LOCAL deadlock_timeout = '60s';
             SELECT 1 FROM demo_item WHERE tenant_id = 1 AND id = 1 FOR UPDATE",
        )
        .await?;
    let delete = |id: i64| Delete {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        ids: vec![id],
        filter: Cond::True,
    };
    let tx = db.begin(TenantId(1)).await?;
    assert_eq!(tx.delete(&delete(2)).await?, 1);
    let waiting =
        holder.batch_execute("SELECT 1 FROM demo_item WHERE tenant_id = 1 AND id = 2 FOR UPDATE");
    let watched = async {
        let watcher = owner(&t).await?;
        let blocked = until(
            &watcher,
            "SELECT count(*) FROM pg_stat_activity \
             WHERE application_name = $1 AND cardinality(pg_blocking_pids(pid)) > 0",
            "deadlock_holder",
            1,
            Duration::from_secs(30),
        )
        .await?;
        assert!(blocked.is_some(), "the holder waits for row 2");
        let lost = tx.delete(&delete(1)).await.err();
        tx.rollback().await.ok();
        Ok::<_, Box<dyn Error>>(lost)
    };
    let (waited, lost) = tokio::join!(waiting, watched);
    let lost = lost?;
    waited?;
    holder.batch_execute("ROLLBACK").await?;
    assert_eq!(lost.as_ref().and_then(sqlstate), Some("40P01"), "{lost:?}");
    assert_eq!(
        lost.as_ref().and_then(DbError::retry_after),
        Some(Duration::from_secs(1))
    );
    let write = db.lanes().write;
    assert_eq!((write.deadlocks, write.lock_timeouts), (1, 0));
    Ok(())
}

/// A `COMMIT` refused by a lock wait its deferred trigger ran past (`55P03`) is counted with the
/// lane's other lock timeouts: the commit's error passes the lane's count too (#762).
#[tokio::test]
async fn a_commit_refused_by_a_lock_wait_is_counted() -> Result {
    let t = TestDb::new("sql", &schema()).await?;
    let db = pool(&t, "locked_commit", |c| c.scanners = 0).await?;
    let holder = owner(&t).await?;
    holder
        .batch_execute("BEGIN; SELECT 1 FROM demo_item WHERE tenant_id = 1 AND id = 3 FOR UPDATE")
        .await?;
    let tx = db.begin(TenantId(1)).await?;
    tx.insert(&Insert {
        tenant: TenantId(1),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("email"), id("group")],
        computed: Vec::new(),
        rows: vec![vec![text("locked@commit"), None]],
        returning: vec![],
        money: Vec::new(),
    })
    .await?;
    assert_eq!(db.lanes().write.lock_timeouts, 0);
    let e = tx.commit().await.err();
    holder.batch_execute("ROLLBACK").await?;
    assert_eq!(e.as_ref().and_then(sqlstate), Some("55P03"), "{e:?}");
    assert_eq!(db.lanes().write.lock_timeouts, 1);
    Ok(())
}
