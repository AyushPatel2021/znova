//! Write transactions and the connection set: insert, update, delete, failure handling, leasing and
//! reconnecting.
mod common;

use std::error::Error;

use common::{col, firsts, id, items, setup, table, text};
use zn_sql::admin::Admin;
use zn_sql::query::{CmpOp, Cond, Delete, Insert, RowLock, TenantId, Update, Value};
use zn_sql::{Db, DbConfig, DbError};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn insert(tenant: i64, emails: &[&str]) -> Insert {
    Insert {
        tenant: TenantId(tenant),
        table: id("demo_item"),
        alias: id("demo_item"),
        columns: vec![id("email"), id("group")],
        computed: Vec::new(),
        rows: emails.iter().map(|e| vec![text(e), None]).collect(),
        returning: vec![id("id"), id("email")],
        money: Vec::new(),
    }
}

fn ids_of(rows: &[Vec<Option<Value>>]) -> Vec<i64> {
    rows.iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect()
}

async fn emails(db: &Db, tenant: i64) -> Result<Vec<Option<Value>>> {
    Ok(firsts(
        db.select(&items(tenant, &["email"], Cond::True)).await?,
    ))
}

#[tokio::test]
async fn insert_update_delete_in_one_transaction() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(3)).await?;
    assert_eq!(tx.tenant(), TenantId(3));
    let rows = tx.insert(&insert(3, &["a@c", "b@c", "c@c"])).await?;
    assert_eq!(
        rows.iter().map(|r| r[1].clone()).collect::<Vec<_>>(),
        vec![text("a@c"), text("b@c"), text("c@c")]
    );
    let ids = ids_of(&rows);
    // The transaction sees its own writes; other connections do not yet.
    assert_eq!(
        firsts(tx.select(&items(3, &["email"], Cond::True)).await?).len(),
        3
    );
    assert_eq!(emails(t.db(), 3).await?.len(), 0);
    let changed = tx
        .update(&Update {
            tenant: TenantId(3),
            from: table("demo_item", "l"),
            columns: vec![id("name"), id("amount")],
            computed: Vec::new(),
            rows: vec![
                (
                    ids[0],
                    vec![text("first"), Some(Value::Decimal("1.5".into()))],
                ),
                (ids[1], vec![None, None]),
            ],
            filter: Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    assert_eq!(changed, 2);
    // The filter is an access rule: rows outside it are not touched and not counted.
    let guarded = tx
        .update(&Update {
            tenant: TenantId(3),
            from: table("demo_item", "l"),
            columns: vec![id("name")],
            computed: Vec::new(),
            rows: vec![(ids[0], vec![text("x")]), (ids[2], vec![text("y")])],
            filter: Cond::Cmp {
                col: col("l", "name"),
                op: CmpOp::Eq,
                value: Value::Text("first".into()),
            },
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    assert_eq!(guarded, 1);
    let deleted = tx
        .delete(&Delete {
            tenant: TenantId(3),
            from: table("demo_item", "l"),
            ids: vec![ids[1], ids[2], 999_999],
            filter: Cond::True,
        })
        .await?;
    assert_eq!(deleted, 2);
    tx.commit().await?;
    let rows = t
        .db()
        .select(&items(3, &["name", "amount"], Cond::True))
        .await?;
    assert_eq!(
        rows,
        vec![vec![text("x"), Some(Value::Decimal("1.5000".into()))]]
    );
    Ok(())
}

#[tokio::test]
async fn other_tenants_rows_are_out_of_reach() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    // Ids 4 and 5 belong to tenant 2.
    let upd = Update {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        columns: vec![id("name")],
        computed: Vec::new(),
        rows: vec![(4, vec![text("stolen")])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    };
    assert_eq!(tx.update(&upd).await?, 0);
    let del = Delete {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        ids: vec![4, 5],
        filter: Cond::True,
    };
    assert_eq!(tx.delete(&del).await?, 0);
    assert!(matches!(
        tx.update(&Update {
            tenant: TenantId(2),
            ..upd
        })
        .await,
        Err(DbError::TenantMismatch {
            transaction: 1,
            statement: 2
        })
    ));
    // A reference to another tenant's group cannot be stored: the foreign key is composite.
    let mut cross = insert(1, &["x@a"]);
    cross.rows[0][1] = Some(Value::Int(3));
    let err = tx.insert(&cross).await.err();
    assert_eq!(err.as_ref().and_then(DbError::sqlstate), Some("23503"));
    tx.rollback().await?;
    assert_eq!(
        firsts(t.db().select(&items(2, &["name"], Cond::True)).await?),
        vec![text("cyd"), text("dee")]
    );
    Ok(())
}

#[tokio::test]
async fn a_cancelled_statement_fails_the_commit() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    tx.insert(&insert(1, &["kept@a"])).await?;
    // Poll the duplicate insert once (that sends it), then drop it, as a cancelled request would.
    let duplicate = insert(1, &["ada@a"]);
    tokio::select! {
        biased;
        _ = tx.insert(&duplicate) => return Err("the insert finished in one poll".into()),
        () = std::future::ready(()) => {}
    }
    // The server ran it and aborted the transaction; commit must not report success.
    let commit = tx.commit().await.err();
    assert_eq!(commit.as_ref().and_then(DbError::sqlstate), Some("25P02"));
    assert_eq!(emails(t.db(), 1).await?.len(), 3);
    t.db().check_no_session_tenant().await?;
    Ok(())
}

#[tokio::test]
async fn a_failed_statement_fails_the_commit() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    tx.insert(&insert(1, &["new@a"])).await?;
    let dup = tx.insert(&insert(1, &["ada@a"])).await.err();
    assert_eq!(dup.as_ref().and_then(DbError::sqlstate), Some("23505"));
    assert!(
        matches!(&dup, Some(DbError::Query { constraint: Some(c), .. }) if c.contains("email")),
        "{dup:?}"
    );
    let next = tx.select(&items(1, &["email"], Cond::True)).await.err();
    assert_eq!(next.as_ref().and_then(DbError::sqlstate), Some("25P02"));
    let commit = tx.commit().await.err();
    assert_eq!(commit.as_ref().and_then(DbError::sqlstate), Some("25P02"));
    assert_eq!(emails(t.db(), 1).await?.len(), 3);
    // Render errors are reported before anything is sent and do not abort the transaction.
    let tx = t.db().begin(TenantId(1)).await?;
    let empty = tx.insert(&insert(1, &[])).await.err();
    assert_eq!(empty.map(|e| e.code()), Some("ZN-S302"));
    tx.insert(&insert(1, &["kept@a"])).await?;
    tx.commit().await?;
    assert_eq!(emails(t.db(), 1).await?.len(), 4);
    Ok(())
}

#[tokio::test]
async fn rollback_and_drop_both_discard() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(5)).await?;
    tx.insert(&insert(5, &["r@e"])).await?;
    tx.rollback().await?;
    let tx = t.db().begin(TenantId(5)).await?;
    tx.insert(&insert(5, &["d@e"])).await?;
    drop(tx);
    assert_eq!(emails(t.db(), 5).await?.len(), 0);
    // The dropped transaction's slot opens a new connection on the next lease.
    for _ in 0..3 {
        let tx = t.db().begin(TenantId(5)).await?;
        tx.insert(&insert(5, &["k@e"])).await?;
        tx.rollback().await?;
    }
    t.db().check_no_session_tenant().await?;
    Ok(())
}

