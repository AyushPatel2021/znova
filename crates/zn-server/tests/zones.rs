//! The time zone table (docs/decisions.md 7.1 "Time zone table"): one statement reads every name
//! the server knows, and every lookup until the next quarter hour of UTC is served from it. An
//! unknown name costs nothing, a boundary is read once whatever the number of callers waiting at it,
//! and a failed read is answered as the error, shared by the callers that waited for it, never with
//! the last quarter's offsets.

use std::error::Error;
use std::time::{Duration, SystemTime};

use zn_server::zones::Zones;
use zn_sql::{Db, DbConfig, Limits};
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const ONE: Budget = Budget {
    statements: 1,
    round_trips: 1,
};
const NONE: Budget = Budget {
    statements: 0,
    round_trips: 0,
};

/// A database as `zn_app` on a pool whose reads end after `statement`.
async fn db(statement: Duration) -> Result<(TestDb, Db)> {
    let t = TestDb::new("zones", "SELECT 1").await?;
    let db = Db::connect(&DbConfig {
        point: Limits {
            statement,
            ..Limits::POINT
        },
        ..DbConfig::new(t.app_url())
    })
    .await?;
    Ok((t, db))
}

/// The first instant of the quarter hour after `now`.
fn next_quarter(now: SystemTime) -> SystemTime {
    let secs = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    SystemTime::UNIX_EPOCH + Duration::from_secs((secs / 900 + 1) * 900)
}

#[tokio::test]
async fn one_read_serves_every_name_until_the_quarter_hour() -> Result {
    let (_t, db) = db(zn_sql::db::RANGE_STATEMENT).await?;
    let zones = Zones::new();
    let now = SystemTime::now();
    let (first, sent) = measure(zones.offset_at(&db, "Asia/Tokyo", now)).await;
    assert_eq!(first?, Some(9 * 3600));
    ONE.check("the table read", sent)?;
    let names = [
        "Europe/Paris",
        "America/New_York",
        "Australia/Sydney",
        "Asia/Kolkata",
        "Africa/Nairobi",
        "Asia/Tokyo",
    ];
    let (all, sent) = measure(async {
        let mut all = Vec::new();
        for name in names {
            all.push(zones.offset_at(&db, name, now).await);
        }
        all
    })
    .await;
    NONE.check("names of the table", sent)?;
    assert!(all.iter().all(|o| matches!(o, Ok(Some(_)))), "{all:?}");
    assert_eq!(
        all.iter()
            .filter_map(|o| o.as_ref().ok().copied().flatten())
            .collect::<Vec<_>>()[3..],
        [19_800, 10_800, 32_400]
    );
    // `UTC` and a name too long never need the table.
    let fresh = Zones::new();
    let (answers, sent) = measure(async {
        (
            fresh.offset_at(&db, "UTC", now).await,
            fresh.offset_at(&db, &"x".repeat(65), now).await,
        )
    })
    .await;
    NONE.check("UTC and a long name", sent)?;
    assert_eq!((answers.0?, answers.1?), (Some(0), None));
    Ok(())
}

#[tokio::test]
async fn an_unknown_name_sends_nothing() -> Result {
    let (_t, db) = db(zn_sql::db::RANGE_STATEMENT).await?;
    let zones = Zones::new();
    let now = SystemTime::now();
    zones.offset_at(&db, "UTC", now).await?;
    zones.offset_at(&db, "Europe/Paris", now).await?;
    let (answers, sent) = measure(async {
        let mut all = Vec::new();
        for name in [
            "Nowhere/Atlantis",
            "XYZ+3",
            "CET1",
            "asia/tokyo",
            "Asia/Tokyo ",
        ] {
            all.push(zones.offset_at(&db, name, now).await);
        }
        all
    })
    .await;
    NONE.check("unknown names", sent)?;
    assert!(answers.iter().all(|a| matches!(a, Ok(None))), "{answers:?}");
    assert_eq!(
        zones.known(&db, Some("Nowhere/Atlantis")).await?,
        zn_auth::UTC
    );
    Ok(())
}

