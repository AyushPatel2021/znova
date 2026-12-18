//! The held tenants refreshed while serving (docs/decisions.md 7.1 "Held tenants listed across
//! tenants", CLAUDE.md rules 17 and 19), against Postgres 18 as `zn_app`:
//!
//! 1. a hold an install run writes while the server serves refuses the tenant on every channel
//!    after one refresh, without a restart; a released hold still refuses it; the hold removed, the
//!    tenant is admitted again; each refresh sends one statement whatever the number of tenants;
//! 2. a refresh that fails keeps the last holds (it never admits a held tenant on an error); a
//!    failure on a young view leaves readiness alone, and once the view is older than
//!    `STALE_INTERVALS` intervals readiness answers `503` until a refresh succeeds;
//! 3. the background watch picks a hold up on its own;
//! 4. more held tenants than one page: 10,001 held all come back in two statements, and so do
//!    exactly 10,000 (a full page asks once more);
//! 5. `sql-0004-held-tenants` upgrades a database migrated by the release before it, the real
//!    lists of `migrate::lists` without it, with a hold in place: exactly that migration, a second
//!    run applies nothing, the start check passes and the hold is listed; the listing's table is the
//!    install executor's.
mod common;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::{ACME, BETA, Result, Server, USER, app_role, control_role, control_url};
use zn_server::admission::tenant_admission;
use zn_server::config::Config;
use zn_server::holds::{self, Change, STALE_INTERVALS};
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_sql::query::TenantId;
use zn_testkit::{Budget, measure};

const DEADLINE: Duration = Duration::from_secs(10);

fn across_role() -> Result<AppRole> {
    Ok(AppRole::new(zn_sql::Ident::new(
        zn_sql::across::DEFAULT_ACROSS_ROLE,
    )?)?)
}

/// The lists the test server lacks for the holds, in the start's order: the install executor's
/// tables, the queue and its listings (so the start's across role check passes) and the held
/// tenants' listing.
fn hold_lists() -> Result<Vec<Vec<FrameworkMigration>>> {
    let app = app_role()?;
    let across = across_role()?;
    Ok(vec![
        zn_install::framework_migrations(&app)?,
        zn_jobs::framework_migrations(&app)?,
        zn_sql::across::framework_migrations(&app, &across)?,
        zn_sql::across::held_migrations(&app, &across)?,
    ])
}

async fn with_holds() -> Result<Server> {
    let s = Server::new().await?;
    zn_server::migrate::run(s.db.owner_url(), &hold_lists()?).await?;
    Ok(s)
}

/// The status and code of a read of record 1 of `host`: `404` admitted (there is no record), `503
/// ZN-H426` held.
async fn read(s: &Server, host: &str) -> Result<(StatusCode, String)> {
    let (status, body) = s.get(host, USER, "demo:item", 1).await?;
    Ok((status, body["code"].as_str().unwrap_or_default().to_owned()))
}

fn held() -> (StatusCode, String) {
    (StatusCode::SERVICE_UNAVAILABLE, "ZN-H426".to_owned())
}

fn admitted() -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, "ZN-H406".to_owned())
}

async fn ready(s: &Server) -> Result<(StatusCode, String)> {
    let (status, body) = s
        .call(Method::GET, ACME, "/health/ready", None, None)
        .await?;
    Ok((status, body["code"].as_str().unwrap_or_default().to_owned()))
}

/// One refresh, measured: exactly one statement in one round trip.
async fn refresh(s: &Server, what: &str) -> Result<Change> {
    refresh_in(s, what, 1).await
}

/// One refresh, measured: exactly `statements` statements, one round trip each.
async fn refresh_in(s: &Server, what: &str, statements: u32) -> Result<Change> {
    let (change, sent) = measure(holds::refresh(&s.state, DEADLINE)).await;
    Budget {
        statements,
        round_trips: statements,
    }
    .check(what, sent)?;
    Ok(change?)
}

fn hold_row(tenant: TenantId, code: &str) -> String {
    format!(
        "INSERT INTO zn_tenant_hold (tenant_id, code, message) VALUES ({}, '{code}', \
         'the shipped record k-1 broke a check')",
        tenant.0
    )
}

