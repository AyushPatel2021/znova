//! Reads: search, read by ids, read one, count. Every read is one scoped statement: the records,
//! the records their references name, their related rows and the count, each cut by the caller's
//! read scope (`graph`).
//!
//! No read is refused or cut silently for the size of its data (`docs/decisions.md` section 3 "No
//! data caps"): every answer is a page. A `limit` above `ZN_PAGE_MAX` is a full page of that many, a
//! `related_limit` above `ZN_RELATED_PAGE_MAX` lists that many, and a page whose answer could hold
//! more values than one answer may (`ZN_ANSWER_CELLS`) is cut before it is sent (`page::fit`): the
//! page then carries `next` (search, and a read cut below its ids; send it back as `after`) and every
//! related list cut carries its cursor in `more` (`POST .../records/{id}/related/{field}`).
//! [`RELATED_LIMIT_MANY`] related rows per list by default on `search` and `read`, `ZN_RELATED_PAGE_MAX`
//! on one record.
//!
//! The rows arrive within the answer's byte budget (`ZN_ANSWER_BYTES`) and the process's answer
//! memory (`ZN_ANSWER_MEMORY`): a page whose rows pass the budget ends early and carries `next` like a
//! full one, a single record over it keeps fewer related rows (named in `more`) and answers its
//! largest values as `null`, listed with their bytes in the `deferred` side table, and a read that
//! gets no memory within a second answers `503 ZN-H452` with nothing sent. The answer is written
//! once, into bytes that own its memory until hyper frees them (`records/json.rs`).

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
use zn_sql::db::ReadRows;
use zn_sql::query::{Agg, Aggregate, Cond, Read, Select, Value};

use super::fields::{Defaults, select};
use super::graph::{self, Plan};
use super::json::{Body, response};
use super::{
    COUNT_CAP, DEFAULT_LIMIT, MAX_IDS, RELATED_LIMIT_MANY, body, id_in, id_is, model, page,
    path_id, root, scope, sys,
};
use crate::caller::Caller;
use crate::error::{ApiError, json as respond};
use crate::harden::json_body;
use crate::state::AppState;

/// Whether a next page may follow the one read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paging {
    /// A search: a full page may have a next one.
    Search,
    /// A read of this many ids: a page cut below them, or ended early by the answer budget, has a
    /// next one.
    Ids(usize),
    /// One record: no next page.
    One,
}

/// What one read asks for.
pub struct Query<'a> {
    pub fields: Option<Vec<&'a str>>,
    pub order: Vec<OrderTerm>,
    pub filter: Cond,
    /// Rows of the page, at most `ZN_PAGE_MAX` (cut further to the answer budget).
    pub limit: u32,
    pub offset: Option<u32>,
    /// Also count every row the scope matches (capped at [`COUNT_CAP`]), in the same statement.
    pub count: bool,
    /// What the read returns without `fields`.
    pub defaults: Defaults,
    /// Related rows per record and nested field, at most `ZN_RELATED_PAGE_MAX`.
    pub related_limit: u32,
    /// The cursor the page starts after (`next` of the page before).
    pub after: Option<&'a str>,
    pub paging: Paging,
}

/// A read done: its plan, its rows and whether a next page may follow.
pub struct Fetched<'a> {
    plan: Plan<'a>,
    rows: ReadRows,
    paged: Option<u32>,
}

impl Fetched<'_> {
    /// No record came back (none matched, or none the caller may read).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.rows.is_empty()
    }

    /// The answer body: `{"capped"?, "count"?, "more", "next"?, <key>, "refs"}`, `records` (a list)
    /// with `next` when `many`, else `record` (`docs/decisions.md` 7.1).
    ///
    /// # Errors
    /// Internal, for a row without its sort keys.
    pub fn body(self, many: bool) -> Result<Body, ApiError> {
        self.plan.write(self.rows, self.paged, many)
    }
}

