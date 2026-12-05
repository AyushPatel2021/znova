//! Reads: search, read by ids, read one, count. Every read is one scoped statement: the records,
//! the records their references name, their related rows and the count, each cut by the caller's
//! read scope (`graph`).
//!
//! Every read is bounded by the answer budget before it is sent (`zn_sql::query::Read::cells`,
//! `ZN-S332`): a read whose answer could hold more than `MAX_ANSWER_CELLS` values is answered
//! `422 ZN-H450` with the largest `limit` and the largest `related_limit` that fit, computed from the
//! same formula, so following either one fits. `related_limit` (1 to [`RELATED_CAP`]) caps the
//! related rows per record and nested field: [`RELATED_LIMIT_MANY`] by default on `search` and
//! `read`, [`RELATED_LIMIT_ONE`] on one record.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Value as Json, json};
use zn_engine::compile::{Compiler, Scope};
use zn_engine::manifest::OrderTerm;
use zn_engine::registry::{Model, Operation};
use zn_sql::DbError;
use zn_sql::query::{Agg, Aggregate, Cond, Read, Select, Value};
use zn_sql::render::MAX_LIMIT;

use super::fields::{Defaults, select};
use super::graph::{self, Found};
use super::{
    COUNT_CAP, DEFAULT_LIMIT, MAX_IDS, RELATED_CAP, RELATED_LIMIT_MANY, RELATED_LIMIT_ONE, body,
    id_in, id_is, model, path_id, root, scope, sys,
};
use crate::caller::Caller;
use crate::error::{ApiError, json as respond};
use crate::harden::json_body;
use crate::state::AppState;

/// `422`: the answer could hold more values than one answer may (`zn_sql::DbError::AnswerCells`).
pub(crate) const ANSWER_CELLS: &str = "ZN-H450";

/// What one read asks for.
pub struct Query<'a> {
    pub fields: Option<Vec<&'a str>>,
    pub order: Vec<OrderTerm>,
    pub filter: Cond,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    /// Also count every row the scope matches (capped at [`COUNT_CAP`]), in the same statement.
    pub count: bool,
    /// What the read returns without `fields`.
    pub defaults: Defaults,
    /// Related rows per record and nested field, 1 to [`RELATED_CAP`].
    pub related_limit: u32,
}

/// Runs a read of `model` under `scope` in one statement and returns the records with their side
/// tables.
///
/// # Errors
/// Field, order and database errors; `422 ZN-H450` when the answer could hold more than
/// [`zn_sql::query::MAX_ANSWER_CELLS`] values (nothing is sent then).
pub async fn fetch(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    scope: &Scope,
    q: Query<'_>,
) -> Result<Found, ApiError> {
    let reg = state.registry();
    let sel = select(reg, model, q.fields.as_deref(), q.defaults)?;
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
    let plan = graph::plan(
        reg,
        caller,
        &mut compiler,
        sel,
        root,
        count,
        q.related_limit,
    )?;
    let rows = match state.db().read(&plan.read).await {
        Ok(rows) => rows,
        Err(DbError::AnswerCells { asked, max }) => return Err(too_big(&plan.read, asked, max)),
        Err(e) => return Err(e.into()),
    };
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
        defaults: Defaults::WithLinks,
        related_limit: RELATED_LIMIT_ONE,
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
        &[
            "filter",
            "order",
            "fields",
            "limit",
            "offset",
            "count",
            "related_limit",
        ],
    )?;
    let scope = scope(&state, &caller, model, Operation::Read, b.get("filter"))?;
    let q = Query {
        fields: body::opt_names(b, "fields")?,
        order: body::order(b)?,
        filter: Cond::True,
        limit: Some(body::opt_in(b, "limit", 0, MAX_LIMIT)?.unwrap_or(DEFAULT_LIMIT)),
        offset: body::opt_u32(b, "offset")?,
        count: body::opt_bool(b, "count")?,
        defaults: Defaults::Columns,
        related_limit: body::opt_in(b, "related_limit", 1, RELATED_CAP)?
            .unwrap_or(RELATED_LIMIT_MANY),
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
    let b = body::object(&json, &["ids", "fields", "related_limit"])?;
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
        defaults: Defaults::Columns,
        related_limit: body::opt_in(b, "related_limit", 1, RELATED_CAP)?
            .unwrap_or(RELATED_LIMIT_MANY),
    };
    let found = fetch(&state, &caller, model, &scope, q).await?;
    Ok(respond(StatusCode::OK, &answer("records", found, true)))
}

