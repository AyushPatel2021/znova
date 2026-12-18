//! The held tenants refreshed while serving (docs/decisions.md 7.1 "Held tenants listed across
//! tenants", CLAUDE.md rules 17 and 19), against Postgres 18 as `zn_app`:
//!
//! 1. a hold an install run writes while the server serves refuses the tenant on every channel
//!    after one refresh, without a restart; a released hold still refuses it; the hold removed, the
//!    tenant is admitted again; each refresh sends one statement whatever the number of tenants;
//! 2. a refresh that fails keeps the last holds (it never admits a held tenant on an error), and
//!    after `STALE_AFTER` failures in a row readiness answers `503` until a refresh succeeds;
//! 3. the background watch picks a hold up on its own;
//! 4. `sql-0004-held-tenants` upgrades a database migrated without it, with a hold in place: exactly
//!    that migration, a second run applies nothing, the start check passes and the hold is listed;
//!    the listing's table is the install executor's.
mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::{ACME, BETA, Result, Server, USER, app_role, control_role};
use zn_server::admission::tenant_admission;
use zn_server::holds::{self, Change, STALE_AFTER};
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
    let (change, sent) = measure(holds::refresh(&s.state, DEADLINE)).await;
    Budget {
        statements: 1,
        round_trips: 1,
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
        assert_eq!(
            change
                .held
                .iter()
                .map(|h| (h.tenant, h.code.as_str()))
                .collect::<Vec<_>>(),
            [(s.acme, "ZN-M090")]
        );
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
        s.owner(
            "INSERT INTO zn_tenant_hold (tenant_id, code, message) \
             SELECT 1000000 + g, 'ZN-M089', 'm' FROM generate_series(1, 500) AS g",
        )
        .await?;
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
        for n in 1..=STALE_AFTER {
            let failed = holds::refresh(&s.state, DEADLINE).await;
            let e = failed.err().map_or_else(String::new, |e| e.to_string());
            assert!(
                e.starts_with("ZN-H505: the held tenants could not be read (")
                    && e.contains("42501"),
                "{e}"
            );
            assert_eq!(read(&s, ACME).await?, held(), "failure {n} keeps the hold");
            let readiness = ready(&s).await?;
            if n < STALE_AFTER {
                assert_eq!(readiness.0, StatusCode::OK, "failure {n}");
            } else {
                assert_eq!(
                    readiness,
                    (StatusCode::SERVICE_UNAVAILABLE, "ZN-H420".to_owned()),
                    "stale after {n} failures in a row"
                );
            }
        }
        let stats = s.state.hold_stats();
        assert_eq!(
            (stats.held, stats.refreshes, stats.failures, stats.failing),
            (1, 1, u64::from(STALE_AFTER), STALE_AFTER)
        );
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

#[test]
fn the_held_listing_upgrades_a_database_with_a_hold_in_place() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let lists = hold_lists()?;
        let (previous, held) = lists.split_at(lists.len() - 1);
        zn_server::migrate::run(s.db.owner_url(), previous).await?;
        s.owner(&hold_row(s.acme, "ZN-M089")).await?;
        let applied = zn_server::migrate::run(s.db.owner_url(), &lists).await?;
        assert_eq!(applied, [zn_sql::across::HELD_MIGRATION]);
        assert_eq!(held[0][0].id, "sql-0004-held-tenants");
        assert_eq!(
            zn_server::migrate::run(s.db.owner_url(), &lists).await?,
            Vec::<&str>::new(),
            "a second run applies nothing"
        );
        // The function binds the install executor's table: the two names agree.
        assert_eq!(zn_sql::across::HOLD_TABLE, zn_install::schema::HOLD_TABLE);
        zn_server::startup::check_across_role(s.db.db(), &across_role()?).await?;
        let listed = holds::read(s.db.db()).await?;
        assert_eq!(
            listed
                .iter()
                .map(|h| (h.tenant, h.code.as_str()))
                .collect::<Vec<_>>(),
            [(s.acme, "ZN-M089")]
        );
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
