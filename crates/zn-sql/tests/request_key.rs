//! Request keys and unique conflicts per row against Postgres 18, as `zn_app` with FORCE row-level
//! security (notes/handoff/idempotency-design.md, docs/decisions.md 3 "Request keys"): a claim is
//! the caller's, returned unchanged once committed, waited for while in flight and taken over once
//! expired; keys of other tenants and users are apart; the finish guards its row in SQL; the sweep
//! deletes only its tenant's expired keys, one bounded batch at a time; collisions name rows only.
mod common;

use std::error::Error;
use std::time::{Duration, Instant};

use common::id;
use serde_json::json;
use zn_sql::collisions::{Collision, Probe, RuleRows, With};
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::query::{TenantId, Value};
use zn_sql::request_key::{self, KeyRef, NewClaim, Stored};
use zn_sql::{Db, DbConfig, End, Item, Opening, Outcome, Tx, Wave};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// A second unique rule over a numeric column, and a record holding both rules' values.
const EXTRA: &str = r#"
CREATE UNIQUE INDEX demo_item__group_big__uq ON demo_item (tenant_id, "group", big);
INSERT INTO demo_item (tenant_id, name, email, "group", big) VALUES (1, 'both', 'both@a', 1, 5);
"#;

fn app_role() -> Result<AppRole> {
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    Ok(AppRole::new(id(&app))?)
}

/// The demo tables with `sql-0002-guard` and `sql-0003-request-keys` applied by the migrator.
async fn migrated() -> Result<TestDb> {
    let t = TestDb::new("sql", &format!("{}{EXTRA}", common::setup())).await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    for entry in zn_sql::wave::framework_migrations(&app_role()?)?
        .into_iter()
        .chain(request_key::framework_migrations(&app_role()?)?)
    {
        m.apply(&entry).await?;
    }
    m.unlock().await?;
    Ok(t)
}

async fn pool(t: &TestDb) -> Result<Db> {
    let mut c = DbConfig::requests(t.app_url());
    c.readers = 1;
    c.scanners = 0;
    c.writers = 3;
    c.waits.per_tenant = 2;
    Ok(Db::connect(&c).await?)
}

fn key(tenant: i64, principal: i64, key: &str) -> KeyRef<'_> {
    KeyRef {
        tenant: TenantId(tenant),
        principal,
        key,
    }
}

fn claim_of(byte: u8, ttl: Duration) -> NewClaim {
    NewClaim {
        salt: [byte; 16],
        fingerprint: [byte; 32],
        claim: [byte; 16],
        ttl,
    }
}

const DAY: Duration = Duration::from_hours(24);

/// `BEGIN` and the claim in one round trip; the open transaction and what the claim returned.
async fn claim(db: &Db, k: &KeyRef<'_>, new: &NewClaim) -> Result<(Tx, Stored)> {
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(request_key::claim(k, new)));
    let (tx, answers) = db.open(k.tenant, Opening::default(), wave).await?;
    let stored = request_key::claimed(answers.get(at))?;
    Ok((tx, stored))
}

/// The finish and `COMMIT` in one round trip.
async fn finish(tx: Tx, k: &KeyRef<'_>, token: &[u8; 16], status: u16) -> Result {
    let mut wave = Wave::new();
    wave.push(Item::Fixed(request_key::finish(
        k,
        token,
        status,
        &json!({ "id": 7 }),
    )));
    tx.finish(wave, End::Commit).await?;
    Ok(())
}

#[tokio::test]
async fn a_committed_claim_is_returned_unchanged_and_found_by_the_lookup() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let k = key(1, 42, "order-1");
    let (tx, first) = claim(&db, &k, &claim_of(1, DAY)).await?;
    assert!(first.ours);
    assert_eq!((first.salt, first.status), ([1; 16], 0));
    assert_eq!(db.request_key(&k).await?, None, "not committed yet");
    finish(tx, &k, &[1; 16], 201).await?;
    let (tx, again) = claim(&db, &k, &claim_of(2, DAY)).await?;
    tx.rollback().await?;
    assert!(!again.ours);
    assert_eq!(
        (again.salt, again.fingerprint, again.status),
        ([1; 16], [1; 32], 201)
    );
    assert_eq!(again.answer, json!({ "id": 7 }));
    let found = db.request_key(&k).await?.ok_or("no row")?;
    assert_eq!((found.status, found.ours), (201, false));
    Ok(())
}