#[tokio::test]
async fn a_lane_without_connections_is_refused_not_widened() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    for (readers, writers) in [(0, 4), (2, 0)] {
        let mut config = DbConfig::new(t.app_url());
        config.readers = readers;
        config.writers = writers;
        let refused = Db::connect(&config).await.err().map(|e| e.code());
        assert_eq!(
            refused,
            Some("ZN-S326"),
            "{readers} readers, {writers} writers"
        );
    }
    let mut one = DbConfig::new(t.app_url());
    one.readers = 1;
    one.writers = 1;
    let db = Db::connect(&one).await?;
    let tx = db.begin(TenantId(1)).await?;
    tx.insert(&insert(1, &["one@a"])).await?;
    tx.commit().await?;
    assert_eq!(emails(&db, 1).await?.len(), 4);
    Ok(())
}

#[tokio::test]
async fn writers_are_leased_one_transaction_at_a_time() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let mut config = DbConfig::new(t.app_url());
    config.writers = 1;
    let db = Db::connect(&config).await?;
    let first = db.begin(TenantId(6)).await?;
    let waiting = tokio::spawn({
        let db = db.clone();
        async move { db.begin(TenantId(7)).await.map(|tx| tx.tenant()) }
    });
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(!waiting.is_finished());
    first.commit().await?;
    assert_eq!(waiting.await??, TenantId(7));
    Ok(())
}

#[tokio::test]
async fn lost_connections_are_reopened() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let mut config = DbConfig::new(t.app_url());
    config.readers = 1;
    config.writers = 1;
    let db = Db::connect(&config).await?;
    assert_eq!(emails(&db, 2).await?.len(), 2);
    let owner = Admin::connect(t.owner_url()).await?;
    let kill = "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity WHERE usename = 'zn_app' AND datname = current_database()";
    owner.script(kill).await?;
    // Let the client notice the closed sockets.
    tokio::task::yield_now().await;
    assert_eq!(emails(&db, 2).await?.len(), 2);
    let tx = db.begin(TenantId(2)).await?;
    tx.insert(&insert(2, &["back@b"])).await?;
    tx.commit().await?;
    assert_eq!(emails(&db, 2).await?.len(), 3);
    // A bad address is reported with its code.
    let bad = Db::connect(&DbConfig::new(
        "host=127.0.0.1 port=1 user=zn_app connect_timeout=2",
    ))
    .await
    .err();
    assert_eq!(bad.map(|e| e.code()), Some("ZN-S320"));
    Ok(())
}

#[tokio::test]
async fn idle_writers_never_exceed_the_configured_count() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let mut config = DbConfig::new(format!("{} application_name=capcheck", t.app_url()));
    config.readers = 1;
    config.writers = 1;
    config.scanners = 0;
    let db = Db::connect(&config).await?;
    // The check holds the idle writer while the lease finds none and opens an extra connection.
    let (checked, tx) = tokio::join!(db.check_no_session_tenant(), db.begin(TenantId(1)));
    checked?;
    tx?.commit().await?;
    assert_eq!(
        open_connections(&t, "capcheck").await?,
        2,
        "one reader, one idle writer"
    );
    db.select(&items(1, &["email"], Cond::True)).await?;
    db.begin(TenantId(1)).await?.commit().await?;
    Ok(())
}

/// Sessions with `application_name`, polled until closed ones have left the server.
async fn open_connections(t: &TestDb, application: &str) -> Result<i64> {
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE application_name = $1";
    let mut count = -1;
    for _ in 0..500 {
        count = owner.query_one(sql, &[&application]).await?.try_get(0)?;
        if count <= 2 {
            break;
        }
    }
    Ok(count)
}

