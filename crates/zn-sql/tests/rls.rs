//! The row-level security proof, run as `zn_app` (no superuser, no BYPASSRLS):
//!
//! 1. the policy alone filters: without the setting nothing is visible, with it only that tenant;
//! 2. a transaction-local setting never survives its statement or transaction, even when reads for
//!    different tenants are pipelined on one shared connection;
//! 3. a session-level setting on a shared connection leaks into the next request, and the `Db` handle
//!    never leaves one behind (checked on its live connections after a mixed workload).
mod common;

use std::error::Error;
use std::sync::Arc;

use common::{firsts, items, setup, text};
use tokio::task::JoinSet;
use tokio_postgres::{Client, NoTls};
use zn_sql::admin::Admin;
use zn_sql::query::{Cond, Insert, TenantId, Value};
use zn_sql::{Db, DbConfig, DbError};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// The scoped-read shape with the compiled tenant predicate left out, so only the policy filters.
const POLICY_ONLY: &str = "SELECT q.* FROM (SELECT set_config('zn.tenant_id', $1::text, true) AS t) AS z \
     CROSS JOIN LATERAL (SELECT l.tenant_id FROM demo_item AS l WHERE z.t IS NOT NULL OFFSET 0) AS q";

async fn raw(url: &str) -> Result<Client> {
    let (client, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(client)
}

async fn count(c: &Client, sql: &str) -> Result<i64> {
    Ok(c.query_one(sql, &[]).await?.try_get(0)?)
}

async fn setting(c: &Client) -> Result<Option<String>> {
    Ok(
        c.query_one("SELECT current_setting('zn.tenant_id', true)", &[])
            .await?
            .try_get(0)?,
    )
}

async fn policy_only(c: &Client, tenant: i64) -> Result<Vec<i64>> {
    let rows = c.query(POLICY_ONLY, &[&tenant.to_string()]).await?;
    Ok(rows
        .iter()
        .map(|r| r.try_get(0))
        .collect::<std::result::Result<_, _>>()?)
}

#[tokio::test]
async fn the_policy_alone_filters_for_the_app_role() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let c = raw(t.app_url()).await?;
    let me = c
        .query_one(
            "SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user",
            &[],
        )
        .await?;
    assert_eq!(
        (me.try_get::<_, bool>(0)?, me.try_get::<_, bool>(1)?),
        (false, false)
    );
    assert_eq!(count(&c, "SELECT count(*) FROM demo_item").await?, 0);
    c.batch_execute("BEGIN; SELECT set_config('zn.tenant_id', '1', true)")
        .await?;
    assert_eq!(count(&c, "SELECT count(*) FROM demo_item").await?, 3);
    assert_eq!(
        count(&c, "SELECT count(*) FROM demo_item WHERE tenant_id = 2").await?,
        0
    );
    assert_eq!(count(&c, "SELECT count(*) FROM demo_group").await?, 2);
    let denied = c
        .batch_execute("INSERT INTO demo_item (tenant_id, name) VALUES (2, 'intruder')")
        .await
        .err()
        .and_then(|e| e.code().map(|s| s.code().to_owned()));
    assert_eq!(denied.as_deref(), Some("42501"));
    c.batch_execute("ROLLBACK").await?;
    // The owner, a superuser, bypasses the policy: it is never used to serve requests.
    let owner = raw(t.owner_url()).await?;
    assert_eq!(count(&owner, "SELECT count(*) FROM demo_item").await?, 5);
    Ok(())
}

#[tokio::test]
async fn a_local_setting_never_survives_its_statement() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let c = raw(t.app_url()).await?;
    // The one-statement read sets the tenant before the policy reads it...
    assert_eq!(policy_only(&c, 1).await?, vec![1, 1, 1]);
    assert_eq!(policy_only(&c, 2).await?, vec![2, 2]);
    // ...and the next statement on the same connection sees no tenant at all.
    assert_eq!(setting(&c).await?.unwrap_or_default(), "");
    assert_eq!(count(&c, "SELECT count(*) FROM demo_item").await?, 0);
    // The same holds for the write path's transaction-local setting after COMMIT and ROLLBACK.
    for end in ["COMMIT", "ROLLBACK"] {
        c.batch_execute("BEGIN; SELECT set_config('zn.tenant_id', '2', true)")
            .await?;
        assert_eq!(count(&c, "SELECT count(*) FROM demo_item").await?, 2);
        c.batch_execute(end).await?;
        assert_eq!(setting(&c).await?.unwrap_or_default(), "");
        assert_eq!(count(&c, "SELECT count(*) FROM demo_item").await?, 0);
    }
    Ok(())
}