#[test]
fn a_hold_written_while_serving_is_refused_and_its_removal_admitted_without_restart() -> Result {
    zn_sql::block_on(async {
        let s = with_holds().await?;
        assert_eq!(read(&s, ACME).await?, admitted());
        // An install run in another process holds acme: nothing changes until a refresh.
        s.owner(&hold_row(s.acme, "ZN-M090")).await?;
        assert_eq!(read(&s, ACME).await?, admitted(), "the view read before");
        let change = refresh(&s, "a refresh finding a new hold").await?;
        assert_eq!(change.admitted, []);
        assert_eq!(change.held, [s.acme]);
        assert_eq!(read(&s, ACME).await?, held(), "refused without a restart");
        assert_eq!(read(&s, BETA).await?, admitted(), "the other tenant serves");
        // The job worker asks the same check (`jobs::admitted`): framework work only.
        assert_eq!(
            tenant_admission(&s.state, s.acme).map_err(|r| r.code()),
            Err("ZN-H426")
        );
        assert_eq!(tenant_admission(&s.state, s.beta), Ok(()));
        // An operator's release keeps the tenant refused until a run moves it.
        s.owner("UPDATE zn_tenant_hold SET released_at = now()")
            .await?;
        assert!(
            refresh(&s, "a refresh finding a released hold")
                .await?
                .is_empty()
        );
        assert_eq!(read(&s, ACME).await?, held());
        // The run that moves it deletes the row: admitted again at the next refresh.
        s.owner("DELETE FROM zn_tenant_hold").await?;
        let change = refresh(&s, "a refresh finding the hold gone").await?;
        assert_eq!(change.admitted, [s.acme]);
        assert_eq!(change.held.len(), 0, "{change:?}");
        assert_eq!(read(&s, ACME).await?, admitted());
        assert_eq!(tenant_admission(&s.state, s.acme), Ok(()));
        // 500 more tenants held: still one statement per refresh.
        hold_many(&s, 500).await?;
        let change = refresh(&s, "a refresh with 500 tenants held").await?;
        assert_eq!(change.held.len(), 500);
        assert_eq!(s.state.holds().len(), 500);
        assert_eq!(read(&s, ACME).await?, admitted());
        let stats = s.state.hold_stats();
        assert_eq!(
            (stats.held, stats.refreshes, stats.failures, stats.failing),
            (500, 4, 0, 0)
        );
        Ok(())
    })?
}

#[test]
fn a_failing_refresh_keeps_the_last_holds_and_a_stale_view_is_not_ready() -> Result {
    zn_sql::block_on(async {
        let s = with_holds().await?;
        s.owner(&hold_row(s.acme, "ZN-M130")).await?;
        refresh(&s, "the first refresh").await?;
        assert_eq!(read(&s, ACME).await?, held());
        assert_eq!(ready(&s).await?, (StatusCode::OK, String::new()));
        // The listing fails from now on, and the hold is gone: a refresh that admitted everyone on
        // an error would let acme in.
        let app = app_role()?;
        let app = app.ident().as_str();
        s.owner(&format!(
            "REVOKE EXECUTE ON FUNCTION zn_held_tenants(int8, int4) FROM \"{app}\"; \
             DELETE FROM zn_tenant_hold"
        ))
        .await?;
        // A failure on a young view: the hold stays, readiness stays (a reader lane saturated for a
        // moment must not take every instance out of rotation at once).
        s.state.hold_watch().set_interval(Duration::from_secs(3600));
        let failed = holds::refresh(&s.state, DEADLINE).await;
        let e = failed.err().map_or_else(String::new, |e| e.to_string());
        assert!(
            e.starts_with("ZN-H505: the held tenants could not be read (") && e.contains("42501"),
            "{e}"
        );
        assert_eq!(read(&s, ACME).await?, held(), "a failure keeps the hold");
        assert_eq!(ready(&s).await?, (StatusCode::OK, String::new()));
        // The same view older than `STALE_INTERVALS` intervals while the refreshes fail: stale.
        s.state.hold_watch().set_interval(Duration::from_millis(1));
        tokio::time::sleep(Duration::from_millis(3 * u64::from(STALE_INTERVALS))).await;
        assert!(s.state.hold_watch().stale());
        assert_eq!(
            ready(&s).await?,
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H420".to_owned()),
            "stale"
        );
        assert!(holds::refresh(&s.state, DEADLINE).await.is_err());
        assert_eq!(
            read(&s, ACME).await?,
            held(),
            "a stale view still refuses acme"
        );
        let stats = s.state.hold_stats();
        assert_eq!(
            (stats.held, stats.refreshes, stats.failures, stats.failing),
            (1, 1, 2, 2)
        );
        assert!(stats.age >= Duration::from_millis(3 * u64::from(STALE_INTERVALS)));
        // The listing back: read again, ready again, acme admitted.
        s.owner(&format!(
            "GRANT EXECUTE ON FUNCTION zn_held_tenants(int8, int4) TO \"{app}\""
        ))
        .await?;
        let change = refresh(&s, "the refresh after the failures").await?;
        assert_eq!(change.admitted, [s.acme]);
        assert_eq!(ready(&s).await?, (StatusCode::OK, String::new()));
        assert_eq!(read(&s, ACME).await?, admitted());
        assert_eq!(s.state.hold_stats().failing, 0);
        assert!(!s.state.hold_watch().stale());
        Ok(())
    })?
}