/// An insert with `returning` matches each returned row to its inserted row by number, never by the
/// order Postgres returns them in: a large batch with defaults, generated columns, a reference and a
/// column NULL in some rows comes back in insert order, and its errors keep their SQLSTATE and
/// constraint.
#[tokio::test]
async fn returned_rows_are_matched_to_their_inserted_rows() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let emails: Vec<String> = (0..600).rev().map(|n| format!("{n:03}@r")).collect();
    let rows: Vec<Vec<Option<Value>>> = emails
        .iter()
        .enumerate()
        .map(|(n, e)| {
            let amount = (n % 3 == 0).then(|| Value::Decimal(format!("{n}.25")));
            vec![text(e), amount, Some(Value::Int(1 + i64::from(n % 2 == 0)))]
        })
        .collect();
    let returned = tx
        .insert(&Insert {
            tenant: TenantId(1),
            table: id("demo_item"),
            alias: id("demo_item"),
            columns: vec![id("email"), id("amount"), id("group")],
            computed: Vec::new(),
            rows,
            returning: vec![id("email"), id("amount_text"), id("group"), id("id")],
            money: Vec::new(),
        })
        .await?;
    assert_eq!(returned.len(), emails.len());
    for (n, (row, email)) in returned.iter().zip(&emails).enumerate() {
        let amount = (n % 3 == 0).then(|| Value::Text(format!("{n}.2500")));
        let group = Some(Value::Int(1 + i64::from(n % 2 == 0)));
        assert_eq!(row[..3], [text(email), amount, group], "row {n}");
    }
    let dup = tx.insert(&insert(1, &["fresh@r", "ada@a"])).await.err();
    assert_eq!(dup.as_ref().and_then(DbError::sqlstate), Some("23505"));
    assert!(
        matches!(&dup, Some(DbError::Query { constraint: Some(c), .. })
            if c == "demo_item_tenant_id_email_key"),
        "{dup:?}"
    );
    // A reference to no row and a failed check, in batches and alone, keep theirs too.
    Admin::connect(t.owner_url())
        .await?
        .script("ALTER TABLE demo_item ADD CONSTRAINT demo_item_small_check CHECK (small >= 0)")
        .await?;
    let refused = [
        (
            "group",
            Value::Int(999_999),
            "23503",
            "demo_item_tenant_id_group_fkey",
        ),
        ("small", Value::Int(-1), "23514", "demo_item_small_check"),
    ];
    for (column, bad, sqlstate, constraint) in refused {
        for count in [1, 3] {
            let mut rows: Vec<Vec<Option<Value>>> = (0..count)
                .map(|n| vec![text(&format!("{column}{count}-{n}@r")), None])
                .collect();
            if let Some(last) = rows.last_mut() {
                last[1] = Some(bad.clone());
            }
            let tx = t.db().begin(TenantId(1)).await?;
            let e = tx
                .insert(&Insert {
                    tenant: TenantId(1),
                    table: id("demo_item"),
                    alias: id("demo_item"),
                    columns: vec![id("email"), id(column)],
                    computed: Vec::new(),
                    rows,
                    returning: vec![id("id")],
                    money: Vec::new(),
                })
                .await
                .err();
            assert_eq!(
                e.as_ref().and_then(DbError::sqlstate),
                Some(sqlstate),
                "{e:?}"
            );
            assert!(
                matches!(&e, Some(DbError::Query { constraint: Some(c), .. }) if c == constraint),
                "{count} rows: {e:?}"
            );
        }
    }
    Ok(())
}

/// A locking read that never waits: a row another transaction holds is left out at once, the rows it
/// returns stay locked, a row of its own transaction is never skipped, and the pool reports its lock
/// cap (docs/decisions.md 2.3 "Writes in runs").
#[tokio::test]
async fn a_locking_read_that_skips_rows_held_elsewhere_never_waits() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let made = t.db().begin(TenantId(5)).await?;
    let ids = ids_of(&made.insert(&insert(5, &["a@s", "b@s", "c@s"])).await?);
    made.commit().await?;
    let [first, held, last] = ids[..] else {
        return Err(format!("three rows: {ids:?}").into());
    };
    let mut config = DbConfig::requests(t.app_url());
    config.lock_cap = 4;
    let other = Db::connect(&config).await?;
    assert_eq!(
        t.db().begin(TenantId(5)).await?.lock_cap(),
        zn_sql::db::LOCK_CAP
    );
    let in_ids = Cond::In {
        col: col("l", "id"),
        values: ids.iter().map(|i| Value::Int(*i)).collect(),
        negated: false,
    };
    // Another transaction holds `held`.
    let holder = other.begin(TenantId(5)).await?;
    assert_eq!(holder.lock_cap(), 4);
    let held_only = Cond::In {
        col: col("l", "id"),
        values: vec![Value::Int(held)],
        negated: false,
    };
    assert_eq!(
        firsts(
            holder
                .select_for_update(&items(5, &["id"], held_only), RowLock::Update)
                .await?
        )
        .len(),
        1
    );
    // Waiting would end in the lane's lock timeout (`55P03`), since the holder keeps its lock.
    let tx = t.db().begin(TenantId(5)).await?;
    let got = tx
        .select_for_update_skip_locked(&items(5, &["id"], in_ids.clone()))
        .await?;
    assert_eq!(
        firsts(got),
        vec![Some(Value::Int(first)), Some(Value::Int(last))]
    );
    // Its own locks never take a row out, and what it returned stays locked for the others.
    assert_eq!(
        firsts(
            tx.select_for_update_skip_locked(&items(5, &["id"], in_ids.clone()))
                .await?
        )
        .len(),
        2
    );
    let third = other.begin(TenantId(5)).await?;
    assert_eq!(
        firsts(
            third
                .select_for_update_skip_locked(&items(5, &["id"], in_ids))
                .await?
        ),
        Vec::<Option<Value>>::new(),
        "both of the others hold all three rows"
    );
    third.rollback().await?;
    tx.rollback().await?;
    holder.rollback().await?;
    Ok(())
}