#[tokio::test]
async fn a_quarter_hour_boundary_is_read_once_by_many_callers() -> Result {
    let (_t, db) = db(zn_sql::db::RANGE_STATEMENT).await?;
    let zones = Zones::new();
    let now = SystemTime::now();
    zones.offset_at(&db, "Asia/Tokyo", now).await?;
    let later = next_quarter(now);
    let names = [
        "Asia/Tokyo",
        "Europe/Paris",
        "Nowhere/Atlantis",
        "Asia/Kolkata",
    ];
    let (answers, sent) = measure(futures_join(&zones, &db, &names, later, 32)).await;
    ONE.check("32 callers at the boundary", sent)?;
    assert_eq!(answers.len(), 32);
    for (i, a) in answers.iter().enumerate() {
        let got = a.as_ref().map_err(ToString::to_string).copied();
        match names[i % names.len()] {
            "Asia/Tokyo" => assert_eq!(got, Ok(Some(32_400)), "{i}"),
            "Asia/Kolkata" => assert_eq!(got, Ok(Some(19_800)), "{i}"),
            "Nowhere/Atlantis" => assert_eq!(got, Ok(None), "{i}"),
            _ => assert!(matches!(got, Ok(Some(_))), "{i}: {got:?}"),
        }
    }
    // The new quarter's table serves the rest of it.
    let (_, sent) =
        measure(zones.offset_at(&db, "Europe/Paris", later + Duration::from_secs(899))).await;
    NONE.check("later in the quarter", sent)?;
    Ok(())
}

#[tokio::test]
async fn a_failed_read_is_the_error_of_every_caller_waiting_for_it() -> Result {
    let (_t, db) = db(zn_sql::db::RANGE_STATEMENT).await?;
    // A database where `zn_app` may not read the zone list: the read is sent and refused (42501).
    let (denied_db, denied) = self::db(zn_sql::db::RANGE_STATEMENT).await?;
    zn_sql::admin::Admin::connect(denied_db.owner_url())
        .await?
        .script("REVOKE SELECT ON pg_catalog.pg_timezone_names FROM PUBLIC")
        .await?;
    let zones = Zones::new();
    let now = SystemTime::now();
    zones.offset_at(&db, "Asia/Tokyo", now).await?;
    let later = next_quarter(now);
    // 16 callers at the boundary on a failing read: one statement, one error for all of them, and
    // never last quarter's offset.
    let (answers, sent) = measure(futures_join(&zones, &denied, &["Asia/Tokyo"], later, 16)).await;
    ONE.check("one failed read", sent)?;
    assert_eq!(answers.len(), 16);
    for a in &answers {
        let Err(e) = a else {
            panic!("a failed read answered {a:?}");
        };
        assert!(
            matches!(e, zn_sql::DbError::Query { sqlstate: Some(s), .. } if s == "42501"),
            "{e:?}"
        );
    }
    // The next caller tries again: on a healthy pool it reads the table and is answered.
    let (again, sent) = measure(zones.offset_at(&db, "Asia/Tokyo", later)).await;
    ONE.check("the read after a failure", sent)?;
    assert_eq!(again?, Some(32_400));
    Ok(())
}

/// `count` lookups at `now`, the names taken in turn, run together on this task.
async fn futures_join(
    zones: &Zones,
    db: &Db,
    names: &[&str],
    now: SystemTime,
    count: usize,
) -> Vec<std::result::Result<Option<i32>, zn_sql::DbError>> {
    let calls = (0..count).map(|i| zones.offset_at(db, names[i % names.len()], now));
    join_all(calls).await
}

/// Polls every future on this task until all are done, answers in order (no runtime spawn, so the
/// statement meter of this task counts every one).
async fn join_all<F: std::future::Future>(futures: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    let mut pending: Vec<std::pin::Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
    let mut done: Vec<Option<F::Output>> = pending.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut all = true;
        for (slot, f) in done.iter_mut().zip(pending.iter_mut()) {
            if slot.is_none() {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => *slot = Some(v),
                    std::task::Poll::Pending => all = false,
                }
            }
        }
        if all {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    done.into_iter().flatten().collect()
}

