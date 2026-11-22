//! Writes: create, update and delete, each in one transaction for the caller's tenant.
//!
//! - Every referenced record must be readable by the caller (`ZN-H411`), checked first.
//! - Update compares the record's version (`ZN-H415`) and bumps it; `updated_at` and `updated_by`
//!   are set by the server, `created_by` on create.
//! - After the write the row must still lie inside the create or update scope, or the transaction is
//!   rolled back with `403 ZN-H403`: a caller cannot write a record out of its own reach.

use std::collections::HashSet;
use std::time::SystemTime;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as Json, json};
use zn_engine::compile::{ROOT_ALIAS, Scope};
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{Field, Model, Operation, Storage};
use zn_sql::Tx;
use zn_sql::query::{CmpOp, Cond, Delete, DeleteLinks, Insert, Select, TableRef, Update, Value};

use super::changes::{self, Changes};
use super::read::one;
use super::{body, col, id_is, ident, links, model, path_id, root, scope, sys};
use crate::caller::Caller;
use crate::clock;
use crate::error::{ApiError, code, json as respond};
use crate::harden::json_body;
use crate::state::AppState;

fn out_of_scope() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        code::OUT_OF_SCOPE,
        "the change would put the record out of your reach",
    )
    .fix("keep the values your access rules require")
}

fn int(v: Option<&Option<Value>>) -> Option<i64> {
    match v {
        Some(Some(Value::Int(i))) => Some(*i),
        _ => None,
    }
}

/// Whether record `id` lies inside `scope`, seen from inside the transaction.
async fn in_scope(
    tx: &Tx,
    caller: &Caller,
    model: &Model,
    scope: &Scope,
    id: i64,
) -> Result<bool, ApiError> {
    let rows = tx
        .select(&Select {
            tenant: caller.tenant(),
            from: root(model)?,
            columns: vec![sys("id")?],
            filter: Cond::And(vec![scope.rows.clone(), id_is(id)?]),
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    Ok(!rows.is_empty())
}

fn link_table(field: &Field) -> Result<TableRef, ApiError> {
    match &field.storage {
        Storage::Link(table) => Ok(TableRef {
            table: table.clone(),
            alias: ident(ROOT_ALIAS)?,
        }),
        _ => Err(ApiError::internal(&format!(
            "{} has no link table",
            field.name
        ))),
    }
}

/// Makes the links of `source` for `field` that the caller can see exactly `targets`: removes the
/// other visible ones, adds the new ones. Links to targets the caller cannot read are left alone,
/// since the caller never saw them and could not have meant to drop them.
async fn set_links(
    state: &AppState,
    tx: &Tx,
    caller: &Caller,
    model: &Model,
    field: &Field,
    source: i64,
    targets: &[i64],
) -> Result<(), ApiError> {
    let mapped = |e: zn_sql::DbError| changes::db_error(&e, model, false);
    let table = link_table(field)?;
    let (s, t) = (ident(LINK_SOURCE)?, ident(LINK_TARGET)?);
    let rows = tx
        .select(&Select {
            tenant: caller.tenant(),
            from: table.clone(),
            columns: vec![col(&t)?],
            filter: Cond::Cmp {
                col: col(&s)?,
                op: CmpOp::Eq,
                value: Value::Int(source),
            },
            order: vec![],
            limit: None,
            offset: None,
        })
        .await?;
    let current: HashSet<i64> = rows.iter().filter_map(|r| int(r.first())).collect();
    let wanted: HashSet<i64> = targets.iter().copied().collect();
    let target = field
        .target
        .ok_or_else(|| ApiError::internal(&format!("{} has no target", field.name)))?;
    let seen: Vec<i64> = current.difference(&wanted).copied().collect();
    let visible = links::readable(state, caller, target, &seen).await?;
    let gone: Vec<i64> = seen.into_iter().filter(|id| visible.contains(id)).collect();
    if !gone.is_empty() {
        tx.delete_links(&DeleteLinks {
            tenant: caller.tenant(),
            table: table.table.clone(),
            source: s.clone(),
            target: t.clone(),
            source_id: source,
            target_ids: gone,
        })
        .await
        .map_err(mapped)?;
    }
    let new: Vec<Vec<Option<Value>>> = targets
        .iter()
        .filter(|id| !current.contains(id))
        .map(|id| vec![Some(Value::Int(source)), Some(Value::Int(*id))])
        .collect();
    if !new.is_empty() {
        tx.insert(&Insert {
            tenant: caller.tenant(),
            table: table.table,
            columns: vec![s, t],
            rows: new,
            returning: vec![],
        })
        .await
        .map_err(mapped)?;
    }
    Ok(())
}

/// Commits, or rolls back and fails when the record left `scope`.
async fn finish(
    tx: Tx,
    caller: &Caller,
    model: &Model,
    scope: &Scope,
    id: i64,
) -> Result<(), ApiError> {
    if !in_scope(&tx, caller, model, scope, id).await? {
        tx.rollback().await?;
        return Err(out_of_scope());
    }
    // ponytail: the outbox row for this change is written here once the outbox table lands.
    tx.commit().await?;
    Ok(())
}

/// The record as the caller now reads it, or just its id when it may write but not read it.
async fn answer(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    id: i64,
    status: StatusCode,
) -> Result<Response, ApiError> {
    let record = one(state, caller, model, id, None)
        .await?
        .unwrap_or_else(|| json!({ "id": id }));
    Ok(respond(status, &json!({ "record": record })))
}

/// `POST /models/{model}/records` with `{"values": {...}}`: `201` and the new record.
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
    let Changes {
        mut columns,
        mut values,
        links: link_sets,
        refs,
    } = changes::read(model, b.get("values"), true)?;
    links::check(&state, &caller, &refs).await?;
    let user = Some(Value::Int(caller.principal.user));
    columns.extend([ident("created_by")?, ident("updated_by")?]);
    values.extend([user.clone(), user]);
    let tx = state.db().begin(caller.tenant()).await?;
    let write = async {
        let rows = tx
            .insert(&Insert {
                tenant: caller.tenant(),
                table: model.table.clone(),
                columns,
                rows: vec![values],
                returning: vec![ident("id")?],
            })
            .await
            .map_err(|e| changes::db_error(&e, model, false))?;
        let Some(id) = rows.first().and_then(|r| int(r.first())) else {
            return Err(ApiError::internal("insert returned no id"));
        };
        for (field, targets) in &link_sets {
            set_links(&state, &tx, &caller, model, field, id, targets).await?;
        }
        Ok(id)
    }
    .await;
    let id = match write {
        Ok(id) => id,
        Err(e) => return Err(rollback(tx, e).await),
    };
    finish(tx, &caller, model, &scope, id).await?;
    answer(&state, &caller, model, id, StatusCode::CREATED).await
}

/// Rolls back and returns `e`.
async fn rollback(tx: Tx, e: ApiError) -> ApiError {
    // Dropping the transaction would roll back too; telling the server keeps the connection.
    let _ = tx.rollback().await;
    e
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
    let w = Write {
        state: &state,
        tx: &tx,
        caller: &caller,
        model,
    };
    match apply_update(w, &scope, id, version, changes).await {
        Ok(()) => {}
        Err(e) => return Err(rollback(tx, e).await),
    }
    finish(tx, &caller, model, &scope, id).await?;
    answer(&state, &caller, model, id, StatusCode::OK).await
}

/// The parts of one write request that every step of it needs.
struct Write<'a> {
    state: &'a AppState,
    tx: &'a Tx,
    caller: &'a Caller,
    model: &'a Model,
}