/// A savepoint and a locking read go out together (two statements, one round trip); rolling back
/// to the savepoint gives back every row lock the read took and keeps the locks the transaction
/// took before it, and the transaction goes on (docs/decisions.md 2.3 "Writes in runs").
#[tokio::test]
async fn rolling_back_to_a_savepoint_gives_back_the_reads_locks_only() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let made = t.db().begin(TenantId(5)).await?;
    let ids = ids_of(&made.insert(&insert(5, &["a@s", "b@s", "c@s"])).await?);
    made.commit().await?;
    let [before, read, free] = ids[..] else {
        return Err(format!("three rows: {ids:?}").into());
    };
    let only = |i: i64| Cond::In {
        col: col("l", "id"),
        values: vec![Value::Int(i)],
        negated: false,
    };
    let name = id("zn_run");
    let tx = t.db().begin(TenantId(5)).await?;
    // Locked before the savepoint.
    assert_eq!(
        firsts(
            tx.select_for_update(&items(5, &["id"], only(before)), RowLock::NoKeyUpdate)
                .await?
        )
        .len(),
        1
    );
    let both = Cond::In {
        col: col("l", "id"),
        values: vec![Value::Int(before), Value::Int(read)],
        negated: false,
    };
    let (got, sent) = zn_testkit::measure(tx.savepoint_then_select_skip_locked(
        &name,
        &items(5, &["id"], both),
        RowLock::NoKeyUpdate,
    ))
    .await;
    assert_eq!(
        firsts(got?.ok_or("a savepoint is left")?).len(),
        2,
        "its own lock never skips a row"
    );
    assert_eq!((sent.statements, sent.round_trips), (2, 1), "{sent:?}");
    // Another transaction, probing without waiting, finds each row held or free.
    let other = t.db().begin(TenantId(5)).await?;
    let free_now = async |i: i64| -> Result<bool> {
        Ok(!firsts(
            other
                .select_for_update_skip_locked(&items(5, &["id"], only(i)))
                .await?,
        )
        .is_empty())
    };
    assert!(!free_now(read).await?, "held by the read");
    tx.rollback_to_savepoint(&name).await?;
    assert!(free_now(read).await?, "given back");
    assert!(
        !free_now(before).await?,
        "locked before the savepoint, kept"
    );
    assert!(free_now(free).await?);
    other.rollback().await?;
    // The transaction goes on after the rollback, and a name used again is a new savepoint.
    let again = tx
        .savepoint_then_select_skip_locked(&name, &items(5, &["id"], only(free)), RowLock::Update)
        .await?
        .ok_or("a savepoint is left")?;
    assert_eq!(firsts(again).len(), 1);
    tx.rollback_to_savepoint(&name).await?;
    assert_eq!(
        tx.update(&Update {
            tenant: TenantId(5),
            from: table("demo_item", "l"),
            columns: vec![id("email")],
            computed: Vec::new(),
            rows: vec![(free, vec![text("z@s")])],
            filter: Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?,
        1
    );
    tx.commit().await?;
    // An unknown savepoint fails and aborts the transaction.
    let tx = t.db().begin(TenantId(5)).await?;
    assert!(tx.rollback_to_savepoint(&id("zn_none")).await.is_err());
    assert!(tx.select(&items(5, &["id"], Cond::True)).await.is_err());
    tx.rollback().await?;
    Ok(())
}

/// `SELECT id FROM demo_group AS g WHERE id = ANY(ids) ORDER BY id`.
fn groups(tenant: i64, ids: &[i64]) -> zn_sql::query::Select {
    zn_sql::query::Select {
        tenant: TenantId(tenant),
        from: table("demo_group", "g"),
        columns: vec![col("g", "id")],
        filter: Cond::In {
            col: col("g", "id"),
            values: ids.iter().copied().map(Value::Int).collect(),
            negated: false,
        },
        order: vec![zn_sql::query::OrderBy {
            col: col("g", "id"),
            dir: zn_sql::query::Dir::Asc,
            nulls_first: false,
        }],
        limit: None,
        offset: None,
    }
}

/// A read that never waits, in the lock mode of the write that follows (docs/decisions.md 2.3
/// "Writes in runs", "Locks"): a row a concurrent insert holds `FOR KEY SHARE` (the foreign key
/// check of an item in its group) is locked `FOR NO KEY UPDATE`, which an update needs and which
/// does not conflict, and skipped `FOR UPDATE`, which a delete needs and which would wait for it.
#[tokio::test]
async fn a_read_for_a_delete_skips_a_row_a_concurrent_insert_points_at() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let inserting = t.db().begin(TenantId(1)).await?;
    let mut child = insert(1, &["kid@a"]);
    child.rows = vec![vec![text("kid@a"), Some(Value::Int(1))]];
    assert_eq!(ids_of(&inserting.insert(&child).await?).len(), 1);
    let name = id("zn_run");
    for (lock, seen) in [
        (RowLock::NoKeyUpdate, vec![1, 2]),
        (RowLock::Update, vec![2]),
    ] {
        let tx = t.db().begin(TenantId(1)).await?;
        let (got, sent) = zn_testkit::measure(tx.savepoint_then_select_skip_locked(
            &name,
            &groups(1, &[1, 2]),
            lock,
        ))
        .await;
        let got = firsts(got?.ok_or("a savepoint is left")?);
        let want: Vec<Option<Value>> = seen.into_iter().map(|i| Some(Value::Int(i))).collect();
        assert_eq!(got, want, "{lock:?}");
        assert_eq!((sent.statements, sent.round_trips), (2, 1), "{sent:?}");
        tx.rollback().await?;
    }
    inserting.rollback().await?;
    Ok(())
}

/// A transaction sets at most [`zn_sql::db::SAVEPOINTS`] savepoints: the next locking read sends
/// nothing and answers `None`, also after rollbacks to the savepoints; a new transaction starts
/// again from none. The rollback sent with a plain read is one round trip, gives back the read's
/// locks and sees what the transaction did before the savepoint.
#[tokio::test]
async fn a_transaction_sets_at_most_its_savepoints() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let name = id("zn_run");
    let tx = t.db().begin(TenantId(1)).await?;
    let mine = ids_of(&tx.insert(&insert(1, &["new@a"])).await?);
    let all = items(1, &["id"], Cond::True);
    for n in 0..zn_sql::db::SAVEPOINTS {
        let got = tx
            .savepoint_then_select_skip_locked(&name, &all, RowLock::Update)
            .await?
            .ok_or(format!("savepoint {n} refused"))?;
        assert_eq!(got.len(), 4, "savepoint {n}");
        let (back, sent) =
            zn_testkit::measure(tx.rollback_to_savepoint_then_select(&name, &all)).await;
        assert_eq!(firsts(back?).len(), 4, "the insert before it stays");
        assert_eq!((sent.statements, sent.round_trips), (2, 1), "{sent:?}");
    }
    let (past, sent) = zn_testkit::measure(tx.savepoint_then_select_skip_locked(
        &name,
        &all,
        RowLock::NoKeyUpdate,
    ))
    .await;
    assert!(past?.is_none(), "past the savepoints");
    assert_eq!((sent.statements, sent.round_trips), (0, 0), "{sent:?}");
    // The read's locks went back with each rollback: another transaction takes every row at once.
    let other = t.db().begin(TenantId(1)).await?;
    assert_eq!(
        firsts(other.select_for_update_skip_locked(&all).await?).len(),
        3,
        "the three committed rows are free"
    );
    other.rollback().await?;
    tx.commit().await?;
    let fresh = t.db().begin(TenantId(1)).await?;
    assert!(
        fresh
            .savepoint_then_select_skip_locked(&name, &all, RowLock::Update)
            .await?
            .is_some(),
        "a new transaction"
    );
    fresh.rollback().await?;
    assert_eq!(mine.len(), 1);
    // A rollback to an unknown savepoint fails with its read, and aborts the transaction.
    let tx = t.db().begin(TenantId(1)).await?;
    assert!(
        tx.rollback_to_savepoint_then_select(&id("zn_none"), &all)
            .await
            .is_err()
    );
    assert!(tx.select(&all).await.is_err());
    tx.rollback().await?;
    Ok(())
}

