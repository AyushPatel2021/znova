//! `POST /models/{model}/records/{id}/password` with `{password}`: sets the password of a
//! principal record (docs/decisions.md 7.1). The credential takes the record's login (normalised) and
//! is created when the user has none; another credential of the tenant holding that login is
//! `409 ZN-A517`. The caller must be an account-wide administrator: the update right on the principal
//! model with no record rule narrowing it (`403 ZN-A616` otherwise, before any database work;
//! docs/decisions.md 7.9 "Administrator means may update that user"). On the caller's own record it
//! sets only the first password after the operator's setup (`zn tenant create`, `zn tenant token
//! --reset-password`: the credential is marked setup, 7.1 "First user of a tenant"); otherwise `403
//! ZN-A617`, nothing changed, before any hash, since a user's own change asks for the current one; an
//! own set never creates a credential. Each set leaves one log line, each refusal one warning, naming
//! only the tenant, the actor and the target (integers).
//!
//! The write holds the user's record and checks that it still has the login read here, so a user
//! deleted or given another login while the password was hashed is `503 ZN-A515`, nothing changed
//! (docs/decisions.md 7.1 "Sign-in and the credential link").
//!
//! The password passes the length and strength rules (`422 ZN-A509`, `ZN-A621`, pointer
//! `/password`; the request's host is a context word) and the breached list (`422 ZN-A620`; `503
//! ZN-A622` while no verified list answers, `503 ZN-A626` past `ZN_BREACHED_TIMEOUT_MS`: never set
//! unchecked; docs/decisions.md 7.9). The check sends no statement. A signed-in caller sets at most
//! `ZN_AUTH_PASSWORD_SETS_PER_MINUTE` passwords, whoever the target (`429 ZN-A504` with
//! `Retry-After`, the code a sign-in past its limit answers; docs/decisions.md 7.9 "Password sets
//! per user").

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
    // Access before anything about the model's kind: one the caller may not update answers like a
    // missing one, principal or not.
    let scope = scope(&state, &caller, model, Operation::Update, None)?;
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
    admin_gate(&scope.rows).inspect_err(|e| refused(&caller, id, e.code))?;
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
    let own = caller.user == Some(id);
    let set = if own {
        passwords
            .set_own(caller.tenant(), id, login, password, &by)
            .await
    } else {
        passwords
            .set(caller.tenant(), id, login, password, &by)
            .await
            .map(|()| true)
    };
    // A user past their password sets (`429 ZN-A504`, before any check, read or hash) is logged
    // like every refusal.
    if let Err(e @ zn_auth::AuthError::TooManySets { .. }) = &set {
        refused(&caller, id, e.code());
    }
    if !set.map_err(|e| password_error(&e))? {
        let e = own_refused();
        refused(&caller, id, e.code);
        return Err(e);
    }
    if own {
        tracing::info!(
            tenant = caller.tenant().0,
            actor = caller.user,
            target = id,
            "a user replaced the setup password with their own"
        );
    } else {
        tracing::info!(
            tenant = caller.tenant().0,
            actor = caller.user,
            target = id,
            "an administrator set a user's password"
        );
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The answer for a password the sign-in machinery refused: the rules point at `/password`; a
/// breached list not ready or too slow is `503` with its own code (the path never reaches the
/// client), a user changed meanwhile `503 ZN-A515`, everything else as [`auth_error`].
fn password_error(e: &zn_auth::AuthError) -> ApiError {
    use zn_auth::AuthError as A;
    match e {
        A::WeakPassword(_) | A::GuessablePassword(_) | A::BreachedPassword => {
            auth_error(e).at("/password")
        }
        A::BreachedList(_) | A::BreachedTimeout | A::Contention => {
            let why = if matches!(e, A::Contention) {
                "the user or their credential changed meanwhile"
            } else {
                "breached list"
            };
            tracing::warn!(code = e.code(), error = %e, "password not set: {why}");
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

// ── account-wide administrators only | hardening ──

/// Refuses a caller whose update right on the principal model is narrowed by a record rule (`rows`,
/// from the compiler's scope: [`Cond::True`] only for an account-wide administrator). It reads no
/// database and does not depend on the record, so nothing tells an existing user from a missing one.
fn admin_gate(rows: &Cond) -> Result<(), ApiError> {
    if !crate::caller::administers(Some(rows)) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            code::PASSWORD_ADMIN,
            "only an account-wide administrator sets a user's password",
        )
        .fix("ask an administrator whose update right on users is not narrowed by a record rule"));
    }
    Ok(())
}

/// `403 ZN-A617`: the caller's own password, past the setup one, is not set through this route.
fn own_refused() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        code::OWN_PASSWORD,
        "your own password is changed with the current one, not through this route",
    )
    .fix("ask another administrator, or the operator (`zn tenant token --reset-password`)")
}

/// The warning of a refused set: integers only, so probing shows without anything secret.
fn refused(caller: &Caller, target: i64, code: &'static str) {
    tracing::warn!(
        tenant = caller.tenant().0,
        actor = caller.user,
        target,
        code,
        "a password set was refused"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_sql::query::CmpOp;

    #[test]
    fn too_many_sets_answers_429_with_retry_after() {
        let e = password_error(&zn_auth::AuthError::TooManySets {
            retry_after: std::time::Duration::from_millis(2500),
        });
        assert_eq!(
            (e.status, e.code),
            (StatusCode::TOO_MANY_REQUESTS, "ZN-A504")
        );
        assert_eq!(e.retry_after, Some(std::time::Duration::from_secs(3)));
        assert!(e.message.contains("password changes"), "{}", e.message);
    }

    #[test]
    fn an_account_wide_administrator_passes() {
        assert!(admin_gate(&Cond::True).is_ok());
    }

    #[test]
    fn a_narrowed_update_right_is_refused() -> Result<(), ApiError> {
        let own = Cond::Cmp {
            col: super::super::sys("id")?,
            op: CmpOp::Eq,
            value: Value::Int(3),
        };
        // A rule naming the caller, one letting nothing through, and one beside a company rule.
        for rows in [own.clone(), Cond::False, Cond::And(vec![Cond::True, own])] {
            let e = admin_gate(&rows).err();
            assert_eq!(
                e.map(|e| (e.status, e.code)),
                Some((StatusCode::FORBIDDEN, code::PASSWORD_ADMIN)),
                "{rows:?}"
            );
        }
        Ok(())
    }
}
