//! Reads: search, read by ids, read one, count. Every read is one scoped statement: the records,
//! the records their references name, their related rows and the count, each cut by the caller's
//! read scope (`graph`).

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Value as Json, json};
use zn_engine::compile::{Compiler, Scope};
use zn_engine::manifest::OrderTerm;
use zn_engine::registry::{Model, Operation};
use zn_sql::query::{Agg, Aggregate, Cond, Read, Select, Value};
use zn_sql::render::MAX_LIMIT;

use super::fields::select;
use super::graph::{self, Found};
use super::{
    COUNT_CAP, DEFAULT_LIMIT, MAX_IDS, body, id_in, id_is, model, path_id, root, scope, sys,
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
    /// Also count every row the scope matches (capped at [`COUNT_CAP`]), in the same statement.
    pub count: bool,
}

/// Runs a read of `model` under `scope` in one statement and returns the records with their side
/// tables.
///
/// # Errors
/// Field, order and database errors.
pub async fn fetch(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    scope: &Scope,
    q: Query<'_>,
) -> Result<Found, ApiError> {
    let reg = state.registry();
    let sel = select(reg, model, q.fields.as_deref())?;
    let mut compiler = Compiler::new(reg, &caller.ctx);
    let order = compiler
        .order(scope, &q.order)
        .map_err(|e| ApiError::compile(&e, "/order"))?;
    let root = Select {
        tenant: caller.tenant(),
        from: root(model)?,
        columns: sel.columns.clone(),
        filter: Cond::And(vec![scope.rows.clone(), q.filter]),
        order,
        limit: q.limit,
        offset: q.offset,
    };
    let count = q.count.then_some(COUNT_CAP);
    let plan = graph::plan(reg, caller, &mut compiler, sel, root, count)?;
    let rows = state.db().read(&plan.read).await?;
    Ok(plan.answer(rows))
}

/// The answer body: `{<key>: records, "refs": {...}, "more": {...}}`, plus `count` and `capped`
/// when counted.
fn answer(key: &str, found: Found, many: bool) -> Json {
    let mut body = serde_json::Map::new();
    let records = if many {
        Json::Array(found.records)
    } else {
        found.records.into_iter().next().unwrap_or(Json::Null)
    };
    body.insert(key.to_owned(), records);
    body.insert("refs".to_owned(), Json::Object(found.refs));
    body.insert("more".to_owned(), Json::Object(found.more));
    if let Some(c) = found.count {
        body.insert("count".to_owned(), json!(c.n));
        body.insert("capped".to_owned(), json!(c.capped));
    }
    Json::Object(body)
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
        count: false,
    };
    Ok(fetch(state, caller, model, &scope, q)
        .await?
        .records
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
    let b = body::object(
        &json,
        &["filter", "order", "fields", "limit", "offset", "count"],
    )?;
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
        count: body::opt_bool(b, "count")?,
    };
    let found = fetch(&state, &caller, model, &scope, q).await?;
    Ok(respond(StatusCode::OK, &answer("records", found, true)))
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
        count: false,
    };
    let found = fetch(&state, &caller, model, &scope, q).await?;
    Ok(respond(StatusCode::OK, &answer("records", found, true)))
}

/// `GET /models/{model}/records/{id}`.
pub async fn read_one(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let id = path_id(&id)?;
    let scope = scope(&state, &caller, model, Operation::Read, None)?;
    let q = Query {
        fields: None,
        order: vec![],
        filter: id_is(id)?,
        limit: Some(1),
        offset: None,
        count: false,
    };
    let found = fetch(&state, &caller, model, &scope, q).await?;
    if found.records.is_empty() {
        return Err(ApiError::no_record(id));
    }
    Ok(respond(StatusCode::OK, &answer("record", found, false)))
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
        // Counting stops one row past the cap, in the database; an empty page carries the count.
        let found = state
            .db()
            .read(&Read {
                root: Select {
                    tenant: caller.tenant(),
                    from: root(model)?,
                    columns: vec![sys("id")?],
                    filter: scope.rows,
                    order: vec![],
                    limit: Some(0),
                    offset: None,
                },
                refs: vec![],
                nested: vec![],
                count: Some(COUNT_CAP),
            })
            .await?;
        found.count.map_or((0, false), |c| (c.n, c.capped))
    };
    Ok(respond(
        StatusCode::OK,
        &json!({ "count": count, "capped": capped }),
    ))
}
