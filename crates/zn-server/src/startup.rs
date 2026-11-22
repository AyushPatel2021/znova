//! Checks that refuse to serve with an unsafe database setup, and the background watch on the pool.
//!
//! - [`check_isolation`]: the application role must not reach a control table in any way (`ZN-H434`),
//!   and the control connection must read the host table.
//! - [`check_pool`]: the request pool connects as the configured application role, which is neither
//!   a superuser nor `BYPASSRLS`, so row-level security applies (`ZN-H435`).
//! - [`watch_sessions`]: every [`SESSION_PROBE_EVERY`], idle pooled connections are probed for a
//!   session-level tenant setting (`ZN-S325`); one found marks the process unsafe, and readiness
//!   answers `503` from then on so it is taken out of service.

use std::time::Duration;

use tokio::task::JoinHandle;
use zn_sql::control::Control;
use zn_sql::ddl::AppRole;
use zn_sql::{Db, DbError};

use crate::StartError;
use crate::state::AppState;

/// How often [`watch_sessions`] probes the pool.
pub const SESSION_PROBE_EVERY: Duration = Duration::from_secs(60);

/// Refuses to go on when `app_role` holds any privilege on a control table (itself or through a role
/// it may switch to): a request could then list other tenants. Also proves the control connection
/// reads the host table. Checked at every start, after the framework migrations.
///
/// # Errors
/// `ZN-H434`, or the database error of the check (`42501` when the control role cannot read hosts).
pub async fn check_isolation(control: &Control, app_role: &AppRole) -> Result<(), StartError> {
    control
        .check_hosts_readable()
        .await
        .map_err(StartError::Db)?;
    if control
        .role_reaches_control_tables(app_role.ident())
        .await
        .map_err(StartError::Db)?
    {
        return Err(StartError::Exposed(app_role.ident().as_str().to_owned()));
    }
    Ok(())
}

/// Refuses a request pool that row-level security would not filter: another role than `app_role`, a
/// superuser, a `BYPASSRLS` role, or a connection that logged in as another role and switched to it
/// (a superuser login could switch back).
///
/// # Errors
/// `ZN-H435`, or the database error of the check.
pub async fn check_pool(db: &Db, app_role: &AppRole) -> Result<(), StartError> {
    let role = db.role().await.map_err(StartError::Db)?;
    let expected = app_role.ident().as_str();
    let problem = if role.session != role.name {
        Some(format!(
            "it logs in as {:?} and switches to {:?}; connect as the application role itself",
            role.session, role.name
        ))
    } else if role.name != expected {
        Some(format!(
            "it connects as {:?}, not ZN_APP_ROLE {expected:?}",
            role.name
        ))
    } else if role.superuser {
        Some(format!("{:?} is a superuser", role.name))
    } else if role.bypass_rls {
        Some(format!("{:?} has BYPASSRLS", role.name))
    } else {
        None
    };
    match problem {
        Some(p) => Err(StartError::PoolRole(p)),
        None => Ok(()),
    }
}

/// One probe of the pool: marks `state` unsafe when a connection carries a session tenant.
pub async fn probe_sessions(state: &AppState) {
    match state.db().check_no_session_tenant().await {
        Ok(()) => {}
        Err(e @ DbError::SessionTenant(_)) => {
            tracing::error!(error = %e, "a pooled connection carries a session tenant; not ready from now on");
            state.mark_unsafe();
        }
        Err(e) => tracing::warn!(error = %e, "the session probe failed"),
    }
}

/// Probes the pool every `every` until aborted.
#[must_use]
pub fn watch_sessions(state: AppState, every: Duration) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            probe_sessions(&state).await;
        }
    })
}
