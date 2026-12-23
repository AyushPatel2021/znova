//! `POST /models/{model}/records/{id}/password` with `{password}`: sets the password of a
//! principal record (docs/decisions.md 7.1). The credential takes the record's login (normalised) and
//! is created when the user has none; another credential of the tenant holding that login is
//! `409 ZN-A517`. The caller needs update access on the record, like any change to a user.
//!
//! The password passes the length and strength rules (`422 ZN-A509`, `ZN-A621`, pointer
//! `/password`; the request's host is a context word) and the breached list (`422 ZN-A620`; `503
//! ZN-A622` while no verified list answers, `503 ZN-A626` past `ZN_BREACHED_TIMEOUT_MS`: never set
//! unchecked; docs/decisions.md 7.9). The check sends no statement.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value as Json;
use zn_engine::registry::Operation;
use zn_sql::query::{Cond, Select, Value};

use super::apply::auth_error;
use super::{body, col, id_is, model, path_id, root, scope};
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::harden::json_body;
use crate::state::AppState;

fn no_password(model: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        code::NOT_A_USER,
        format!("records of {model:?} have no password"),
    )
    .fix("set the password on a record of the model users sign in with")
}

/// Sets the password; `204`.
pub async fn set(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, id)): Path<(String, String)>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let id = path_id(&id)?;
    let (Some(p), Some(passwords)) = (state.registry().principal(), state.passwords()) else {
        return Err(no_password(&model.id));
    };
    if p.model != model.handle() {
        return Err(no_password(&model.id));
    }
    let json = json_body(&headers, bytes)?;
    let b = body::object(&json, &["password"])?;
    let Some(password) = b.get("password").and_then(Json::as_str) else {
        return Err(ApiError::shape("/password", "password must be a string"));
    };
    let scope = scope(&state, &caller, model, Operation::Update, None)?;
    let Some(login) = model.field(&p.login).and_then(|f| f.column()) else {
        return Err(ApiError::internal("the principal login has no column"));
    };
    let rows = state
        .db()
        .select(&Select {
            tenant: caller.tenant(),
            from: root(model)?,
            columns: vec![col(login)?],
            filter: Cond::And(vec![scope.rows, id_is(id)?]),
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    let Some(row) = rows.first() else {
        return Err(ApiError::no_record(id));
    };
    let Some(Some(Value::Text(login))) = row.first() else {
        return Err(ApiError::internal("the principal login is not text"));
    };
    // The host the tenant layer resolved the tenant by, read the same way (normalised).
    let host = crate::tenant::request_host(uri.authority(), headers.get(axum::http::header::HOST));
    // The change's audit record: `password.set` when the caller sets their own (docs/decisions.md
    // 7.7 "What writes it").
    let by = zn_auth::SetBy {
        actor: caller.user,
        via: zn_sql::audit::Via::named("api").map_err(|e| ApiError::internal(&e.to_string()))?,
        model: &model.id,
        host: host.as_deref(),
    };
    passwords
        .set(caller.tenant(), id, login, password, &by)
        .await
        .map_err(|e| password_error(&e))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The answer for a password the sign-in machinery refused: the rules point at `/password`; a
/// breached list not ready or too slow is `503` with its own code (the path never reaches the
/// client), everything else as [`auth_error`].
fn password_error(e: &zn_auth::AuthError) -> ApiError {
    use zn_auth::AuthError as A;
    match e {
        A::WeakPassword(_) | A::GuessablePassword(_) | A::BreachedPassword => {
            auth_error(e).at("/password")
        }
        A::BreachedList(_) | A::BreachedTimeout => {
            tracing::warn!(code = e.code(), error = %e, "password not set: breached list");
            let answer = ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                e.code(),
                e.public_message(),
            );
            match e.fix() {
                Some(fix) => answer.fix(fix),
                None => answer,
            }
        }
        _ => auth_error(e),
    }
}