#[tokio::test]
async fn a_failed_write_rolls_its_claim_back() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let k = key(1, 42, "rolled");
    let (tx, first) = claim(&db, &k, &claim_of(1, DAY)).await?;
    assert!(first.ours);
    tx.rollback().await?;
    let (tx, again) = claim(&db, &k, &claim_of(2, DAY)).await?;
    assert!(again.ours, "a retry after a failure runs again");
    assert_eq!(again.salt, [2; 16]);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_claim_in_flight_is_waited_for_within_the_lock_bound() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let k = key(1, 42, "busy");
    let (holder, _) = claim(&db, &k, &claim_of(1, DAY)).await?;
    // The holder keeps it past the writers' lock wait (2 s): the second claim fails `55P03` at its
    // position, and its transaction is rolled back.
    let started = Instant::now();
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(request_key::claim(&k, &claim_of(2, DAY))));
    let Err(e) = db.open(k.tenant, Opening::default(), wave).await else {
        return Err("the second claim did not wait".into());
    };
    assert_eq!((e.at, e.error.sqlstate()), (Some(at), Some("55P03")));
    assert_eq!(e.outcome, Outcome::RolledBack);
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(1900) && waited < Duration::from_secs(4),
        "{waited:?}"
    );
    // The holder rolls back while another claim waits: that claim gets the key.
    let db2 = db.clone();
    let waiting = tokio::spawn(async move {
        let k = key(1, 42, "busy");
        claim(&db2, &k, &claim_of(3, DAY))
            .await
            .map(|(tx, s)| (s.ours, s.salt, tx))
            .map_err(|e| e.to_string())
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    holder.rollback().await?;
    let (ours, salt, tx) = waiting.await??;
    assert!(ours);
    assert_eq!(salt, [3; 16]);
    finish(tx, &k, &[3; 16], 200).await?;
    // A claim waiting while the holder commits gets the committed row back.
    let (holder, _) = claim(&db, &key(1, 42, "busy-2"), &claim_of(4, DAY)).await?;
    let db3 = db.clone();
    let waiting = tokio::spawn(async move {
        let k = key(1, 42, "busy-2");
        claim(&db3, &k, &claim_of(5, DAY))
            .await
            .map(|(tx, s)| (s.ours, s.status, tx))
            .map_err(|e| e.to_string())
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    finish(holder, &key(1, 42, "busy-2"), &[4; 16], 204).await?;
    let (ours, status, tx) = waiting.await??;
    tx.rollback().await?;
    assert_eq!((ours, status), (false, 204));
    Ok(())
}

#[tokio::test]
async fn an_expired_key_is_taken_over() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let k = key(1, 42, "old");
    let (tx, _) = claim(&db, &k, &claim_of(1, Duration::ZERO)).await?;
    finish(tx, &k, &[1; 16], 201).await?;
    assert_eq!(db.request_key(&k).await?, None, "expired: not found");
    let (tx, again) = claim(&db, &k, &claim_of(2, DAY)).await?;
    assert!(again.ours);
    assert_eq!((again.salt, again.status), ([2; 16], 0));
    finish(tx, &k, &[2; 16], 200).await?;
    assert_eq!(db.request_key(&k).await?.map(|s| s.status), Some(200));
    Ok(())
}

#[tokio::test]
async fn keys_of_other_tenants_and_users_are_apart() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let same = "shared-key";
    for (tenant, user, byte) in [(1, 42, 1), (2, 42, 2), (1, 43, 3)] {
        let k = key(tenant, user, same);
        let (tx, s) = claim(&db, &k, &claim_of(byte, DAY)).await?;
        assert!(s.ours, "tenant {tenant} user {user}");
        finish(tx, &k, &[byte; 16], 201).await?;
    }
    for (tenant, user, byte) in [(1, 42, 1), (2, 42, 2), (1, 43, 3)] {
        let found = db.request_key(&key(tenant, user, same)).await?;
        assert_eq!(found.map(|s| s.salt), Some([byte; 16]));
    }
    assert_eq!(db.request_key(&key(2, 43, same)).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_finish_without_its_claim_fails_in_sql_and_keeps_nothing() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let k = key(1, 42, "guarded");
    let (tx, _) = claim(&db, &k, &claim_of(1, DAY)).await?;
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(request_key::finish(
        &k,
        &[9; 16],
        201,
        &json!({}),
    )));
    let Err(e) = tx.finish(wave, End::Commit).await else {
        return Err("a finish of another claim committed".into());
    };
    assert_eq!((e.at, e.code()), (Some(at), "ZN-S330"));
    assert_eq!(e.outcome, Outcome::RolledBack);
    let (tx, again) = claim(&db, &k, &claim_of(2, DAY)).await?;
    assert!(again.ours, "nothing of the guarded transaction was kept");
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_key_out_of_its_bounds_is_refused_by_the_table() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let long = "k".repeat(256);
    for bad in ["", long.as_str()] {
        let mut wave = Wave::new();
        wave.push(Item::Fixed(request_key::claim(
            &key(1, 42, bad),
            &claim_of(1, DAY),
        )));
        let e = db.open(TenantId(1), Opening::default(), wave).await.err();
        assert_eq!(
            e.and_then(|e| e.error.sqlstate().map(str::to_owned))
                .as_deref(),
            Some("23514"),
            "{} bytes",
            bad.len()
        );
    }
    let at = "k".repeat(255);
    let (tx, s) = claim(&db, &key(1, 42, &at), &claim_of(1, DAY)).await?;
    assert!(s.ours);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn the_sweep_deletes_only_its_tenants_expired_keys_a_batch_at_a_time() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    for (tenant, name, ttl) in [
        (1, "a", Duration::ZERO),
        (1, "b", Duration::ZERO),
        (1, "c", Duration::ZERO),
        (1, "live", DAY),
        (2, "a", Duration::ZERO),
    ] {
        let k = key(tenant, 42, name);
        let (tx, _) = claim(&db, &k, &claim_of(1, ttl)).await?;
        finish(tx, &k, &[1; 16], 204).await?;
    }
    let mut swept = Vec::new();
    for _ in 0..3 {
        let tx = db.begin(TenantId(1)).await?;
        swept.push(request_key::sweep(&tx, 2).await?);
        tx.commit().await?;
    }
    assert_eq!(swept, [2, 1, 0]);
    assert!(db.request_key(&key(1, 42, "live")).await?.is_some());
    // Tenant 2's expired key is still there: a claim on it takes it over instead of inserting.
    let tx = db.begin(TenantId(2)).await?;
    assert_eq!(request_key::sweep(&tx, 100).await?, 1);
    tx.rollback().await?;
    Ok(())
}

fn text(s: &str) -> Value {
    Value::Text(s.to_owned())
}

fn emails(rows: &[Option<&str>]) -> RuleRows {
    RuleRows {
        table: id("demo_item"),
        columns: vec![id("email")],
        rows: rows.iter().map(|r| vec![r.map(text)]).collect(),
    }
}

#[tokio::test]
async fn collisions_name_rows_existing_and_repeated_never_values() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let probe = Probe {
        tenant: TenantId(1),
        rules: vec![
            emails(&[
                Some("ada@a"),
                Some("x@a"),
                Some("x@a"),
                None,
                None,
                Some("x@a"),
            ]),
            RuleRows {
                table: id("demo_item"),
                columns: vec![id("group"), id("big")],
                rows: vec![
                    vec![Some(Value::Int(1)), Some(Value::Decimal("1.0".into()))],
                    vec![Some(Value::Int(1)), Some(Value::Decimal("1.00".into()))],
                    vec![Some(Value::Int(1)), None],
                    vec![Some(Value::Int(1)), None],
                    vec![Some(Value::Int(1)), Some(Value::Decimal("5".into()))],
                ],
            },
            emails(&[Some("both@a")]),
        ],
    };
    let found = db.collisions(&probe).await?;
    let c = |rule, row, with| Collision { rule, row, with };
    assert_eq!(
        found,
        vec![
            c(0, 0, With::Existing),
            c(0, 2, With::Row(1)),
            c(0, 5, With::Row(1)),
            // 1.0 and 1.00 are one value to the index; NULLs never collide.
            c(1, 1, With::Row(0)),
            c(1, 4, With::Existing),
            c(2, 0, With::Existing),
        ]
    );
    // Another tenant's records are never seen.
    let other = Probe {
        tenant: TenantId(2),
        rules: vec![emails(&[Some("ada@a"), Some("both@a")])],
    };
    assert_eq!(db.collisions(&other).await?, vec![]);
    // The same statement for 2 rows and 1,000: one parameter per key column.
    let many: Vec<Option<&str>> = (0..1000).map(|_| Some("y@a")).collect();
    let found = db
        .collisions(&Probe {
            tenant: TenantId(1),
            rules: vec![emails(&many)],
        })
        .await?;
    assert_eq!(found.len(), 999);
    assert!(found.iter().all(|c| c.with == With::Row(0)));
    Ok(())
}

