//! Writes: create, update and delete, each in one transaction for the caller's tenant, through the
//! shared write path ([`super::apply::Writer`]) with module logic around it.
//!
//! - Every referenced record must be readable by the caller (`ZN-H411`), checked first.
//! - Update compares the record's version (`ZN-H415`) and bumps it; `updated_at` and `updated_by`
//!   are set by the server, `created_by` on create.
//! - A create may list new child records under a `children` field (docs/decisions.md 2.2): they are
//!   created after the parent in the same transaction, their inverse reference filled by the server,
//!   each checked against the caller's create access on the child model.
//! - After the write the rows must still lie inside the caller's create or update scope, or the
//!   transaction is rolled back with `403 ZN-H403`: a caller cannot write a record out of its own
//!   reach. A broken logic constraint rolls back with `422 ZN-H422`.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as Json, json};
use zn_engine::compile::Scope;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, Model, Operation};
use zn_sql::Tx;

use super::apply::{Draft, Writer, out_of_scope};
use super::body::escape;
use super::changes::{self, Changes, Place};
use super::read::one;
use super::{body, links, model, path_id, scope};
use crate::caller::Caller;
use crate::error::{ApiError, json as respond};
use crate::harden::json_body;
use crate::state::AppState;

/// Commits, or rolls back and fails when a record left its scope.
async fn finish(w: &Writer<'_>, checks: &[(&Model, &Scope, i64)]) -> Result<(), ApiError> {
    for (model, scope, id) in checks {
        if !w.in_scope(model, scope, *id).await? {
            return Err(out_of_scope());
        }
    }
    Ok(())
}

/// The record as the caller now reads it, or just its id when it may write but not read it, with
/// the `more` of its related lists (a list longer than `ZN_RELATED_PAGE_MAX` continues there).
async fn answer(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    id: i64,
    status: StatusCode,
) -> Result<Response, ApiError> {
    let (record, more) = one(state, caller, model, id, None)
        .await?
        .unwrap_or_else(|| (json!({ "id": id }), json!({})));
    Ok(respond(status, &json!({ "record": record, "more": more })))
}

/// Rolls back and returns `e`.
pub(crate) async fn rollback(tx: Tx, e: ApiError) -> ApiError {
    // Dropping the transaction would roll back too; telling the server keeps the connection.
    let _ = tx.rollback().await;
    e
}

/// New child records of one `children` field, read and checked before the transaction.
struct Nested<'a> {
    /// The `children` field of the parent.
    field: &'a Field,
    model: &'a Model,
    scope: Scope,
    inverse: &'a Field,
    rows: Vec<Changes<'a>>,
}

/// Reads the new child records `changes` lists, with the caller's create access on each child model.
async fn nested<'a>(
    state: &'a AppState,
    caller: &Caller,
    children: &[(&'a Field, Vec<Json>)],
) -> Result<Vec<Nested<'a>>, ApiError> {
    let mut out = Vec::with_capacity(children.len());
    for (field, items) in children {
        let at = format!("/values/{}", escape(&field.name));
        let (FieldKind::Children { inverse, .. }, Some(target)) = (&field.kind, field.target)
        else {
            return Err(ApiError::internal(&format!(
                "{} is not children",
                field.name
            )));
        };
        let (Some(child), Some(inv)) = (
            state.registry().get(target),
            state.registry().get(target).and_then(|m| m.field(inverse)),
        ) else {
            return Err(ApiError::internal(&format!(
                "{} has no inverse",
                field.name
            )));
        };
        let scope = scope(state, caller, child, Operation::Create, None).map_err(|e| e.at(&at))?;
        let mut rows = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let place = Place {
                at: &format!("{at}/{i}"),
                creating: true,
                nested: false,
                filled: Some(inverse),
            };
            let c = changes::read_at(child, Some(item), &place)?;
            links::check(state, caller, &c.refs).await?;
            rows.push(c);
        }
        out.push(Nested {
            field,
            model: child,
            scope,
            inverse: inv,
            rows,
        });
    }
    Ok(out)
}