/// Runs a read of `model` under `scope` in one statement and returns its rows, ready to be written
/// as records with their side tables and the next page's cursor.
///
/// # Errors
/// Field, order, cursor (`400 ZN-H457`) and database errors; `422 ZN-H450` when one record with
/// these fields could hold more values than one answer may, and `503 ZN-H452` when no answer
/// memory comes (nothing is sent then). Any other database error is answered by `db_error`: a
/// read route passes [`ApiError::read`], a write's read-back [`ApiError::db`], so a value the
/// database refuses after a write committed is never a client `400` (#844).
pub async fn fetch<'a>(
    state: &'a AppState,
    caller: &'a Caller,
    model: &'a Model,
    scope: &Scope,
    q: Query<'a>,
    db_error: fn(&DbError) -> ApiError,
) -> Result<Fetched<'a>, ApiError> {
    let reg = state.registry();
    let rights = reg.rights(model, &caller.roles);
    let sel = select(&rights, q.fields.as_deref(), q.defaults)?;
    let mut compiler = Compiler::new(reg, &caller.ctx);
    let order = compiler
        .order(scope, &q.order)
        .map_err(|e| ApiError::compile(&e, "/order"))?;
    let filter = Cond::And(vec![scope.rows.clone(), q.filter]);
    // A search reads an `OR` of conditions each on an index in the page's order (several sole
    // record rules) as one branch per condition, when they fit the page's branch budget
    // (`ZN_KEYSET_SPLIT_BRANCHES`, shared with the keyset's split below; docs/decisions.md
    // section 5 "Indexes for declared paths", *One branch per rule*), and few enough for the
    // filter's size (`zn_sql::render::arms_fit`, the renderer's own bound, so the split is divided
    // only when the page reads them). A read of ids holds at most its ids.
    let (arms, split_budget) = branches(
        q.paging,
        state.reads().keyset_split_branches,
        &filter,
        || model.arms(&filter, &order),
    );
    let root = Select {
        tenant: caller.tenant(),
        from: root(model)?,
        columns: sel.columns.clone(),
        filter,
        order,
        limit: Some(q.limit),
        offset: q.offset,
    };
    let mut plan = graph::plan(
        reg,
        caller,
        &mut compiler,
        model,
        &sel,
        root,
        q.related_limit,
    )?;
    plan.read.count = q.count.then_some(COUNT_CAP);
    plan.read.arms = arms;
    // Before the keyset: a page's fit reads its columns and limits only, so a trusted copy of the
    // read (below) keeps the same fit.
    page::fit(&mut plan.read, state.db().answer_cells(), 0)?;
    let (mut trusted, mut view, mut relaxable) = (None, None, false);
    if let Some(after) = q.after {
        // Only a search page is split by runs: a read of listed ids holds at most its ids.
        let reads = state.reads();
        let held = match q.paging {
            Paging::Search => model.held(&plan.read.root.order),
            Paging::Ids(_) | Paging::One => 0,
        };
        // A key on a required field fails closed unless a fresh relaxed-column view says its
        // column holds no null (docs/decisions.md section 3 "A field made optional during a
        // rolling deploy"); a read trusting it carries the view's instant into its statement.
        view = Some(state.relaxed());
        let nullable = view.as_ref().and_then(|v| plan.trusting(v));
        relaxable = nullable.is_some();
        let trust = nullable.filter(|_| view.as_ref().is_some_and(|v| v.trust().is_some()));
        trusted = plan.after(
            after,
            reads.cursor_max_bytes,
            held,
            split_budget,
            trust.as_deref(),
        )?;
    }
    let applied = plan.read.root.limit.unwrap_or(0);
    let paged = match q.paging {
        Paging::Search => Some(applied),
        // Not cut below its ids, a read still pages when the answer budget ends it early: a page
        // of 0 rows is never "full", so only that cut carries `next`.
        Paging::Ids(n) => Some(if usize::try_from(applied).is_ok_and(|a| a < n) {
            applied
        } else {
            0
        }),
        Paging::One => None,
    };
    let trust = view.as_ref().and_then(|v| v.trust());
    let read = if let (Some(open), Some(trust)) = (&trusted, trust) {
        state
            .db()
            .read_trusting(open, &plan.read, trust)
            .await
            .map(|(rows, sent)| {
                state.relaxed_pages().count(sent);
                rows
            })
    } else {
        if relaxable {
            // No fresh view: the closed page, counted (rule 20).
            state.relaxed_pages().count(zn_sql::db::Sent::Closed);
        }
        state.db().read(&plan.read).await
    };
    let rows = match read {
        Ok(rows) => rows,
        // `fit` keeps every read within the bound; should one slip past, it is the same answer.
        Err(DbError::AnswerCells { asked, max }) => return Err(page::too_wide(asked, max)),
        Err(e) => return Err(db_error(&e)),
    };
    Ok(Fetched { plan, rows, paged })
}

