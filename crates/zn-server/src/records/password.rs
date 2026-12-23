//! `POST /models/{model}/records/{id}/password` with `{password}`: sets the password of a
//! principal record (docs/decisions.md 7.1). The credential takes the record's login (normalised) and
//! is created when the user has none; another credential of the tenant holding that login is
//! `409 ZN-A517`. The caller must be an account-wide administrator: the update right on the principal
//! model with no record rule narrowing it (`403 ZN-A616` otherwise, docs/decisions.md 7.9 "Administrator
//! means may update that user"), and never sets its own password here (`403 ZN-A617`: a user's own
//! change asks for the current one, 7.9). Both refusals come before any database work. Each set leaves
//! one log line naming the tenant, the actor and the target, never the password.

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
    admin_gate(&scope.rows, caller.user, id)?;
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
    passwords
        .set(caller.tenant(), id, login, password)
        .await
        .map_err(|e| match e {
            zn_auth::AuthError::WeakPassword(_) => auth_error(&e).at("/password"),
            _ => auth_error(&e),
        })?;
    tracing::info!(
        tenant = caller.tenant().0,
        actor = caller.user,
        target = id,
        "an administrator set a user's password"
    );
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ── administrators only, never one's own | hardening ──

/// Refuses a caller whose update right on the principal model is narrowed by a record rule
/// (`rows`, from the compiler's scope: [`Cond::True`] only for an account-wide administrator), then a
/// caller (`actor`) setting its own password (`id`). Neither reads the database, and neither depends
/// on the record, so nothing tells an existing user from a missing one.
fn admin_gate(rows: &Cond, actor: Option<i64>, id: i64) -> Result<(), ApiError> {
    if *rows != Cond::True {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            code::PASSWORD_ADMIN,
            "only an account-wide administrator sets a user's password",
        )
        .fix("ask an administrator whose update right on users is not narrowed by a record rule"));
    }
    if actor == Some(id) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            code::OWN_PASSWORD,
            "your own password is not set through this route",
        )
        .fix("ask another administrator, or the operator (`zn tenant token --reset-password`)"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_sql::query::CmpOp;

    fn narrowed() -> Result<Cond, ApiError> {
        Ok(Cond::Cmp {
            col: super::super::sys("id")?,
            op: CmpOp::Eq,
            value: Value::Int(3),
        })
    }

    #[test]
    fn an_account_wide_administrator_sets_another_users_password() {
        assert!(admin_gate(&Cond::True, Some(3), 1).is_ok());
    }

    #[test]
    fn a_narrowed_update_right_is_refused_whatever_the_record() -> Result<(), ApiError> {
        let rows = narrowed()?;
        for (actor, id) in [(Some(3), 1), (Some(3), 3), (Some(3), 999_999), (None, 1)] {
            let e = admin_gate(&rows, actor, id).err();
            assert_eq!(
                e.map(|e| (e.status, e.code)),
                Some((StatusCode::FORBIDDEN, code::PASSWORD_ADMIN)),
                "{actor:?} {id}"
            );
        }
        // A rule that lets nothing through is narrowed too.
        let e = admin_gate(&Cond::False, Some(3), 1).err();
        assert_eq!(e.map(|e| e.code), Some(code::PASSWORD_ADMIN));
        Ok(())
    }

    #[test]
    fn an_administrator_never_sets_its_own_password_here() {
        let e = admin_gate(&Cond::True, Some(3), 3).err();
        assert_eq!(
            e.map(|e| (e.status, e.code)),
            Some((StatusCode::FORBIDDEN, code::OWN_PASSWORD))
        );
    }
}
