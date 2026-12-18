//! Health checks for load balancers and orchestrators; they need no tenant and no sign-in.
//!
//! - `GET /health/live`: the process answers (`200 {"status": "live"}`).
//! - `GET /health/ready`: one pooled reader and the control connection answer, the background
//!   session probe has not marked the pool unsafe, not every tenant is held
//!   ([`crate::admission`]), and the held tenants' view is not stale (the last refresh failed and
//!   the view is older than [`crate::holds::STALE_INTERVALS`] refresh intervals)
//!   (`200 {"status": "ready"}`); otherwise `503 ZN-H420`.
//!   Two round trips, cheap enough for frequent probes. Ready but with a partitioned framework
//!   table short of a partition for the next month ([`crate::partitions`]), it answers
//!   `200 {"status": "degraded", ...}`: a shortage hits every instance at once, so a `503` would take
//!   them all out of rotation together; the headroom gauge alerts instead (docs/decisions.md 7.7).

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::json;

use crate::error::{ApiError, code, json as respond};
use crate::state::AppState;

pub async fn live() -> Response {
    respond(StatusCode::OK, &json!({"status": "live"}))
}

pub async fn ready(State(state): State<AppState>) -> Response {
    let holds = state.holds();
    if holds.every_tenant() {
        tracing::error!(held = holds.len(), "not ready: every tenant is held");
        let body = ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            code::UNAVAILABLE,
            format!("not ready: every tenant ({}) is held", holds.len()),
        )
        .body();
        return respond(StatusCode::SERVICE_UNAVAILABLE, &body);
    }
    if state.hold_watch().stale() {
        // Logged by the refresh when it turned stale; taken out of rotation rather than serving
        // on an old view of the holds (docs/decisions.md 7.1 "Held tenants listed across tenants").
        let body = ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            code::UNAVAILABLE,
            "not ready: the held tenants could not be read",
        )
        .body();
        return respond(StatusCode::SERVICE_UNAVAILABLE, &body);
    }
    let checked = if state.is_unsafe() {
        Err("the pool was found unsafe".to_owned())
    } else {
        match state.db().ping().await {
            Ok(()) => state.control().ping().await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    };
    match checked {
        Ok(()) if state.headroom().degraded() => respond(
            StatusCode::OK,
            &json!({
                "status": "degraded",
                "reason": "partition headroom under one month: run zn maintain",
            }),
        ),
        Ok(()) => respond(StatusCode::OK, &json!({"status": "ready"})),
        Err(e) => {
            tracing::warn!(error = %e, "not ready");
            let body = ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                code::UNAVAILABLE,
                "not ready: the database does not answer",
            )
            .body();
            respond(StatusCode::SERVICE_UNAVAILABLE, &body)
        }
    }
}