#[tokio::test]
async fn the_claim_waits_with_the_openings_bound_and_the_write_after_it_with_the_lanes() -> Result {
    let t = migrated().await?;
    let db = pool(&t).await?;
    let held = key(1, 42, "held");
    let (holder, _) = claim(&db, &held, &claim_of(1, DAY)).await?;
    let short = Opening {
        lock: Some(Duration::from_millis(200)),
        ..Opening::default()
    };
    // A claim of the held key under a 200 ms opening gives up at 200 ms, not the lane's 2 s.
    let started = Instant::now();
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(request_key::claim(&held, &claim_of(2, DAY))));
    let Err(e) = db.open(held.tenant, short, wave).await else {
        return Err("the claim did not wait".into());
    };
    assert_eq!((e.at, e.error.sqlstate()), (Some(at), Some("55P03")));
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(150) && waited < Duration::from_millis(1500),
        "{waited:?}"
    );
    // A free key under the same opening: once claimed, the bound is the lane's again, so a lock
    // wait later in the same transaction (here a second claim of the held key) lasts 2 s.
    let free = key(1, 42, "free");
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(request_key::claim(&free, &claim_of(3, DAY))));
    let (tx, answers) = db.open(free.tenant, short, wave).await?;
    assert!(request_key::claimed(answers.get(at))?.ours);
    let started = Instant::now();
    let mut wave = Wave::new();
    wave.push(Item::Fixed(request_key::claim(&held, &claim_of(4, DAY))));
    let Err(e) = tx.send(wave).await else {
        return Err("the second claim did not wait".into());
    };
    assert_eq!(e.error.sqlstate(), Some("55P03"));
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(1900) && waited < Duration::from_secs(4),
        "{waited:?}"
    );
    drop(tx);
    holder.rollback().await?;
    Ok(())
}
