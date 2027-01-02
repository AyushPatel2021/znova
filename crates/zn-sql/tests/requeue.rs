//! The requeue's statements against Postgres 18 as `zn_app` (docs/decisions.md 2.3 "Requeue of a dead
//! job", #660): the pick waits on a row another transaction holds and, when that one made it ready,
//! takes the next row in its place; the guarded update raises on another count and changes nothing;
//! and the purge, waiting on a row a requeue makes ready, keeps it (its lock checks the row again).
//! The pages written by place (#1028): a row changed but still due is left to the next purge, and two
//! unpark pages at once share no job.

mod common;

use std::error::Error;
use std::time::Duration;

use common::id;
use zn_sql::admin::Admin;
use zn_sql::ddl::AppRole;
use zn_sql::query::{CmpOp, Col, Cond, Select, TableRef, TenantId, Update, Value};
use zn_sql::queue::{
    RequeueScope, pick_item, picked_of, purge, requeue_item, unpark_item, unparked_of,
};
use zn_sql::{Db, DbError, End, Item, Opening, Tx, Wave};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

const T1: TenantId = TenantId(1);

/// A month, in seconds: the keep period of dead jobs here.
const KEEP: u32 = 30 * 24 * 3600;

/// The queue, its indexes and `zn_guard`, applied as the owner, and three dead `work` jobs of
/// tenant 1 buried two days ago (ids 1 to 3).
async fn queue() -> Result<TestDb> {
    let t = TestDb::new("sqlrequeue", "SELECT 1").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let app = AppRole::new(id(
        &std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned())
    ))?;
    let mut ops = zn_sql::queue::tables(&app)?;
    ops.extend(zn_sql::queue::purge_index()?);
    ops.extend(zn_sql::queue::dead_kind_index()?);
    for op in ops {
        owner.script(&op.unit()).await?;
    }
    for migration in zn_sql::wave::framework_migrations(&app)? {
        for op in &migration.ops {
            owner.script(&op.unit()).await?;
        }
    }
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, run_as_role, max_attempts, attempts, \
             state, finished_at) SELECT 1, 'work', '{}', 'sales:manager', 2, 2, 'dead', \
             now() - interval '2 days' FROM generate_series(1, 3)",
        )
        .await?;
    Ok(t)
}

