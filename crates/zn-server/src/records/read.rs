//! Reads: search, read by ids, read one, count. Every read is one scoped statement for the records
//! plus one per related field, each cut by the caller's read scope.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Value as Json, json};
use zn_engine::compile::{Compiler, Scope};
use zn_engine::manifest::OrderTerm;
use zn_engine::registry::{Model, Operation};
use zn_sql::query::{Agg, Aggregate, Cond, Select, Value};
use zn_sql::render::MAX_LIMIT;

use super::fields::{Selection, records, row_id, select};
use super::{
    COUNT_CAP, DEFAULT_LIMIT, MAX_IDS, body, id_in, id_is, links, model, path_id, root, scope, sys,
};
use crate::caller::Caller;
use crate::error::{ApiError, json as respond};
use crate::harden::json_body;
use crate::state::AppState;

/// What one read asks for.
pub struct Query<'a> {
    pub fields: Option<Vec<&'a str>>,
    pub order: Vec<OrderTerm>,
    pub filter: Cond,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

/// Runs a read of `model` under `scope` and returns the JSON records.
///
/// # Errors
/// Field, order and database errors.
pub async fn fetch(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    scope: &Scope,
    q: Query<'_>,
) -> Result<Vec<Json>, ApiError> {
    let sel: Selection<'_> = select(model, q.fields.as_deref())?;
    let mut compiler = Compiler::new(state.registry(), &caller.ctx);
    let order = compiler
        .order(scope, &q.order)
        .map_err(|e| ApiError::compile(&e, "/order"))?;
    let mut rows = state
        .db()
        .select(&Select {
            tenant: caller.tenant(),
            from: root(model)?,
            columns: sel.columns.clone(),
            filter: Cond::And(vec![scope.rows.clone(), q.filter]),
            order,
            limit: q.limit,
            offset: q.offset,
        })
        .await?;
    for &(index, target) in &sel.refs {
        links::hide(state, caller, target, index, &mut rows).await?;
    }
    let ids: Vec<i64> = rows.iter().filter_map(row_id).collect();
    let mut related: Vec<HashMap<i64, Vec<i64>>> = Vec::with_capacity(sel.related.len());
    for field in &sel.related {
        related.push(links::load(state, caller, field, &ids).await?);
    }
    Ok(records(&sel, rows, &related))
}

/// One record by id under the caller's read scope, `None` when it cannot be read.
///
/// # Errors
/// As [`fetch`].
pub async fn one(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    id: i64,
    fields: Option<Vec<&str>>,
) -> Result<Option<Json>, ApiError> {
    let scope = scope(state, caller, model, Operation::Read, None)?;
    let q = Query {
        fields,
        order: vec![],
        filter: id_is(id)?,
        limit: Some(1),
        offset: None,
    };
    Ok(fetch(state, caller, model, &scope, q)
        .await?
        .into_iter()
        .next())
}

/// `POST /models/{model}/search`.
pub async fn search(
    State(state): State<AppState>,
    caller: Caller,
    Path(model_id): Path<String>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let json = json_body(&headers, bytes)?;
    let b = body::object(&json, &["filter", "order", "fields", "limit", "offset"])?;
    let scope = scope(&state, &caller, model, Operation::Read, b.get("filter"))?;
    let q = Query {
        fields: body::opt_names(b, "fields")?,
        order: body::order(b)?,
        filter: Cond::True,
        limit: Some(
            body::opt_u32(b, "limit")?
                .unwrap_or(DEFAULT_LIMIT)
                .min(MAX_LIMIT),
        ),
        offset: body::opt_u32(b, "offset")?,
    };
    let found = fetch(&state, &caller, model, &scope, q).await?;
    Ok(respond(StatusCode::OK, &json!({ "records": found })))
}

/// `POST /models/{model}/read`: the readable records among `ids`, in the model's order.
pub async fn read_many(
    State(state): State<AppState>,
    caller: Caller,
    Path(model_id): Path<String>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let json = json_body(&headers, bytes)?;
    let b = body::object(&json, &["ids", "fields"])?;
    let Some(list) = b.get("ids") else {
        return Err(ApiError::shape("/ids", "ids is required"));
    };
    let ids = super::values::ids(list, "/ids", MAX_IDS)?;
    let scope = scope(&state, &caller, model, Operation::Read, None)?;
    let q = Query {
        fields: body::opt_names(b, "fields")?,
        order: vec![],
        filter: id_in(sys("id")?, &ids),
        limit: None,
        offset: None,
    };
    let found = fetch(&state, &caller, model, &scope, q).await?;
    Ok(respond(StatusCode::OK, &json!({ "records": found })))
}

/// `GET /models/{model}/records/{id}`.
pub async fn read_one(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let id = path_id(&id)?;
    match one(&state, &caller, model, id, None).await? {
        Some(record) => Ok(respond(StatusCode::OK, &json!({ "record": record }))),
        None => Err(ApiError::no_record(id)),
    }
}

/// `POST /models/{model}/count`: `{"count": n, "capped": bool}`; without `exact`, counting stops at
/// [`COUNT_CAP`] and `capped` says so.
pub async fn count(
    State(state): State<AppState>,
    caller: Caller,
    Path(model_id): Path<String>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let json = json_body(&headers, bytes)?;
    let b = body::object(&json, &["filter", "exact"])?;
    let scope = scope(&state, &caller, model, Operation::Read, b.get("filter"))?;
    let (count, capped) = if body::opt_bool(b, "exact")? {
        let rows = state
            .db()
            .aggregate(&Aggregate {
                tenant: caller.tenant(),
                from: root(model)?,
                group_by: vec![],
                measures: vec![(Agg::Count, None)],
                filter: scope.rows,
                limit: None,
            })
            .await?;
        let n = match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Int(n))) => *n,
            _ => 0,
        };
        (n, false)
    } else {
        // At most COUNT_CAP ids, then one probe past them only when the cap is reached.
        let page = |limit: u32, offset: Option<u32>| -> Result<Select, ApiError> {
            Ok(Select {
                tenant: caller.tenant(),
                from: root(model)?,
                columns: vec![sys("id")?],
                filter: scope.rows.clone(),
                order: vec![],
                limit: Some(limit),
                offset,
            })
        };
        let rows = state.db().select(&page(COUNT_CAP, None)?).await?;
        let n = i64::try_from(rows.len()).unwrap_or(i64::MAX);
        let more = n == i64::from(COUNT_CAP)
            && !state
                .db()
                .select(&page(1, Some(COUNT_CAP))?)
                .await?
                .is_empty();
        (n, more)
    };
    Ok(respond(
        StatusCode::OK,
        &json!({ "count": count, "capped": capped }),
    ))
}
