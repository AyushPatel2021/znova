//! Suspended tenants are refused through the one admission check (docs/decisions.md 7.1 "Suspended
//! tenants listed while serving", CLAUDE.md rules 9, 17 and 19), against Postgres 18:
//!
//! 1. the start's read and every refresh send one statement; a tenant suspended in another process
//!    while its host is still cached is refused at the next refresh, and on a request route it
//!    answers exactly what a host nobody serves answers (status, code and body); made active again,
//!    it is served after the next refresh;
//! 2. a failing refresh keeps the last view (`ZN-H512`), so no suspended tenant is admitted on an
//!    error; a view stale past its intervals takes readiness down until a refresh succeeds;
//! 3. a full page of suspended tenants asks once more: 10,000 in two statements;
//! 4. the background watch picks a suspension up on its own;
//! 5. `server-0004-suspended-index` builds the partial index the read uses, and a second run
//!    applies nothing;
//! 6. a start whose read fails is refused (`ZN-H512`), never served with an empty view.
mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use common::{ACME, Result, Server, USER, control_role};
use serde_json::{Value as Json, json};
use zn_server::admission::{Refused, tenant_admission};
use zn_server::suspended::{self, Change};
use zn_sql::control::MAX_SUSPENDED_LIMIT;
use zn_testkit::{Budget, measure};

const DEADLINE: Duration = Duration::from_secs(10);

const ONE: Budget = Budget {
    statements: 1,
    round_trips: 1,
};

/// The test server with the suspended tenants' index migrated and read once, as a start does.
async fn with_suspensions() -> Result<Server> {
    let s = Server::new().await?;
    let applied =
        zn_server::migrate::run(s.db.owner_url(), &[zn_server::migrate::suspended_index()?])
            .await?;
    assert_eq!(applied, ["server-0004-suspended-index"]);
    let (read, sent) = measure(suspended::start(&s.state, DEADLINE)).await;
    ONE.check("the start's read", sent)?;
    assert_eq!(read?, 0);
    Ok(s)
}

/// One refresh in one statement.
async fn refresh(s: &Server, what: &str) -> Result<Change> {
    let (change, sent) = measure(suspended::refresh(&s.state, DEADLINE)).await;
    ONE.check(what, sent)?;
    Ok(change?)
}

async fn set_status(s: &Server, status: &str) -> Result {
    s.owner(&format!(
        "UPDATE zn_tenant SET status = '{status}' WHERE id = {}",
        s.acme.0
    ))
    .await
}

/// The status and body of a read of record 1 at `host`, without the request id every error answer
/// carries (a fresh one each time).
async fn read(s: &Server, host: &str) -> Result<(StatusCode, Json)> {
    let (status, mut body) = s.get(host, USER, "demo:item", 1).await?;
    let id = body.as_object_mut().and_then(|o| o.remove("request"));
    assert!(
        id.as_ref()
            .and_then(Json::as_str)
            .is_some_and(|r| r.len() == 32),
        "{id:?}"
    );
    Ok((status, body))
}

#[test]
fn a_suspended_tenant_answers_like_a_missing_one_and_comes_back_after_one_refresh() -> Result {
    zn_sql::block_on(async {
        let s = with_suspensions().await?;
        let (status, body) = read(&s, ACME).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["code"], "ZN-H406", "served: {body}");
        let missing = read(&s, "nobody.test").await?;
        assert_eq!(missing.0, StatusCode::NOT_FOUND);
        assert_eq!(missing.1["code"], "ZN-H404");
        // Another process suspends acme; its host stays cached (no host change refresh here), so
        // only the admission view stands between it and a request.
        set_status(&s, "suspended").await?;
        let change = refresh(&s, "the suspension").await?;
        assert_eq!(change.suspended, [s.acme]);
        assert_eq!(
            tenant_admission(&s.state, s.acme),
            Err(Refused::Suspended(s.acme))
        );
        assert_eq!(
            read(&s, ACME).await?,
            missing,
            "a suspended tenant answers exactly like a host nobody serves"
        );
        // Made active again: served after the next refresh.
        set_status(&s, "active").await?;
        let change = refresh(&s, "the resumption").await?;
        assert_eq!(change.resumed, [s.acme]);
        assert_eq!(tenant_admission(&s.state, s.acme), Ok(()));
        let (status, body) = read(&s, ACME).await?;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::NOT_FOUND, &json!("ZN-H406"))
        );
        let nothing = refresh(&s, "nothing changed").await?;
        assert!(nothing.is_empty(), "{nothing:?}");
        let counted = s.state.suspended_stats();
        assert_eq!(
            (
                counted.suspended,
                counted.refreshes,
                counted.failures,
                counted.failing
            ),
            (0, 4, 0, 0)
        );
        Ok(())
    })?
}