// ── An update's old values and the version guard (docs/decisions.md 3.1, build step 1) ──

/// [`setup`] with a `version` column, as every model table has one.
fn versioned() -> String {
    setup() + "ALTER TABLE demo_item ADD COLUMN version int8 NOT NULL DEFAULT 1;"
}

/// `(l.id, l.version)` is one of `pairs`.
fn at_versions(pairs: &[(i64, i64)]) -> Cond {
    Cond::RowIn {
        cols: vec![col("l", "id"), col("l", "version")],
        rows: pairs
            .iter()
            .map(|(i, v)| vec![Value::Int(*i), Value::Int(*v)])
            .collect(),
    }
}

/// Renames `rows` (id, new name) and moves each to version 2, inside `filter`, returning `old`.
fn rename_to_v2(rows: &[(i64, &str)], filter: Cond, old: &[&str]) -> Update {
    Update {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        columns: vec![id("name"), id("version")],
        computed: Vec::new(),
        rows: rows
            .iter()
            .map(|(i, n)| (*i, vec![text(n), Some(Value::Int(2))]))
            .collect(),
        filter,
        old: old.iter().map(|c| id(c)).collect(),
        money: Vec::new(),
    }
}

#[tokio::test]
async fn a_guarded_update_returns_what_it_overwrote_by_id_in_one_statement() -> Result {
    let t = TestDb::new("sql", &versioned()).await?;
    // Tenant 1 holds ada (1), bob (2) and an unnamed row (3); bob was written meanwhile (version 3).
    let tx = t.db().begin(TenantId(1)).await?;
    tx.update(&Update {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        columns: vec![id("version")],
        computed: Vec::new(),
        rows: vec![(2, vec![Some(Value::Int(3))])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    // Read at version 1 each; row 4 belongs to tenant 2. Rows given out of id order.
    let q = rename_to_v2(
        &[(3, "C"), (1, "A"), (2, "B"), (4, "D")],
        at_versions(&[(1, 1), (2, 1), (3, 1), (4, 1)]),
        &["name", "version", "email"],
    );
    let tx = t.db().begin(TenantId(1)).await?;
    let (old, sent) = zn_testkit::measure(tx.update_old(&q)).await;
    let old = old?;
    zn_testkit::Budget {
        statements: 1,
        round_trips: 1,
    }
    .check(
        "an update guarded by versions, returning its old values",
        sent,
    )?;
    // By id, each row as it was: bob's version moved, so the guard left him out; tenant 2's row
    // is out of reach.
    assert_eq!(
        old,
        vec![
            vec![
                Some(Value::Int(1)),
                text("ada"),
                Some(Value::Int(1)),
                text("ada@a")
            ],
            vec![
                Some(Value::Int(3)),
                None,
                Some(Value::Int(1)),
                text("nil@a")
            ],
        ]
    );
    tx.commit().await?;
    let now = t
        .db()
        .select(&items(1, &["name", "version"], Cond::True))
        .await?;
    assert_eq!(
        now,
        vec![
            vec![text("A"), Some(Value::Int(2))],
            vec![text("bob"), Some(Value::Int(3))],
            vec![text("C"), Some(Value::Int(2))],
        ]
    );
    // The guard on a locking read finds only the rows still at the version given.
    let tx = t.db().begin(TenantId(1)).await?;
    let held = tx
        .select(&items(1, &["id"], at_versions(&[(1, 2), (2, 1), (3, 2)])))
        .await?;
    assert_eq!(firsts(held), vec![Some(Value::Int(1)), Some(Value::Int(3))]);
    // No row to match: nothing is updated and nothing comes back.
    let none = tx
        .update_old(&rename_to_v2(&[(1, "Z")], at_versions(&[]), &["name"]))
        .await?;
    assert_eq!(none, Vec::<Vec<Option<Value>>>::new());
    // An update without old columns is refused here: it returns a count (`Tx::update`).
    let refused = tx
        .update_old(&rename_to_v2(&[(1, "Z")], Cond::True, &[]))
        .await;
    assert!(
        matches!(&refused, Err(e) if e.code() == "ZN-S302"),
        "{refused:?}"
    );
    // And one with old columns is refused by `Tx::update`, which would drop them.
    let dropped = tx
        .update(&rename_to_v2(&[(1, "Z")], Cond::True, &["name"]))
        .await;
    assert!(
        matches!(&dropped, Err(e) if e.code() == "ZN-S315"),
        "{dropped:?}"
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn old_values_come_back_under_a_table_alias_named_old_and_in_a_wave() -> Result {
    let t = TestDb::new("sql", &versioned()).await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let mut q = rename_to_v2(&[(1, "A")], Cond::True, &["name"]);
    q.from = table("demo_item", "old");
    let old = tx.update_old(&q).await?;
    assert_eq!(old, vec![vec![Some(Value::Int(1)), text("ada")]]);
    // The same through a wave: its answer is the rows, by id; without old columns a count.
    let mut wave = zn_sql::Wave::new();
    let back = wave.push(zn_sql::Item::Update(rename_to_v2(
        &[(3, "C"), (2, "B")],
        Cond::True,
        &["name", "version"],
    )));
    let count = wave.push(zn_sql::Item::Update(rename_to_v2(
        &[(1, "AA")],
        Cond::True,
        &[],
    )));
    let answers = tx
        .finish(wave, zn_sql::End::Commit)
        .await
        .map_err(|e| e.error)?;
    assert_eq!(
        answers.get(back),
        Some(&zn_sql::Answer::Rows(vec![
            vec![Some(Value::Int(2)), text("bob"), Some(Value::Int(1))],
            vec![Some(Value::Int(3)), None, Some(Value::Int(1))],
        ]))
    );
    assert_eq!(answers.get(count), Some(&zn_sql::Answer::Count(1)));
    Ok(())
}

// ── the transaction id in the opening statement | docs/decisions.md 2.2 "Deletes too big for one request" ──

/// Whether the connection named `app` holds a transaction id now.
async fn holds_xid(t: &TestDb, app: &str) -> Result<bool> {
    let (owner, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let row = owner
        .query_one(
            "SELECT count(*) FILTER (WHERE backend_xid IS NOT NULL), count(*) \
             FROM pg_stat_activity WHERE datname = current_database() \
             AND application_name = $1 AND state LIKE 'idle in transaction%'",
            &[&app],
        )
        .await?;
    let (with, open): (i64, i64) = (row.try_get(0)?, row.try_get(1)?);
    assert_eq!(open, 1, "one transaction of {app} is open");
    Ok(with == 1)
}

#[tokio::test]
async fn every_writing_transaction_takes_its_id_in_its_first_statement_and_a_snapshot_none()
-> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let app = "zn_t_xid";
    let mut c = DbConfig::requests(format!("{} application_name={app}", t.app_url()));
    c.writers = 1;
    c.waits.per_tenant = 1;
    let db = Db::connect(&c).await?;
    // Opened and nothing sent after the opening: the id is already there.
    let tx = db.begin(TenantId(3)).await?;
    assert!(holds_xid(&t, app).await?, "a plain opening");
    tx.rollback().await?;
    let tx = db
        .begin_with(
            TenantId(3),
            zn_sql::Opening {
                statement: Some(std::time::Duration::from_secs(5)),
                lock: None,
                ..zn_sql::Opening::default()
            },
        )
        .await?;
    assert!(holds_xid(&t, app).await?, "an opening with bounds");
    tx.rollback().await?;
    // A wave's opening: a read only, so nothing but the opening could have taken the id.
    let mut wave = zn_sql::Wave::new();
    wave.push(zn_sql::Item::Select(items(3, &["email"], Cond::True)));
    let (tx, _) = db
        .open(TenantId(3), zn_sql::Opening::default(), wave)
        .await
        .map_err(|e| e.error)?;
    assert!(holds_xid(&t, app).await?, "a wave's opening");
    tx.rollback().await?;
    // A read-only snapshot never takes one.
    let tx = db.snapshot(TenantId(3), zn_sql::Opening::default()).await?;
    assert!(!holds_xid(&t, app).await?, "a read-only snapshot");
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn the_job_and_install_lanes_take_the_id_first_and_an_on_write_opening_at_its_write() -> Result
{
    let t = TestDb::new("sql", &setup()).await?;
    for (app, mut c) in [
        ("zn_t_xid_jobs", DbConfig::jobs(t.app_url(), 1)),
        ("zn_t_xid_install", DbConfig::install(t.app_url())),
    ] {
        c.application_name = Some(app);
        let db = Db::connect(&c).await?;
        let tx = db.begin(TenantId(3)).await?;
        assert!(holds_xid(&t, app).await?, "{app}: a plain opening");
        tx.rollback().await?;
    }
    // A transaction that checks no record (the job lease, the schedule tick) takes its id at its
    // first write: none after the opening or a read, one after the write.
    let app = "zn_t_xid_lazy";
    let mut c = DbConfig::jobs(t.app_url(), 1);
    c.application_name = Some(app);
    let db = Db::connect(&c).await?;
    let lazy = zn_sql::Opening {
        id: zn_sql::TxId::OnWrite,
        ..zn_sql::Opening::default()
    };
    let tx = db.begin_with(TenantId(3), lazy).await?;
    assert!(!holds_xid(&t, app).await?, "an on-write opening");
    tx.select(&items(3, &["email"], Cond::True)).await?;
    assert!(
        !holds_xid(&t, app).await?,
        "an on-write opening after a read"
    );
    tx.insert(&insert(3, &["lazy@c"])).await?;
    assert!(
        holds_xid(&t, app).await?,
        "an on-write opening after its write"
    );
    tx.rollback().await?;
    let mut wave = zn_sql::Wave::new();
    wave.push(zn_sql::Item::Select(items(3, &["email"], Cond::True)));
    let (tx, _) = db
        .open(TenantId(3), lazy, wave)
        .await
        .map_err(|e| e.error)?;
    assert!(!holds_xid(&t, app).await?, "an on-write wave opening");
    tx.rollback().await?;
    Ok(())
}

// ── Keyed deletes | docs/decisions.md 8 "Waves", #833 step 3 ──

/// A table keyed per tenant by a second column, as the credential is by its user: 2,000 rows a
/// tenant, users 1 to 2,000 in each, so the planner has a choice between the key and a scan.
const KEYED: &str = r#"
CREATE TABLE demo_keyed (
  tenant_id bigint NOT NULL,
  id bigint GENERATED ALWAYS AS IDENTITY,
  "user" bigint NOT NULL,
  note text,
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT demo_keyed__user__uq UNIQUE (tenant_id, "user")
);
ALTER TABLE demo_keyed ENABLE ROW LEVEL SECURITY;
ALTER TABLE demo_keyed FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON demo_keyed USING ({policy}) WITH CHECK ({policy});
INSERT INTO demo_keyed (tenant_id, "user", note)
  SELECT t, u, repeat('x', 40) FROM generate_series(1, 2) t, generate_series(1, 2000) u;
ANALYZE demo_keyed;
"#;

fn keyed(tenant: i64, keys: &[i64]) -> zn_sql::query::DeleteKeyed {
    zn_sql::query::DeleteKeyed {
        tenant: TenantId(tenant),
        from: table("demo_keyed", "k"),
        key: id("user"),
        keys: keys.to_vec(),
    }
}

async fn keyed_db() -> Result<TestDb> {
    Ok(TestDb::new(
        "sql",
        &format!(
            "{}{}",
            setup(),
            KEYED.replace("{policy}", zn_sql::TENANT_POLICY_EXPR)
        ),
    )
    .await?)
}

/// The users left in `tenant`, read as `zn_app`.
async fn users_left(db: &Db, tenant: i64) -> Result<i64> {
    let tx = db.begin(TenantId(tenant)).await?;
    let rows = tx
        .select(&zn_sql::query::Select {
            tenant: TenantId(tenant),
            from: table("demo_keyed", "k"),
            columns: vec![col("k", "user")],
            filter: Cond::True,
            order: vec![],
            limit: Some(10_000),
            offset: None,
        })
        .await?;
    tx.rollback().await?;
    Ok(i64::try_from(rows.len())?)
}

/// The delete reads the `(tenant_id, user)` key, never the table: with the tenant set as a writer
/// sets it, the executed plan names the unique index and holds no sequential scan.
#[tokio::test]
async fn a_keyed_delete_reads_the_key_index_not_the_table() -> Result {
    let t = keyed_db().await?;
    let st = zn_sql::render::delete_keyed(&keyed(1, &[5, 900, 1_999]))?;
    let plan = common::executed_plan(t.app_url(), Some(TenantId(1)), &st).await?;
    assert!(
        plan.iter().any(|l| l.contains("demo_keyed__user__uq")),
        "{plan:#?}"
    );
    assert!(!plan.iter().any(|l| l.contains("Seq Scan")), "{plan:#?}");
    assert!(
        plan.iter().any(|l| l.contains("rows=3")),
        "three rows deleted: {plan:#?}"
    );
    // Row-level security alone: the statement binds tenant 2 while the session is tenant 1's, so
    // the `tenant_id` filter would take tenant 2's rows and the policy leaves none.
    let st = zn_sql::render::delete_keyed(&keyed(2, &[5, 900, 1_999]))?;
    let plan = common::executed_plan(t.app_url(), Some(TenantId(1)), &st).await?;
    let delete = plan
        .iter()
        .find(|l| l.starts_with("Delete on demo_keyed"))
        .ok_or_else(|| format!("{plan:#?}"))?;
    assert!(delete.contains("actual rows=0"), "{plan:#?}");
    Ok(())
}

/// Only the tenant's own rows go, and the answer is the keys deleted: a key without a row, or one
/// whose row is another tenant's, is left out and that row stays (the `tenant_id` filter and row-level
/// security both hold it). Repeats count once against the lock cap: at the cap it runs, one distinct
/// key past it is refused before anything is sent.
#[tokio::test]
async fn a_keyed_delete_answers_only_its_own_deleted_keys_within_the_lock_cap() -> Result {
    let t = keyed_db().await?;
    let tx = t.db().begin(TenantId(1)).await?;
    let mut gone = tx.delete_keyed(&keyed(1, &[7, 3, 7, 5_000])).await?;
    gone.sort_unstable();
    assert_eq!(gone, [3, 7], "the missing key 5,000 is left out");
    assert_eq!(tx.delete_keyed(&keyed(1, &[3])).await?, Vec::<i64>::new());
    tx.commit().await?;
    assert_eq!(users_left(t.db(), 1).await?, 1_998);
    assert_eq!(
        users_left(t.db(), 2).await?,
        2_000,
        "tenant 2's users 3 and 7 stay"
    );
    // A statement naming another tenant than its transaction's is refused unsent (and row-level
    // security alone holds the rows, `a_keyed_delete_reads_the_key_index_not_the_table`).
    let tx = t.db().begin(TenantId(1)).await?;
    let (refused, sent) = zn_sql::meter::measure(tx.delete_keyed(&keyed(2, &[10]))).await;
    assert_eq!(
        refused,
        Err(DbError::TenantMismatch {
            transaction: 1,
            statement: 2
        })
    );
    assert_eq!(sent.statements, 0, "{sent}");
    tx.rollback().await?;
    assert_eq!(users_left(t.db(), 2).await?, 2_000);
    // The cap: 3 distinct keys given as 5 pass at a cap of 3; 4 distinct are refused unsent.
    let mut config = DbConfig::requests(t.app_url());
    config.lock_cap = 3;
    let db = Db::connect(&config).await?;
    let tx = db.begin(TenantId(1)).await?;
    let (gone, sent) =
        zn_sql::meter::measure(tx.delete_keyed(&keyed(1, &[10, 11, 10, 12, 11]))).await;
    assert_eq!(gone?.len(), 3);
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    let (refused, sent) =
        zn_sql::meter::measure(tx.delete_keyed(&keyed(1, &[20, 21, 20, 22, 23]))).await;
    assert_eq!(refused, Err(DbError::LockCapSetting { asked: 4, max: 3 }));
    assert_eq!(sent.statements, 0, "{sent}");
    tx.rollback().await?;
    assert_eq!(users_left(t.db(), 1).await?, 1_998, "rolled back");
    Ok(())
}

/// What a create takes of the records it names, and what a change others read through a reference
/// takes of its own (docs/decisions.md 2.2 "Values read through references", #998): any number of
/// transactions share a row by key, an update beside them still passes, and only `FOR UPDATE` keeps
/// them out. Several locks and the read after them are one round trip.
#[tokio::test]
async fn a_key_share_keeps_out_only_the_lock_that_takes_the_row_alone() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let made = t.db().begin(TenantId(5)).await?;
    let ids = ids_of(&made.insert(&insert(5, &["a@s", "b@s"])).await?);
    made.commit().await?;
    let [one, two] = ids[..] else {
        return Err(format!("two rows: {ids:?}").into());
    };
    let only = |i: i64| {
        let filter = Cond::In {
            col: col("l", "id"),
            values: vec![Value::Int(i)],
            negated: false,
        };
        items(5, &["id"], filter)
    };
    let all = items(5, &["id"], Cond::True);
    let first = t.db().begin(TenantId(5)).await?;
    let (rows, sent) = zn_testkit::measure(first.lock_then_select(
        &[
            (only(one), RowLock::KeyShare),
            (only(two), RowLock::KeyShare),
        ],
        &all,
    ))
    .await;
    assert_eq!(firsts(rows?).len(), 2, "the read's rows, not the locks'");
    assert_eq!((sent.statements, sent.round_trips), (3, 1), "{sent}");

    // A second transaction shares both, and may even update one; alone it gets neither.
    let second = t.db().begin(TenantId(5)).await?;
    let (shared, sent) = zn_testkit::measure(second.lock_rows(&[
        (only(one), RowLock::KeyShare),
        (only(two), RowLock::NoKeyUpdate),
    ]))
    .await;
    shared?;
    assert_eq!((sent.statements, sent.round_trips), (2, 1), "{sent}");
    let alone = second
        .savepoint_then_select_skip_locked(&id("zn_run"), &all, RowLock::Update)
        .await?;
    assert_eq!(alone.map(|rows| rows.len()), Some(0), "both are shared");
    first.rollback().await?;
    let alone = second
        .savepoint_then_select_skip_locked(&id("zn_run"), &all, RowLock::Update)
        .await?;
    assert_eq!(alone.map(|rows| rows.len()), Some(2), "its own locks pass");

    // None sends nothing, one goes as it is, and another tenant's is refused unsent.
    let (none, sent) = zn_testkit::measure(second.lock_rows(&[])).await;
    none?;
    assert_eq!(sent.statements, 0, "{sent}");
    let (lone, sent) = zn_testkit::measure(second.lock_rows(&[(only(one), RowLock::Update)])).await;
    lone?;
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    let (read, sent) = zn_testkit::measure(second.lock_then_select(&[], &all)).await;
    assert_eq!(read?.len(), 2);
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    let other = (items(6, &["id"], Cond::True), RowLock::KeyShare);
    let (refused, sent) = zn_testkit::measure(second.lock_then_select(&[other], &all)).await;
    assert_eq!(
        refused,
        Err(DbError::TenantMismatch {
            transaction: 5,
            statement: 6
        })
    );
    assert_eq!(sent.statements, 0, "{sent}");
    second.rollback().await?;
    Ok(())
}

// ── A negated `EXISTS` judged again after a wait (docs/decisions.md section 4 "Filters", #989) ──

/// Waits until a session of this test's database waits for a lock.
async fn until_one_waits(watch: &tokio_postgres::Client) -> Result {
    for _ in 0..1_000 {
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
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    Err("nothing ever waited for the row".into())
}

/// A rule "the group is not blue" on item 1, in the red group. Another transaction moves the item to
/// the blue group while an update, a delete and a locking read of it wait; once it commits, each judges
/// the item's new version and leaves it alone. As `NOT EXISTS` all three went through: Postgres keeps an
/// anti join's "no match" of the old version when it judges the new one.
#[tokio::test]
async fn a_write_that_waited_judges_a_negated_exists_on_the_new_version_of_the_row() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let (watch, conn) = tokio_postgres::connect(t.owner_url(), tokio_postgres::NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let not_blue = || {
        Cond::Not(Box::new(Cond::Exists(Box::new(zn_sql::query::Exists {
            from: table("demo_group", "s"),
            join: vec![(col("s", "id"), col("l", "group"))],
            filter: Cond::Cmp {
                col: col("s", "name"),
                op: CmpOp::Eq,
                value: Value::Text("blue".into()),
            },
        }))))
    };
    let set = |column: &str, value: Option<Value>, filter: Cond| Update {
        tenant: TenantId(1),
        from: table("demo_item", "l"),
        columns: vec![id(column)],
        computed: Vec::new(),
        rows: vec![(1, vec![value])],
        filter,
        old: Vec::new(),
        money: Vec::new(),
    };
    for what in ["update", "delete", "locking read"] {
        let red = t.db().begin(TenantId(1)).await?;
        let back = set("group", Some(Value::Int(1)), Cond::True);
        assert_eq!(red.update(&back).await?, 1);
        red.commit().await?;

        let mover = t.db().begin(TenantId(1)).await?;
        let blue = set("group", Some(Value::Int(2)), Cond::True);
        assert_eq!(mover.update(&blue).await?, 1);
        let tx = t.db().begin(TenantId(1)).await?;
        let waits = async {
            Ok::<u64, DbError>(match what {
                "update" => tx.update(&set("name", text("late"), not_blue())).await?,
                "delete" => {
                    tx.delete(&Delete {
                        tenant: TenantId(1),
                        from: table("demo_item", "l"),
                        ids: vec![1],
                        filter: not_blue(),
                    })
                    .await?
                }
                _ => {
                    let only = Cond::And(vec![
                        Cond::Cmp {
                            col: col("l", "id"),
                            op: CmpOp::Eq,
                            value: Value::Int(1),
                        },
                        not_blue(),
                    ]);
                    let rows = tx
                        .select_for_update(&items(1, &["id"], only), RowLock::NoKeyUpdate)
                        .await?;
                    u64::try_from(rows.len()).unwrap_or(u64::MAX)
                }
            })
        };
        let commits = async {
            until_one_waits(&watch).await?;
            mover.commit().await?;
            Ok::<(), Box<dyn Error>>(())
        };
        let (touched, committed) = tokio::join!(waits, commits);
        committed?;
        assert_eq!(touched?, 0, "{what}: a row that left the rule");
        tx.rollback().await?;
    }
    Ok(())
}