async fn apply_update(
    w: Write<'_>,
    scope: &Scope,
    id: i64,
    version: i64,
    changes: Changes<'_>,
) -> Result<(), ApiError> {
    let Write {
        state,
        tx,
        caller,
        model,
    } = w;
    let rows = tx
        .select(&Select {
            tenant: caller.tenant(),
            from: root(model)?,
            columns: vec![sys("version")?],
            filter: Cond::And(vec![scope.rows.clone(), id_is(id)?]),
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    let Some(current) = rows.first().map(|r| int(r.first())) else {
        return Err(ApiError::no_record(id));
    };
    if current != Some(version) {
        return Err(conflict(id));
    }
    let Changes {
        mut columns,
        mut values,
        links: link_sets,
        ..
    } = changes;
    columns.extend([
        ident("version")?,
        ident("updated_at")?,
        ident("updated_by")?,
    ]);
    values.extend([
        Some(Value::Int(version + 1)),
        Some(Value::Timestamp(clock::instant(SystemTime::now()))),
        Some(Value::Int(caller.principal.user)),
    ]);
    let same_version = Cond::Cmp {
        col: sys("version")?,
        op: CmpOp::Eq,
        value: Value::Int(version),
    };
    let affected = tx
        .update(&Update {
            tenant: caller.tenant(),
            from: root(model)?,
            columns,
            rows: vec![(id, values)],
            filter: Cond::And(vec![scope.rows.clone(), same_version]),
        })
        .await
        .map_err(|e| changes::db_error(&e, model, false))?;
    if affected == 0 {
        return Err(conflict(id));
    }
    for (field, targets) in &link_sets {
        set_links(state, tx, caller, model, field, id, targets).await?;
    }
    Ok(())
}

fn conflict(id: i64) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        code::VERSION,
        format!("record {id} was changed by someone else"),
    )
    .fix("read the record again and repeat the change on its new version")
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
    let deleted = tx
        .delete(&Delete {
            tenant: caller.tenant(),
            from: root(model)?,
            ids: vec![id],
            filter: scope.rows,
        })
        .await;
    match deleted {
        Ok(0) => Err(rollback(tx, ApiError::no_record(id)).await),
        Ok(_) => {
            // ponytail: the outbox row for this delete is written here once the outbox table lands.
            tx.commit().await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Err(e) => Err(rollback(tx, changes::db_error(&e, model, true)).await),
    }
}