#[tokio::test]
async fn the_offsets_are_those_of_the_quarter_bound_at_a_real_change() -> Result {
    // Berlin moved from +01:00 to +02:00 at 2024-03-31 01:00 UTC: the quarter before answers the
    // old offset, the quarter of the change the new one, whatever the database's own clock says.
    let (_t, db) = db(zn_sql::db::RANGE_STATEMENT).await?;
    let zones = Zones::new();
    let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
    let (before, sent) = measure(zones.offset_at(&db, "Europe/Berlin", at(1_711_846_799))).await;
    ONE.check("the quarter before the change", sent)?;
    assert_eq!(before?, Some(3600));
    let (after, sent) = measure(zones.offset_at(&db, "Europe/Berlin", at(1_711_846_800))).await;
    ONE.check("the quarter of the change", sent)?;
    assert_eq!(after?, Some(7200));
    assert_eq!(
        zones
            .offset_at(&db, "America/New_York", at(1_711_847_699))
            .await?,
        Some(-4 * 3600)
    );
    Ok(())
}

#[tokio::test]
async fn a_newer_table_is_never_replaced_by_an_older_caller() -> Result {
    let (_t, db) = db(zn_sql::db::RANGE_STATEMENT).await?;
    let zones = Zones::new();
    let now = SystemTime::now();
    let later = next_quarter(now);
    let (_, sent) = measure(zones.offset_at(&db, "Asia/Tokyo", later)).await;
    ONE.check("the newer quarter", sent)?;
    // A caller whose instant was taken before the boundary is answered from the newer table, and
    // the newer table stays: the next caller of the newer quarter sends nothing.
    let (older, sent) = measure(zones.offset_at(&db, "Asia/Tokyo", now)).await;
    NONE.check("an older caller", sent)?;
    assert_eq!(older?, Some(32_400));
    let (_, sent) = measure(zones.offset_at(&db, "Europe/Paris", later)).await;
    NONE.check("the newer quarter again", sent)?;
    Ok(())
}

#[tokio::test]
async fn a_cancelled_reader_leaves_the_next_caller_to_read() -> Result {
    use std::future::Future;
    use std::task::{Context, Waker};
    let (_t, db) = db(zn_sql::db::RANGE_STATEMENT).await?;
    let zones = Zones::new();
    let now = SystemTime::now();
    let mut cx = Context::from_waker(Waker::noop());
    // The holder takes the single-flight lock and sends its read; a waiter queues behind it.
    let mut holder = Box::pin(zones.offset_at(&db, "Asia/Tokyo", now));
    assert!(
        holder.as_mut().poll(&mut cx).is_pending(),
        "the holder is reading"
    );
    let mut waiter = Box::pin(zones.offset_at(&db, "Europe/Paris", now));
    assert!(
        waiter.as_mut().poll(&mut cx).is_pending(),
        "the waiter waits"
    );
    // The holder is cancelled mid-read (its request timed out or its client left).
    drop(holder);
    // The waiter takes the lock, finds no table and no shared error, and reads it itself.
    let (got, sent) = measure(tokio::time::timeout(Duration::from_secs(10), waiter)).await;
    ONE.check("the waiter's own read", sent)?;
    assert!(matches!(got?, Ok(Some(_))));
    let (tokyo, sent) = measure(zones.offset_at(&db, "Asia/Tokyo", now)).await;
    NONE.check("after it", sent)?;
    assert_eq!(tokyo?, Some(32_400));
    Ok(())
}

#[tokio::test]
async fn warming_reads_the_table_once_and_the_next_lookup_sends_nothing() -> Result {
    let (_t, db) = db(zn_sql::db::RANGE_STATEMENT).await?;
    let zones = Zones::new();
    let (names, sent) = measure(zones.warm(&db)).await;
    ONE.check("the warm-up", sent)?;
    assert!(names? > 500);
    let (tokyo, sent) = measure(zones.offset(&db, "Asia/Tokyo")).await;
    NONE.check("a lookup after the warm-up", sent)?;
    assert_eq!(tokyo?, Some(32_400));
    Ok(())
}