/// Waits until `tenant`'s admission is `want`, at most 30 s (a bound for a broken loop, not a
/// latency claim: the watch refreshes every 50 ms here).
async fn until(s: &Server, tenant: TenantId, want: std::result::Result<(), &str>) -> Result {
    let start = Instant::now();
    loop {
        let now = tenant_admission(&s.state, tenant).map_err(|r| r.code());
        if now == want {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(30) {
            return Err(format!("still {now:?}, waiting for {want:?}").into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn the_background_watch_picks_up_a_hold_and_its_removal() -> Result {
    zn_sql::block_on(async {
        let s = with_holds().await?;
        let watch = holds::watch(s.state.clone(), Duration::from_millis(50));
        let checks = async {
            s.owner(&hold_row(s.beta, "ZN-M160")).await?;
            until(&s, s.beta, Err("ZN-H426")).await?;
            s.owner("DELETE FROM zn_tenant_hold").await?;
            until(&s, s.beta, Ok(())).await?;
            Result::Ok(())
        }
        .await;
        watch.abort();
        checks?;
        assert!(s.state.hold_stats().refreshes >= 2);
        Ok(())
    })?
}

/// Holds `count` tenants that are not served (ids from 1,000,001), in one statement.
async fn hold_many(s: &Server, count: u32) -> Result {
    s.owner(&format!(
        "INSERT INTO zn_tenant_hold (tenant_id, code, message) \
         SELECT 1000000 + g, 'ZN-M089', 'm' FROM generate_series(1, {count}) AS g"
    ))
    .await
}

#[test]
fn more_held_tenants_than_one_page_all_come_back_in_two_statements() -> Result {
    zn_sql::block_on(async {
        let s = with_holds().await?;
        let page = zn_sql::across::MAX_HELD_LIMIT;
        // Exactly one page: the full page asks once more, for nothing.
        hold_many(&s, page).await?;
        let change = refresh_in(&s, "a refresh with exactly one full page held", 2).await?;
        assert_eq!(change.held.len(), page as usize);
        // One more than a page: every tenant back, the last one on the second page.
        s.owner(&hold_row(s.acme, "ZN-M089")).await?;
        let change = refresh_in(&s, "a refresh with one more than a page held", 2).await?;
        assert_eq!(change.held, [s.acme]);
        assert_eq!(s.state.holds().len(), page as usize + 1);
        assert_eq!(s.state.hold_stats().held, page as usize + 1);
        assert_eq!(
            read(&s, ACME).await?,
            held(),
            "the tenant on the second page"
        );
        assert_eq!(read(&s, BETA).await?, admitted());
        let listed = holds::read(s.db.db()).await?;
        assert_eq!(listed.len(), page as usize + 1);
        assert_eq!(listed.first(), Some(&s.acme), "tenant order");
        assert_eq!(listed.last(), Some(&TenantId(1_000_000 + i64::from(page))));
        Ok(())
    })?
}

/// The configuration of `s`'s database, for `migrate::lists`.
fn config(s: &Server) -> Result<Config> {
    let vars: HashMap<&str, String> = [
        ("ZN_DATABASE_URL", s.db.app_url().to_owned()),
        ("ZN_ADMIN_DATABASE_URL", s.db.owner_url().to_owned()),
        ("ZN_CONTROL_DATABASE_URL", control_url(&s.db)?),
        ("ZN_MODULE_PATH", env!("CARGO_MANIFEST_DIR").to_owned()),
        ("ZN_APP_ROLE", app_role()?.ident().as_str().to_owned()),
        (
            "ZN_CONTROL_ROLE",
            control_role()?.ident().as_str().to_owned(),
        ),
    ]
    .into_iter()
    .collect();
    Ok(Config::from_vars(|k| vars.get(k).cloned())?)
}

#[test]
fn the_held_listing_upgrades_a_database_with_a_hold_in_place() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // The release before: the real lists in the real order, without the held listing.
        let lists = zn_server::migrate::lists(&config(&s)?)?;
        let previous: Vec<Vec<_>> = lists
            .iter()
            .map(|list| {
                list.iter()
                    .filter(|m| m.id != zn_sql::across::HELD_MIGRATION)
                    .cloned()
                    .collect()
            })
            .collect();
        assert_eq!(
            zn_server::migrate::ids(&lists).len(),
            zn_server::migrate::ids(&previous).len() + 1,
            "the held listing is in the lists once"
        );
        zn_server::migrate::run(s.db.owner_url(), &previous).await?;
        s.owner(&hold_row(s.acme, "ZN-M089")).await?;
        let applied = zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        assert_eq!(applied, [zn_sql::across::HELD_MIGRATION]);
        assert_eq!(zn_sql::across::HELD_MIGRATION, "sql-0004-held-tenants");
        assert_eq!(
            zn_server::migrate::run(s.db.owner_url(), &lists).await?,
            Vec::<&str>::new(),
            "a second run applies nothing"
        );
        // The function binds the install executor's table: the two names agree.
        assert_eq!(zn_sql::across::HOLD_TABLE, zn_install::schema::HOLD_TABLE);
        zn_server::startup::check_across_role(s.db.db(), &across_role()?, false).await?;
        assert_eq!(holds::read(s.db.db()).await?, [s.acme]);
        // The control role, which may list tenants, still cannot call it.
        let control = control_role()?;
        let control = control.ident().as_str();
        s.owner(&format!(
            "DO $zn$ BEGIN IF has_function_privilege('{control}', \
             'zn_held_tenants(int8, int4)', 'EXECUTE') THEN \
             RAISE EXCEPTION 'the control role may list holds'; END IF; END $zn$"
        ))
        .await?;
        Ok(())
    })?
}