/// One record as a write answers it, with its side tables (`null` for one the answer does not have).
#[derive(Debug)]
pub struct One {
    pub record: Json,
    /// Of its related lists.
    pub more: Json,
    /// Of its values left out for their size.
    pub deferred: Json,
    /// Of its values the caller may not read.
    pub masked: Json,
}

impl One {
    /// A record the caller may write but not read: its id alone.
    #[must_use]
    pub fn unread(id: i64) -> Self {
        Self {
            record: json!({ "id": id }),
            more: json!({}),
            deferred: Json::Null,
            masked: Json::Null,
        }
    }
}

/// One record by id under the caller's read scope with its side tables, `None` when it cannot be
/// read.
///
/// # Errors
/// As [`fetch`].
pub async fn one(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    id: i64,
    fields: Option<Vec<&str>>,
) -> Result<Option<One>, ApiError> {
    let scope = scope(state, caller, model, Operation::Read, None)?;
    let q = Query {
        fields,
        order: vec![],
        filter: id_is(id)?,
        limit: 1,
        offset: None,
        count: false,
        defaults: Defaults::WithLinks,
        related_limit: one_record_max(state),
        after: None,
        paging: Paging::One,
    };
    // A write's read-back: the write committed, so a database refusal here is a server fault.
    let found = fetch(state, caller, model, &scope, q, ApiError::db).await?;
    if found.is_empty() {
        return Ok(None);
    }
    // A write's answer edits the record, so it reads the written bytes back as a value.
    let body = found.body(false)?;
    let mut answer: Json = serde_json::from_slice(&body.bytes)
        .map_err(|e| ApiError::internal(&format!("a written answer does not parse: {e}")))?;
    Ok(Some(One {
        record: answer["record"].take(),
        more: answer["more"].take(),
        deferred: answer["deferred"].take(),
        masked: answer["masked"].take(),
    }))
}

/// An optional cursor string at `/after`.
///
/// # Errors
/// `400 ZN-H402` for anything but a string.
pub(crate) fn opt_after(b: &body::Object) -> Result<Option<&str>, ApiError> {
    match b.get("after") {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(s)) => Ok(Some(s)),
        Some(_) => Err(ApiError::shape(
            "/after",
            "expected the cursor a page answered as next",
        )),
    }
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
            "after",
        ],
    )?;
    let reads = state.reads();
    let after = opt_after(b)?;
    let offset = body::opt_u32(b, "offset")?;
    if after.is_some() && offset.is_some() {
        return Err(ApiError::shape(
            "/offset",
            "a page starts after a cursor or at an offset, not both",
        )
        .fix("drop offset: after continues where the last page ended"));
    }
    // The terms' count (ZN_ORDER_TERMS) is refused before the filter is compiled.
    let order = body::order(b, reads.order_terms)?;
    let scope = scope(&state, &caller, model, Operation::Read, b.get("filter"))?;
    let q = Query {
        fields: body::opt_names(b, "fields")?,
        order,
        filter: Cond::True,
        limit: body::opt_u32(b, "limit")?
            .unwrap_or(DEFAULT_LIMIT)
            .min(reads.page_max),
        offset,
        count: body::opt_bool(b, "count")?,
        defaults: Defaults::Columns,
        related_limit: related_limit(
            body::opt_u32(b, "related_limit")?,
            RELATED_LIMIT_MANY,
            state.reads().related_max,
        ),
        after,
        paging: Paging::Search,
    };
    let found = fetch(&state, &caller, model, &scope, q, ApiError::read).await?;
    Ok(response(StatusCode::OK, found.body(true)?))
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
    let b = body::object(&json, &["ids", "fields", "related_limit", "after"])?;
    let Some(list) = b.get("ids") else {
        return Err(ApiError::shape("/ids", "ids is required"));
    };
    let ids = super::values::ids(list, "/ids", MAX_IDS)?;
    let scope = scope(&state, &caller, model, Operation::Read, None)?;
    let q = Query {
        fields: body::opt_names(b, "fields")?,
        order: vec![],
        filter: id_in(sys("id")?, &ids),
        limit: u32::try_from(ids.len()).unwrap_or(u32::MAX),
        offset: None,
        count: false,
        defaults: Defaults::Columns,
        related_limit: related_limit(
            body::opt_u32(b, "related_limit")?,
            RELATED_LIMIT_MANY,
            state.reads().related_max,
        ),
        after: opt_after(b)?,
        paging: Paging::Ids(ids.len()),
    };
    let found = fetch(&state, &caller, model, &scope, q, ApiError::read).await?;
    Ok(response(StatusCode::OK, found.body(true)?))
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
    let max = one_record_max(&state);
    let related_limit = related_limit(query_limit(query.as_deref())?, max, max);
    let scope = scope(&state, &caller, model, Operation::Read, None)?;
    let q = Query {
        fields: None,
        order: vec![],
        filter: id_is(id)?,
        limit: 1,
        offset: None,
        count: false,
        defaults: Defaults::WithLinks,
        related_limit,
        after: None,
        paging: Paging::One,
    };
    let found = fetch(&state, &caller, model, &scope, q, ApiError::read).await?;
    if found.is_empty() {
        return Err(ApiError::no_record(id));
    }
    Ok(response(StatusCode::OK, found.body(false)?))
}