/// `GET /models/{model}/records/{id}[?related_limit=n]`.
pub async fn read_one(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, id)): Path<(String, String)>,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let id = path_id(&id)?;
    let related_limit = related_limit(query_limit(query.as_deref())?, RELATED_LIMIT_ONE)?;
    let scope = scope(&state, &caller, model, Operation::Read, None)?;
    let q = Query {
        fields: None,
        order: vec![],
        filter: id_is(id)?,
        limit: Some(1),
        offset: None,
        count: false,
        defaults: Defaults::WithLinks,
        related_limit,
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

// ── The answer budget: related_limit and the ZN-H450 answer ──

/// The read's `related_limit`: `asked`, or `default` when not set.
///
/// # Errors
/// `400 ZN-H402` at `/related_limit` outside 1 to [`RELATED_CAP`].
fn related_limit(asked: Option<u32>, default: u32) -> Result<u32, ApiError> {
    match asked {
        None => Ok(default),
        Some(n) if (1..=RELATED_CAP).contains(&n) => Ok(n),
        Some(_) => Err(ApiError::shape(
            "/related_limit",
            format!("expected a whole number from 1 to {RELATED_CAP}"),
        )),
    }
}

/// `related_limit` from the query string of `GET .../records/{id}`, the only parameter it takes.
///
/// # Errors
/// `400 ZN-H402`: another parameter (pointer `/<name>`), or `related_limit` twice or not a whole
/// number (pointer `/related_limit`).
fn query_limit(query: Option<&str>) -> Result<Option<u32>, ApiError> {
    let mut found = None;
    for pair in query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key != "related_limit" {
            return Err(ApiError::shape(
                format!("/{}", body::escape(key)),
                "unknown query parameter; this route takes related_limit only",
            ));
        }
        let Some(n) = value.parse::<u32>().ok().filter(|_| found.is_none()) else {
            return Err(ApiError::shape(
                "/related_limit",
                format!("expected one whole number from 1 to {RELATED_CAP}"),
            ));
        };
        found = Some(n);
    }
    Ok(found)
}

/// The largest `n` in `1..=hi` for which `fits(n)` holds, where `fits` holds for every number below
/// one that fits (a cell count grows with `n`); `None` when 1 does not fit.
fn largest(hi: u32, mut fits: impl FnMut(u32) -> bool) -> Option<u32> {
    let mut lo = 1u32;
    if hi < lo || !fits(lo) {
        return None;
    }
    let mut hi = hi;
    // `fits(lo)` holds throughout and the answer is in `lo..=hi`.
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Some(lo)
}

/// The largest page (`limit`) of `read`, the rest unchanged, whose answer holds at most `max`
/// values. A page at or above the one refused holds as much as it, so the answer is below it.
fn fitting_limit(read: &Read, max: u64) -> Option<u32> {
    let mut probe = read.clone();
    largest(MAX_LIMIT, |n| {
        probe.root.limit = Some(n);
        probe.cells() <= max
    })
}

/// The largest `related_limit` (the same on every nested field) of `read`, the rest unchanged, whose
/// answer holds at most `max` values; `None` without nested fields.
fn fitting_related(read: &Read, max: u64) -> Option<u32> {
    if read.nested.is_empty() {
        return None;
    }
    let mut probe = read.clone();
    largest(RELATED_CAP, |cap| {
        for n in &mut probe.nested {
            n.cap = cap;
        }
        probe.cells() <= max
    })
}

/// `n` with a comma between each group of three digits: `4,100,000`.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `422 ZN-H450` for `read`, whose answer could hold `asked` values where one may hold `max`. The
/// fix names the largest `limit` and the largest `related_limit` that fit, each with the rest of the
/// read unchanged and computed with the same [`Read::cells`], so following either one fits; a
/// suggestion that does not exist is left out. `limits` carries both with the bound and the count;
/// on a read by ids `limit` is the most ids to send.
fn too_big(read: &Read, asked: u64, max: u64) -> ApiError {
    let limit = fitting_limit(read, max);
    let related = fitting_related(read, max);
    // A read by ids (`read`, no limit) pages by its ids: the fix names how many to send.
    let what = if read.root.limit.is_none() {
        "ids"
    } else {
        "records"
    };
    let fix = match (limit, related) {
        (Some(l), Some(r)) => format!(
            "ask for at most {} {what} with these fields, or set related_limit to {} or lower",
            grouped(l.into()),
            grouped(r.into())
        ),
        (Some(l), None) => format!(
            "ask for at most {} {what} with these fields",
            grouped(l.into())
        ),
        (None, Some(r)) => format!("set related_limit to {} or lower", grouped(r.into())),
        (None, None) => "ask for fewer fields".to_owned(),
    };
    let mut limits = serde_json::Map::new();
    limits.insert("cells".to_owned(), json!(max));
    limits.insert("asked".to_owned(), json!(asked));
    if let Some(l) = limit {
        limits.insert("limit".to_owned(), json!(l));
    }
    if let Some(r) = related {
        limits.insert("related_limit".to_owned(), json!(r));
    }
    let mut e = ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        ANSWER_CELLS,
        format!(
            "the answer could hold {} values; one answer holds at most {}",
            grouped(asked),
            grouped(max)
        ),
    )
    .fix(fix);
    e.extra = Some(Box::new(("limits", Json::Object(limits))));
    e
}

#[cfg(test)]
mod tests;