/// `POST /models/{model}/records` with `{"values": {...}}`: `201` and the new record, with the ids of
/// the child records it created under each `children` field it gave.
pub async fn create(
    State(state): State<AppState>,
    caller: Caller,
    Path(model_id): Path<String>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let json = json_body(&headers, bytes)?;
    let b = body::object(&json, &["values"])?;
    let scope = scope(&state, &caller, model, Operation::Create, None)?;
    let changes = changes::read(model, b.get("values"), true)?;
    links::check(&state, &caller, &changes.refs).await?;
    let children = nested(&state, &caller, &changes.children).await?;
    let tx = state.db().begin(caller.tenant()).await?;
    let mut w = Writer::new(&state, &tx, &caller);
    let (id, made) = match create_in(&mut w, model, &scope, &changes, &children).await {
        Ok(done) => done,
        Err(e) => {
            drop(w);
            return Err(rollback(tx, e).await);
        }
    };
    drop(w);
    // ponytail: the outbox row for this change is written here once the outbox table lands.
    tx.commit().await?;
    let (mut record, more) = one(&state, &caller, model, id, None)
        .await?
        .unwrap_or_else(|| (json!({ "id": id }), json!({})));
    for (field, ids) in made {
        record[field] = json!(ids);
    }
    Ok(respond(
        StatusCode::CREATED,
        &json!({ "record": record, "more": more }),
    ))
}

async fn create_in(
    w: &mut Writer<'_>,
    model: &Model,
    scope: &Scope,
    changes: &Changes<'_>,
    children: &[Nested<'_>],
) -> Result<(i64, Vec<(String, Vec<i64>)>), ApiError> {
    let ids = w.create(model, vec![Draft::of(changes)]).await?;
    let Some(&id) = ids.first() else {
        return Err(ApiError::internal("insert returned no id"));
    };
    let mut checks = vec![(model, scope, id)];
    let mut created = Vec::new();
    for n in children {
        let drafts = n
            .rows
            .iter()
            .map(|c| {
                let mut d = Draft::of(c);
                d.values
                    .insert(n.inverse.name.clone(), Some(zn_sql::query::Value::Int(id)));
                d
            })
            .collect();
        let ids = w.create(n.model, drafts).await?;
        created.push((n, ids));
    }
    for (n, ids) in &created {
        checks.extend(ids.iter().map(|&i| (n.model, &n.scope, i)));
    }
    w.settle(Some((model.handle(), id))).await?;
    finish(w, &checks).await?;
    let made = created
        .into_iter()
        .map(|(n, ids)| (n.field.name.clone(), ids))
        .collect();
    Ok((id, made))
}

/// `PATCH /models/{model}/records/{id}` with `{"version": n, "values": {...}}`.
pub async fn update(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, id)): Path<(String, String)>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let id = path_id(&id)?;
    let json = json_body(&headers, bytes)?;
    let b = body::object(&json, &["version", "values"])?;
    let Some(version) = b.get("version").and_then(Json::as_i64) else {
        return Err(ApiError::shape(
            "/version",
            "version is required: the version you read",
        ));
    };
    let scope = scope(&state, &caller, model, Operation::Update, None)?;
    let changes = changes::read(model, b.get("values"), false)?;
    if changes.is_empty() {
        return Err(ApiError::shape("/values", "nothing to change"));
    }
    links::check(&state, &caller, &changes.refs).await?;
    let tx = state.db().begin(caller.tenant()).await?;
    let mut w = Writer::new(&state, &tx, &caller);
    let done = async {
        w.update(model, &scope, id, Some(version), changes).await?;
        w.settle(Some((model.handle(), id))).await?;
        finish(&w, &[(model, &scope, id)]).await
    }
    .await;
    drop(w);
    if let Err(e) = done {
        return Err(rollback(tx, e).await);
    }
    tx.commit().await?;
    state.principals_changed(caller.tenant(), std::iter::once(model.id.as_str()));
    answer(&state, &caller, model, id, StatusCode::OK).await
}

/// `DELETE /models/{model}/records/{id}`: `204`.
pub async fn delete(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let id = path_id(&id)?;
    let scope = scope(&state, &caller, model, Operation::Delete, None)?;
    let tx = state.db().begin(caller.tenant()).await?;
    let mut w = Writer::new(&state, &tx, &caller);
    let done = async {
        if !w.delete(model, &scope, id).await? {
            return Err(ApiError::no_record(id));
        }
        w.settle(None).await
    }
    .await;
    drop(w);
    if let Err(e) = done {
        return Err(rollback(tx, e).await);
    }
    // ponytail: the outbox row for this delete is written here once the outbox table lands.
    tx.commit().await?;
    state.principals_changed(caller.tenant(), std::iter::once(model.id.as_str()));
    Ok(StatusCode::NO_CONTENT.into_response())
}