/// `POST /models/{model}/count`: `{"count": n, "capped": bool}`; without `exact`, counting stops at
/// [`COUNT_CAP`] and `capped` says so; with it, the count is exact, however large.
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
                masks: Vec::new(),
            })
            .await
            .map_err(|e| ApiError::read(&e))?;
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
                files: vec![],
                nested: vec![],
                count: Some(COUNT_CAP),
                names: zn_sql::query::Names::default(),
                keyset: None,
                arms: Vec::new(),
                masks: Vec::new(),
            })
            .await
            .map_err(|e| ApiError::read(&e))?;
        found.count.map_or((0, false), |c| (c.n, c.capped))
    };
    Ok(respond(
        StatusCode::OK,
        &json!({ "count": count, "capped": capped }),
    ))
}

// ── related_limit: a page of each list, never refused for being large ──

/// The read's `related_limit`: `asked`, or `default` when not set, at most `ZN_RELATED_PAGE_MAX`
/// (a list longer than that is named in `more` with its cursor).
fn related_limit(asked: Option<u32>, default: u32, max: u32) -> u32 {
    asked.unwrap_or(default).min(max)
}

/// Related rows per list of one record (`GET .../records/{id}`, a write's answer), by default and
/// at most: `ZN_RELATED_PAGE_MAX`, and never fewer than [`MAX_IDS`] while a `ref_many` write is the
/// whole set (until the delta form lands), so a list read whole can be written back whole. A list
/// named in `more` was cut and must never be written back whole: that would drop the rest.
fn one_record_max(state: &AppState) -> u32 {
    let ids = u32::try_from(MAX_IDS).unwrap_or(u32::MAX);
    state.reads().related_max.max(ids)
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
                "expected one whole number of at least 0",
            ));
        };
        found = Some(n);
    }
    Ok(found)
}

// ── One branch per rule (docs/decisions.md section 5 "Indexes for declared paths", *One branch per rule*) ──

/// The arms a read sends (`zn_sql::query::Read::arms`, from `arms`, asked only for a search) and the
/// keyset split budget each arm gets, within `budget` (`ZN_KEYSET_SPLIT_BRANCHES`, the most branches
/// one page sends): a search whose arms fit reads them, each splitting a cursor within `budget`
/// divided by the arms; more arms than `budget`, more than `filter`'s size allows
/// (`zn_sql::render::arms_fit`, the renderer's own bound), or a read of ids or of one record, reads
/// the `or` whole with the whole budget, never a refusal. The split is divided whenever there are arms: a
/// page continues after a cursor only without an offset (a search takes one or the other), and
/// every search page is cut first, so the renderer reads such a page as its arms.
fn branches(
    paging: Paging,
    budget: usize,
    filter: &Cond,
    arms: impl FnOnce() -> Vec<Cond>,
) -> (Vec<Cond>, usize) {
    let arms = match paging {
        Paging::Search => {
            Some(arms()).filter(|a| a.len() <= budget && zn_sql::render::arms_fit(filter, a.len()))
        }
        Paging::Ids(_) | Paging::One => None,
    }
    .unwrap_or_default();
    let split = budget / arms.len().max(1);
    (arms, split)
}

#[cfg(test)]
mod tests;