#[tokio::test]
async fn pipelined_reads_on_one_connection_stay_apart() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    let c = Arc::new(raw(t.app_url()).await?);
    let mut set = JoinSet::new();
    for i in 0..400_i64 {
        let c = c.clone();
        let tenant = 1 + i % 2;
        set.spawn(async move {
            (
                tenant,
                policy_only(&c, tenant).await.map_err(|e| e.to_string()),
            )
        });
    }
    while let Some(joined) = set.join_next().await {
        let (tenant, rows) = joined?;
        let rows = rows?;
        assert_eq!(rows.len(), if tenant == 1 { 3 } else { 2 });
        assert!(
            rows.iter().all(|r| *r == tenant),
            "tenant {tenant} saw {rows:?}"
        );
    }
    // The same through the Db handle: one shared reader, many concurrent reads.
    let mut config = DbConfig::new(t.app_url());
    config.readers = 1;
    let db = Db::connect(&config).await?;
    let mut set = JoinSet::new();
    for i in 0..200_i64 {
        let db = db.clone();
        let tenant = 1 + i % 2;
        set.spawn(async move {
            let rows = db.select(&items(tenant, &["tenant_id"], Cond::True)).await;
            (tenant, rows)
        });
    }
    while let Some(joined) = set.join_next().await {
        let (tenant, rows) = joined?;
        let rows = firsts(rows?);
        assert!(
            rows.iter().all(|r| *r == Some(Value::Int(tenant))),
            "{rows:?}"
        );
    }
    db.check_no_session_tenant().await?;
    Ok(())
}

#[tokio::test]
async fn a_session_setting_leaks_and_the_db_never_leaves_one() -> Result {
    let t = TestDb::new("sql", &setup()).await?;
    // The mistake the handle is built to avoid: one request sets the tenant for the session...
    let shared = raw(t.app_url()).await?;
    shared
        .batch_execute("SELECT set_config('zn.tenant_id', '1', false)")
        .await?;
    // ...and the next request on that connection, which set nothing, reads tenant 1's rows.
    assert_eq!(count(&shared, "SELECT count(*) FROM demo_item").await?, 3);
    // A correct scoped read only overrides it for its own statement; the leak is back afterwards.
    assert_eq!(policy_only(&shared, 2).await?, vec![2, 2]);
    assert_eq!(setting(&shared).await?.as_deref(), Some("1"));

    // The handle, with one reader and one writer so every operation reuses the same connections.
    let mut config = DbConfig::new(t.app_url());
    config.readers = 1;
    config.writers = 1;
    let db = Db::connect(&config).await?;
    db.select(&items(1, &["name"], Cond::True)).await?;
    db.select(&items(2, &["name"], Cond::True)).await?;
    let new_item = |tenant, email: &str| Insert {
        tenant: TenantId(tenant),
        table: common::id("demo_item"),
        alias: common::id("demo_item"),
        columns: vec![common::id("email")],
        computed: Vec::new(),
        rows: vec![vec![text(email)]],
        returning: vec![],
        money: Vec::new(),
    };
    let tx = db.begin(TenantId(1)).await?;
    tx.insert(&new_item(1, "x@a")).await?;
    tx.commit().await?;
    let tx = db.begin(TenantId(2)).await?;
    tx.insert(&new_item(2, "y@b")).await?;
    tx.rollback().await?;
    let tx = db.begin(TenantId(1)).await?;
    assert!(tx.insert(&new_item(1, "x@a")).await.is_err()); // unique violation aborts it
    assert!(tx.commit().await.is_err());
    let tx = db.begin(TenantId(2)).await?;
    assert!(matches!(
        tx.insert(&new_item(1, "z@a")).await,
        Err(DbError::TenantMismatch { .. })
    ));
    drop(tx); // never finished: its connection is closed, the server rolls back
    db.select(&items(2, &["name"], Cond::True)).await?;
    db.check_no_session_tenant().await?;
    // And the check does catch a session-level tenant: make every new session start with one.
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "ALTER DATABASE \"{}\" SET zn.tenant_id = '1'",
            t.name()
        ))
        .await?;
    let leaky = Db::connect(&config).await?;
    assert_eq!(
        leaky.check_no_session_tenant().await,
        Err(DbError::SessionTenant("1".into()))
    );
    // Even then a scoped read is exact for its own tenant.
    let names = firsts(leaky.select(&items(2, &["name"], Cond::True)).await?);
    assert_eq!(names, vec![text("cyd"), text("dee")]);
    Ok(())
}
