//! Startup refusals and the background watch, against roles and database settings arranged as the
//! owner: an application role that could `SET ROLE` to an owner, or owns a table itself, never serves;
//! a session tenant set on new connections is found by the probe and takes the process out of
//! service.
mod common;

use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use common::{ACME, Result, Server, err};
use serde_json::Value as Json;
use tower::ServiceExt;
use zn_server::state::AppState;
use zn_sql::control::Control;
use zn_sql::ddl::AppRole;
use zn_sql::{Db, DbConfig, Ident};

/// The connection string of `role` for the test database: its application one with the user swapped.
fn url_as(s: &Server, role: &str) -> Result<String> {
    let app = format!("user={}", common::app_role()?.ident().as_str());
    if !s.db.app_url().contains(&app) {
        return Err(format!("no {app} in the application connection string").into());
    }
    Ok(s.db.app_url().replacen(&app, &format!("user={role}"), 1))
}

/// Why `check_pool` refuses `role` connected as itself, or `None` when it passes.
async fn refusal(s: &Server, role: &str) -> Result<Option<String>> {
    let db = Db::connect(&DbConfig::new(url_as(s, role)?)).await?;
    let app = AppRole::new(Ident::new(role)?)?;
    Ok(zn_server::startup::check_pool(&db, &app)
        .await
        .err()
        .map(|e| e.to_string()))
}

#[test]
fn an_app_role_that_could_switch_to_an_owner_never_serves() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        // Roles are cluster-wide: name them after this test's database, and drop them at the end.
        let login = format!("{}_login", s.db.name());
        let owner = format!("{}_owner", s.db.name());
        s.owner(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT; \
             CREATE ROLE \"{owner}\" NOLOGIN; \
             CREATE TABLE zn_t_owned (x int); ALTER TABLE zn_t_owned OWNER TO \"{owner}\""
        ))
        .await?;
        let checks = async {
            assert_eq!(refusal(&s, &login).await?, None, "a plain role serves");
            s.owner(&format!(
                "GRANT \"{owner}\" TO \"{login}\" WITH INHERIT FALSE, SET TRUE"
            ))
            .await?;
            let member = refusal(&s, &login).await?;
            assert!(
                member.as_deref().is_some_and(|m| m.starts_with("ZN-H435")
                    && m.contains("is a member of")
                    && m.contains(&owner)),
                "{member:?}"
            );
            s.owner(&format!(
                "REVOKE \"{owner}\" FROM \"{login}\"; ALTER TABLE zn_t_owned OWNER TO \"{login}\""
            ))
            .await?;
            let owns = refusal(&s, &login).await?;
            assert!(
                owns.as_deref()
                    .is_some_and(|m| m.starts_with("ZN-H435") && m.contains("owns")),
                "{owns:?}"
            );
            Result::Ok(())
        }
        .await;
        s.owner(&format!(
            "DROP TABLE zn_t_owned; DROP ROLE \"{login}\"; DROP ROLE \"{owner}\""
        ))
        .await?;
        checks
    })?
}

#[test]
fn a_session_tenant_on_new_connections_takes_the_process_out_of_service() -> Result {
    zn_sql::block_on(async {
        let s = Server::new().await?;
        s.owner(&format!(
            "ALTER DATABASE \"{}\" SET zn.tenant_id = '1'",
            s.db.name()
        ))
        .await?;
        // Connections opened from now on start with the tenant set at session level.
        let db = Db::connect(&DbConfig::new(s.db.app_url().to_owned())).await?;
        let control = Control::connect(&common::control_url(&s.db)?).await?;
        let state = AppState::new(
            db,
            control,
            s.state.registry().clone(),
            Duration::from_secs(30),
            zn_server::admission::Holds::none(),
        );
        let app = zn_server::app(state.clone(), Duration::from_secs(10), 64 * 1024, |r| r);
        let ready = |app: axum::Router| async move {
            let req = Request::builder()
                .method(Method::GET)
                .uri("/health/ready")
                .header(header::HOST, ACME)
                .body(Body::empty())?;
            let response = app.oneshot(req).await?;
            let status = response.status();
            let body: Json =
                serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await?)?;
            Result::Ok((status, body))
        };
        assert_eq!(
            ready(app.clone()).await?.0,
            StatusCode::OK,
            "before the probe"
        );
        zn_server::startup::probe_sessions(&state).await;
        let answer = ready(app).await?;
        assert_eq!(
            err(&answer),
            (StatusCode::SERVICE_UNAVAILABLE, "ZN-H420", None)
        );
        assert!(state.is_unsafe());
        Ok(())
    })?
}