#[test]
fn a_failing_refresh_keeps_the_view_and_a_stale_view_is_not_ready() -> Result {
    zn_sql::block_on(async {
        let s = with_suspensions().await?;
        set_status(&s, "suspended").await?;
        refresh(&s, "the suspension").await?;
        let control = control_role()?;
        let control = control.ident().as_str();
        // The read fails from now on, and acme is active again: a refresh that admitted everyone
        // on an error would let it in.
        s.owner(&format!(
            "REVOKE SELECT ON zn_tenant FROM \"{control}\"; \
             UPDATE zn_tenant SET status = 'active' WHERE id = {}",
            s.acme.0
        ))
        .await?;
        s.state
            .suspended_watch()
            .set_interval(Duration::from_secs(3600));
        let e = suspended::refresh(&s.state, DEADLINE)
            .await
            .err()
            .map_or_else(String::new, |e| e.to_string());
        assert!(
            e.starts_with("ZN-H512: the suspended tenants could not be read (")
                && e.contains("42501"),
            "{e}"
        );
        assert_eq!(
            tenant_admission(&s.state, s.acme),
            Err(Refused::Suspended(s.acme)),
            "a failure keeps the view"
        );
        let ready = || s.call(Method::GET, ACME, "/health/ready", None, None);
        assert_eq!(ready().await?.0, StatusCode::OK, "a young view stays ready");
        // The same view older than its intervals while the refreshes fail: stale, not ready.
        s.state
            .suspended_watch()
            .set_interval(Duration::from_millis(1));
        tokio::time::sleep(Duration::from_millis(
            3 * u64::from(zn_server::holds::STALE_INTERVALS),
        ))
        .await;
        assert!(s.state.suspended_watch().stale());
        let (status, mut body) = ready().await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        body.as_object_mut().map(|o| o.remove("request"));
        assert_eq!(body, json!({"code": "ZN-H420", "message": "not ready"}));
        s.owner(&format!("GRANT SELECT ON zn_tenant TO \"{control}\""))
            .await?;
        let change = refresh(&s, "the refresh after the failure").await?;
        assert_eq!(change.resumed, [s.acme]);
        assert!(!s.state.suspended_watch().stale());
        assert_eq!(ready().await?.0, StatusCode::OK);
        let counted = s.state.suspended_stats();
        assert_eq!((counted.failures, counted.failing), (1, 0));
        Ok(())
    })?
}

#[test]
fn a_full_page_of_suspended_tenants_asks_once_more() -> Result {
    zn_sql::block_on(async {
        let s = with_suspensions().await?;
        s.owner(&format!(
            "INSERT INTO zn_tenant (name, status) SELECT 't' || g, 'suspended' \
             FROM generate_series(1, {MAX_SUSPENDED_LIMIT}) AS g"
        ))
        .await?;
        let (change, sent) = measure(suspended::refresh(&s.state, DEADLINE)).await;
        Budget {
            statements: 2,
            round_trips: 2,
        }
        .check("a full page and the empty one after it", sent)?;
        assert_eq!(change?.suspended.len(), MAX_SUSPENDED_LIMIT as usize);
        assert_eq!(s.state.suspended().len(), MAX_SUSPENDED_LIMIT as usize);
        assert_eq!(tenant_admission(&s.state, s.acme), Ok(()));
        // One more, 10,001: a full page and a page of one, still two statements.
        s.owner("INSERT INTO zn_tenant (name, status) VALUES ('one more', 'suspended')")
            .await?;
        let (change, sent) = measure(suspended::refresh(&s.state, DEADLINE)).await;
        Budget {
            statements: 2,
            round_trips: 2,
        }
        .check("a full page and a page of one", sent)?;
        assert_eq!(change?.suspended.len(), 1);
        assert_eq!(s.state.suspended().len(), MAX_SUSPENDED_LIMIT as usize + 1);
        Ok(())
    })?
}

#[test]
fn the_background_watch_picks_up_a_suspension() -> Result {
    zn_sql::block_on(async {
        let s = with_suspensions().await?;
        let watch = suspended::watch(s.state.clone(), Duration::from_millis(100), DEADLINE);
        set_status(&s, "suspended").await?;
        let started = Instant::now();
        while tenant_admission(&s.state, s.acme).is_ok() && started.elapsed() < DEADLINE {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        watch.abort();
        assert_eq!(
            tenant_admission(&s.state, s.acme),
            Err(Refused::Suspended(s.acme))
        );
        Ok(())
    })?
}

#[test]
fn the_index_migration_applies_once() -> Result {
    zn_sql::block_on(async {
        let s = with_suspensions().await?;
        let again =
            zn_server::migrate::run(s.db.owner_url(), &[zn_server::migrate::suspended_index()?])
                .await?;
        assert!(again.is_empty(), "{again:?}");
        Ok(())
    })?
}

#[test]
fn a_start_that_cannot_read_the_suspended_tenants_is_refused() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        let control = control_role()?;
        let control = control.ident().as_str();
        s.owner(&format!("REVOKE SELECT ON zn_tenant FROM \"{control}\""))
            .await?;
        let failed = suspended::start(&s.state, DEADLINE).await;
        s.owner(&format!("GRANT SELECT ON zn_tenant TO \"{control}\""))
            .await?;
        let Err(e) = failed else {
            return Err("the start read the suspended tenants without the grant".into());
        };
        let refused = zn_server::StartError::Suspended(e).to_string();
        assert!(
            refused.starts_with("ZN-H512: the suspended tenants could not be read (")
                && refused
                    .ends_with("); refused, since a suspended tenant could not be told apart"),
            "{refused}"
        );
        Ok(())
    })?
}
