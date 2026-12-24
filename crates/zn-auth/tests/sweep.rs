//! The sweep of dead sessions and spent failure rows (docs/decisions.md 2.3), run as `zn_app` in one
//! tenant's transaction: what can no longer sign anyone in or lock anyone out goes, everything else
//! stays, and the other tenant's rows are never touched. Each call deletes one page.

mod common;

use std::time::{Duration, SystemTime};

use common::{Result, T1, T2, config, database, expect};
use zn_auth::{AuthConfig, SweptPage, sweep_failures, sweep_sessions};
use zn_sql::Tx;
use zn_sql::admin::Admin;

/// One page of each table, as the job's handler runs them: (sessions, failures).
async fn sweep(tx: &Tx, config: &AuthConfig, now: SystemTime, page: u32) -> Result<(u64, u64)> {
    Ok((
        sweep_sessions(tx, config, now, page).await?.deleted,
        sweep_failures(tx, config, now, page).await?.deleted,
    ))
}

/// Rows of every kind in `tenant`, as the owner. User 1 holds epoch 5; times are relative to now.
fn rows(tenant: i64) -> String {
    format!(
        "INSERT INTO zn_credential (tenant_id, \"user\", login, password_hash, auth_epoch) VALUES \
         ({tenant}, 1, 'one', 'h', 5), ({tenant}, 2, 'two', 'h', 1); \
         INSERT INTO zn_session (tenant_id, token_sha256, \"user\", last_seen, expires_at, auth_epoch) VALUES \
         ({tenant}, 'live', 1, now(), now() + interval '1 day', 5), \
         ({tenant}, 'expired', 1, now(), now() - interval '1 second', 5), \
         ({tenant}, 'idle', 1, now() - interval '9 hours', now() + interval '1 day', 5), \
         ({tenant}, 'revoked', 1, now(), now() + interval '1 day', 4); \
         INSERT INTO zn_login_failure (tenant_id, \"user\", prefix, failed_count, window_start, locked_until) VALUES \
         ({tenant}, 1, 'fresh', 3, now(), NULL), \
         ({tenant}, 1, 'spent', 3, now() - interval '1 hour', NULL), \
         ({tenant}, 1, 'locked', 10, now() - interval '1 hour', now() + interval '5 minutes'), \
         ({tenant}, 2, 'unlocked', 10, now() - interval '1 hour', now() - interval '1 minute');"
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_removes_only_what_is_dead_in_its_tenant() -> Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner.script(&rows(T1.0)).await?;
    owner.script(&rows(T2.0)).await?;
    let tx = t.db().begin(T1).await?;
    let swept = sweep(&tx, &config(), SystemTime::now(), 1000).await?;
    tx.commit().await?;
    assert_eq!(swept, (3, 2));
    let left = |tenant: i64, table: &str, column: &str| {
        format!(
            "SELECT string_agg({column}, ',' ORDER BY {column}) FROM {table} WHERE tenant_id = {tenant}"
        )
    };
    expect(
        &owner,
        "sessions",
        &left(1, "zn_session", "token_sha256"),
        "live",
    )
    .await?;
    expect(
        &owner,
        "failures",
        &left(1, "zn_login_failure", "prefix"),
        "fresh,locked",
    )
    .await?;
    expect(
        &owner,
        "other tenant",
        &left(2, "zn_session", "token_sha256"),
        "expired,idle,live,revoked",
    )
    .await?;
    // A second sweep finds nothing.
    let tx = t.db().begin(T1).await?;
    let again = sweep(&tx, &config(), SystemTime::now(), 1000).await?;
    tx.commit().await?;
    assert_eq!(again, (0, 0));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn each_call_deletes_one_page_of_many_rows() -> Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let page = 1000;
    let many = page * 2 + 7;
    owner
        .script(&format!(
            "INSERT INTO zn_credential (tenant_id, \"user\", login, password_hash, auth_epoch) \
             VALUES (1, 1, 'one', 'h', 5); \
             INSERT INTO zn_session (tenant_id, token_sha256, \"user\", last_seen, expires_at, auth_epoch) \
             SELECT 1, 'old' || g, 1, now(), now() - interval '1 hour', 5 FROM generate_series(1, {many}) AS g;"
        ))
        .await?;
    // A minute on: every session expired an hour ago. Full pages, then the rest, then nothing:
    // each in its own transaction, as each follow-up job runs.
    let later = SystemTime::now() + Duration::from_secs(60);
    let mut pages = Vec::new();
    for _ in 0..4 {
        let tx = t.db().begin(T1).await?;
        let swept = sweep_sessions(&tx, &config(), later, page).await?;
        pages.push((swept.deleted, swept.full));
        tx.commit().await?;
    }
    assert_eq!(pages, [(1000, true), (1000, true), (7, false), (0, false)]);
    expect(
        &owner,
        "none left",
        "SELECT count(*)::text FROM zn_session",
        "0",
    )
    .await?;
    Ok(())
}

/// A row read by the page and renewed before the delete reaches it stays, and the page still counts
/// as full (the chain goes on: more may be left).
#[tokio::test(flavor = "multi_thread")]
async fn a_page_is_full_by_the_rows_it_read() -> Result {
    let t = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "INSERT INTO zn_credential (tenant_id, \"user\", login, password_hash, auth_epoch) \
             VALUES (1, 1, 'one', 'h', 5); \
             INSERT INTO zn_session (tenant_id, token_sha256, \"user\", last_seen, expires_at, auth_epoch) \
             SELECT 1, 'old' || g, 1, now(), now() - interval '1 hour', 5 FROM generate_series(1, 2) AS g",
        )
        .await?;
    // Held open: the renewal commits only once the sweep's delete waits for the row.
    owner
        .script(
            "BEGIN; \
             UPDATE zn_session SET expires_at = now() + interval '1 day' WHERE token_sha256 = 'old1';",
        )
        .await?;
    let observer = Admin::connect(t.owner_url()).await?;
    let tx = t.db().begin(T1).await?;
    let config = config();
    let renew = async {
        // `transactionid` locks carry no database, so the waiting session's database is checked.
        while observer
            .script(
                "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a \
                 ON a.pid = l.pid WHERE NOT l.granted AND a.datname = current_database()) THEN \
                 RAISE EXCEPTION 'no waiter'; END IF; END $$",
            )
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        owner.script("COMMIT").await
    };
    let (swept, committed) = tokio::join!(
        sweep_sessions(&tx, &config, SystemTime::now(), 2),
        tokio::time::timeout(Duration::from_secs(10), renew)
    );
    committed??;
    assert_eq!(
        swept?,
        SweptPage {
            deleted: 1,
            full: true
        }
    );
    tx.commit().await?;
    Ok(())
}