/// The state of job `id` of tenant 1, `None` when it is gone.
async fn state(db: &Db, id: i64) -> Result<Option<String>> {
    let c = |name: &str| Col {
        alias: common::id("j"),
        column: common::id(name),
    };
    let rows = db
        .select(&Select {
            tenant: T1,
            from: TableRef {
                table: common::id("zn_job"),
                alias: common::id("j"),
            },
            columns: vec![c("state")],
            filter: Cond::Cmp {
                col: c("id"),
                op: CmpOp::Eq,
                value: Value::Int(id),
            },
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    Ok(rows.first().and_then(|r| match r.first() {
        Some(Some(Value::Text(s))) => Some(s.clone()),
        _ => None,
    }))
}

/// Picks `scope` in a new transaction of tenant 1 and keeps it open: the ids it locked.
async fn pick(db: &Db, scope: &RequeueScope, keep: u32, page: u32) -> Result<(Tx, Vec<i64>)> {
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(pick_item(T1, scope, 0, keep, page)));
    let (tx, answers) = db
        .open(T1, Opening::default(), wave)
        .await
        .map_err(|e| e.error)?;
    let ids = picked_of(answers.get(at))?.iter().map(|p| p.id).collect();
    Ok((tx, ids))
}

/// Makes `ids` ready in `tx` and commits.
async fn take(tx: Tx, ids: &[i64]) -> std::result::Result<(), DbError> {
    let mut wave = Wave::new();
    if let Some(update) = requeue_item(T1, ids) {
        wave.push(Item::Fixed(update));
    }
    tx.finish(wave, End::Commit)
        .await
        .map(drop)
        .map_err(|e| e.error)
}

#[tokio::test]
async fn a_pick_waits_on_a_held_row_and_takes_the_next_when_that_one_left_dead() -> Result {
    let t = queue().await?;
    let db = t.db().clone();
    // Another requeue holds job 1.
    let (first, held) = pick(&db, &RequeueScope::Id(1), KEEP, 1).await?;
    assert_eq!(held, [1]);
    let racing = {
        let db = db.clone();
        tokio::spawn(async move {
            let (tx, ids) = pick(&db, &RequeueScope::Kind("work".into()), KEEP, 2).await?;
            tx.rollback().await?;
            Ok::<_, Box<dyn Error + Send + Sync>>(ids)
        })
    };
    // The page reaches the held row and waits on its lock before job 1 leaves dead.
    waiting_on_a_lock(&t).await?;
    take(first, &[1]).await?;
    // Job 1 failed the recheck (no longer dead) and job 3 took its place: the page stays full.
    let ids = racing.await?.map_err(|e| e.to_string())?;
    assert_eq!(ids, [2, 3]);
    Ok(())
}

#[tokio::test]
async fn the_guarded_requeue_raises_on_another_count_and_changes_nothing() -> Result {
    let t = queue().await?;
    let db = t.db();
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script("UPDATE zn_job SET state = 'ready', finished_at = NULL WHERE id = 3")
        .await?;
    // Jobs 1 and 2 are dead, 3 is not: two rows change where three were named.
    let (tx, _) = pick(db, &RequeueScope::Id(1), KEEP, 1).await?;
    let refused = take(tx, &[1, 2, 3]).await;
    assert!(
        matches!(&refused, Err(DbError::Verdict { ids, .. }) if ids == &[2]),
        "{refused:?}"
    );
    for (job, want) in [(1, "dead"), (2, "dead"), (3, "ready")] {
        assert_eq!(state(db, job).await?.as_deref(), Some(want), "job {job}");
    }
    // The count it was given, exactly: committed.
    let (tx, _) = pick(db, &RequeueScope::Id(1), KEEP, 1).await?;
    take(tx, &[1, 2]).await?;
    assert_eq!(state(db, 2).await?.as_deref(), Some("ready"));
    Ok(())
}

#[tokio::test]
async fn the_purge_keeps_a_row_a_requeue_made_ready_while_it_waited() -> Result {
    let t = queue().await?;
    let db = t.db().clone();
    // The requeue holds job 1 (inside its keep period); the purge, keeping dead jobs one day, chose
    // it and waits for it.
    let (requeue, held) = pick(&db, &RequeueScope::Id(1), KEEP, 1).await?;
    assert_eq!(held, [1]);
    let purging = {
        let db = db.clone();
        tokio::spawn(async move {
            let tx = db.begin(T1).await?;
            let deleted = purge(&tx, KEEP, 24 * 3600, 10).await?;
            tx.commit().await?;
            Ok::<_, Box<dyn Error + Send + Sync>>(deleted)
        })
    };
    // The purge has chosen job 1 and waits on its lock before the requeue commits.
    waiting_on_a_lock(&t).await?;
    take(requeue, &[1]).await?;
    // The lock checks the ready row again and drops it: kept. The other two were due and are gone.
    let deleted = purging.await?.map_err(|e| e.to_string())?;
    assert_eq!(deleted, 2);
    assert_eq!(state(&db, 1).await?.as_deref(), Some("ready"));
    assert_eq!(state(&db, 2).await?, None);
    Ok(())
}

/// Returns once a backend of `t`'s database waits on a lock (`pg_stat_activity`), so the race a
/// test sets up has really happened; an error, never a pass, when none does within 500 polls.
async fn waiting_on_a_lock(t: &TestDb) -> Result {
    let (watch, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    for _ in 0..500 {
        let waiting: i64 = watch
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock'",
                &[],
            )
            .await?
            .try_get(0)?;
        if waiting > 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err("no backend waited on a lock".into())
}

// ── pages written by place | #1028 ──

/// A due row another transaction changed while the purge waited is still due, but its new place is
/// later than the purge's snapshot: that page leaves it whole and the next one deletes it.
#[tokio::test]
async fn a_due_row_changed_while_the_purge_waited_goes_with_the_next_page() -> Result {
    let t = queue().await?;
    let db = t.db().clone();
    let writer = db.begin(T1).await?;
    let written = writer
        .update(&Update {
            tenant: T1,
            from: TableRef {
                table: id("zn_job"),
                alias: id("j"),
            },
            columns: vec![id("last_error")],
            computed: Vec::new(),
            rows: vec![(1, vec![Some(Value::Text("seen".into()))])],
            filter: Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    assert_eq!(written, 1);
    let page = async |db: &Db| -> Result<u64> {
        let tx = db.begin(T1).await?;
        let deleted = purge(&tx, KEEP, 24 * 3600, 10).await?;
        tx.commit().await?;
        Ok(deleted)
    };
    let behind_it = async {
        waiting_on_a_lock(&t).await?;
        writer.commit().await?;
        Result::Ok(())
    };
    let (deleted, committed) = tokio::join!(page(&db), behind_it);
    committed?;
    assert_eq!(deleted?, 2);
    assert_eq!(state(&db, 1).await?.as_deref(), Some("dead"));
    assert_eq!(page(&db).await?, 1, "the next page takes it");
    assert_eq!(state(&db, 1).await?, None);
    Ok(())
}

/// One finished job among the ids refuses the whole requeue with the guard's verdict: the dead one
/// stays dead and the finished one is not written.
#[tokio::test]
async fn a_requeue_of_a_job_not_dead_fails_whole() -> Result {
    let t = queue().await?;
    let db = t.db();
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script("UPDATE zn_job SET state = 'done' WHERE id = 2")
        .await?;
    let (tx, held) = pick(db, &RequeueScope::Id(1), KEEP, 1).await?;
    assert_eq!(held, [1]);
    let refused = take(tx, &[1, 2]).await;
    assert!(
        matches!(&refused, Err(DbError::Verdict { ids, .. }) if ids == &[1]),
        "{refused:?}"
    );
    for (job, want) in [(1, "dead"), (2, "done")] {
        assert_eq!(state(db, job).await?.as_deref(), Some(want), "job {job}");
    }
    Ok(())
}

/// One unpark page of at most `page` jobs of tenant 1, as a wave.
fn unpark(page: u32) -> Wave<'static> {
    let mut wave = Wave::new();
    wave.push(Item::Fixed(unpark_item(T1, page)));
    wave
}

/// While one page is open, another takes the parked jobs it did not take and waits for nothing: each
/// job is made ready once.
#[tokio::test]
async fn two_unpark_pages_at_once_share_no_job() -> Result {
    let t = queue().await?;
    let db = t.db();
    let owner = Admin::connect(t.owner_url()).await?;
    for op in zn_sql::queue::parked_states()?
        .into_iter()
        .chain(zn_sql::queue::parked_kind_index()?)
        .chain(zn_sql::queue::parked_index_drop()?)
    {
        owner.script(&op.unit()).await?;
    }
    // Jobs 4 to 13, beside the three dead ones.
    owner
        .script(
            "INSERT INTO zn_job (tenant_id, kind, payload, max_attempts, state) \
             SELECT 1, 'work', '{}', 2, 'parked' FROM generate_series(1, 10)",
        )
        .await?;
    let (first, answers) = db
        .open(T1, Opening::default(), unpark(4))
        .await
        .map_err(|e| e.error)?;
    assert_eq!(unparked_of(answers.get(0))?, 4);
    let answers = db
        .write(T1, Opening::default(), unpark(100), End::Commit)
        .await
        .map_err(|e| e.error)?;
    assert_eq!(
        unparked_of(answers.get(0))?,
        6,
        "the ones the first page left"
    );
    first.commit().await?;
    for job in 4..=13 {
        assert_eq!(state(db, job).await?.as_deref(), Some("ready"), "job {job}");
    }
    for job in 1..=3 {
        assert_eq!(state(db, job).await?.as_deref(), Some("dead"), "job {job}");
    }
    Ok(())
}
