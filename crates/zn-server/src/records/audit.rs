//! The audit log's read model (docs/decisions.md 7.7 "Reading"): the framework table `zn_audit`,
//! read through its own two routes (not a registry model; decisions 7.7 "As built (AUDIT-1, the
//! read model)").
//!
//! ```text
//! POST /api/v1/audit/search  {kind?, actor?, subject?, from?, to?, limit?, after?, count?}
//! POST /api/v1/audit/count   {kind?, actor?, subject?, from?, to?, exact?}
//! ```
//!
//! Reading needs the right `audit.read`, held only by an account-wide administrator: the update
//! right on the principal model with no record rule narrowing it, the gate of `ZN-A616` (7.9
//! "Administrator means may update that user"). It is decided from the caller's cached roles alone,
//! before any database work and before the body is read, and a caller without it gets exactly the
//! answer of a path no route serves (`404 ZN-H418`), whatever the method, headers or body: the log
//! is unreadable, so it looks missing (rule 19). Only past the gate are the method (`405 ZN-H418`),
//! an `Idempotency-Key` (`400 ZN-H470`) and the body (`json_body`) looked at. An API key whose mask
//! leaves out the update right on users has no right, through the same compile path. Every other
//! channel that reads the log (MCP, export, search) will call the same gate, [`reads_audit`] (rule
//! 9); no other channel reads the log today.
//!
//! A search answers `{"records", "more", "next"?, "count"?, "capped"?}`: the tenant's records
//! newest first, `limit` of them (80 by default, a larger one gets `ZN_PAGE_MAX` and `next`), cut
//! earlier when their bytes pass the answer budget, `next` the cursor to send as `after` for the
//! page after the last one, and with `count` the count of every matching record stopped past
//! `COUNT_CAP` (`capped` says so). The count route gives the same count, exact with `exact`. Each is
//! one statement on the range lane (zn-sql `audit::read`: the tenant's share of the scanners,
//! cancelled at the request's deadline), every filter served by its own index. A page's rows hold
//! the pool's answer memory until the answer is written ([`super::json::response`]), like every
//! record page's. A value that is not one the read takes is `400 ZN-A579`, with its pointer, before
//! anything is sent.

use axum::body::Bytes;
use axum::extract::{FromRequest, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value as Json, json};
use zn_engine::registry::Operation;
use zn_sql::audit::{After, Filter, KINDS, Kind, Page, Record, SUBJECT_CHARS_MAX};
use zn_sql::query::Cond;

use super::json::{self, First, Out};
use super::{COUNT_CAP, DEFAULT_LIMIT, body, key, related_scope};
use crate::caller::Caller;
use crate::error::{ApiError, json as respond};
use crate::harden::{json_body, no_method, no_route};
use crate::state::AppState;

/// `400`: a value the audit read does not take (`docs/error-codes.md`).
pub const AUDIT_SEARCH: &str = "ZN-A579";

/// The filter keys both routes take.
const FILTER_KEYS: [&str; 5] = ["kind", "actor", "subject", "from", "to"];

/// The routes' paths: the request key middleware leaves them to [`gated_body`], so a caller
/// without the right never learns from an `Idempotency-Key` refusal that they exist.
pub(crate) const PATHS: [&str; 2] = ["/api/v1/audit/search", "/api/v1/audit/count"];

/// The longest offset an instant takes, in minutes: Postgres holds `+15:59` at most, so a later
/// one is refused here with its pointer instead of failing in the database.
const OFFSET_MINUTES_MAX: u32 = 15 * 60 + 59;

/// `POST /audit/search` (every method reaches it: another than `POST` answers past the gate).
pub async fn search(
    State(state): State<AppState>,
    caller: Caller,
    req: Request,
) -> Result<Response, ApiError> {
    let json = gated_body(&state, &caller, req).await?;
    let mut keys = FILTER_KEYS.to_vec();
    keys.extend(["limit", "after", "count"]);
    let b = body::object(&json, &keys)?;
    let filter = filter(b)?;
    let limit = body::opt_in(b, "limit", 1, u32::MAX)?
        .unwrap_or(DEFAULT_LIMIT)
        .min(state.reads().page_max);
    let after = after(b)?;
    let count = body::opt_bool(b, "count")?.then_some(COUNT_CAP);
    let page = state
        .db()
        .audit_page(caller.tenant(), &filter, after, limit, count)
        .await?;
    Ok(json::response(StatusCode::OK, written(page)))
}

/// `POST /audit/count`: `{"count": n, "capped": bool}`, exact with `exact` (every method reaches
/// it, as [`search`]).
pub async fn count(
    State(state): State<AppState>,
    caller: Caller,
    req: Request,
) -> Result<Response, ApiError> {
    let json = gated_body(&state, &caller, req).await?;
    let mut keys = FILTER_KEYS.to_vec();
    keys.push("exact");
    let b = body::object(&json, &keys)?;
    let filter = filter(b)?;
    let cap = (!body::opt_bool(b, "exact")?).then_some(COUNT_CAP);
    let c = state
        .db()
        .audit_count(caller.tenant(), &filter, cap)
        .await?;
    Ok(respond(
        StatusCode::OK,
        &json!({ "count": c.n, "capped": c.capped }),
    ))
}

/// Whether the caller holds `audit.read`: a signed-in user whose update right on the principal
/// model no record rule narrows. No principal model, no user or no right is `false`; it reads no
/// database. The one gate of the log on every channel (rule 9): MCP, export and search will call it
/// too; no other channel reads the log today.
pub(crate) fn reads_audit(state: &AppState, caller: &Caller) -> Result<bool, ApiError> {
    let Some(principal) = state.registry().principal() else {
        return Ok(false);
    };
    if caller.user.is_none() {
        return Ok(false);
    }
    let scope = related_scope(state, caller, principal.model, Operation::Update)?;
    Ok(administers(scope.map(|s| s.rows).as_ref()))
}

/// The rule of [`reads_audit`] on the update scope's rows: only an unnarrowed one.
fn administers(rows: Option<&Cond>) -> bool {
    rows == Some(&Cond::True)
}

fn refused(pointer: &str, message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, AUDIT_SEARCH, message).at(pointer)
}

/// The filter of a search or count body.
fn filter(b: &Map<String, Json>) -> Result<Filter, ApiError> {
    let kind = match b.get("kind") {
        None | Some(Json::Null) => None,
        // The refusal never repeats the caller's text, whatever its length.
        Some(Json::String(name)) => Some(
            KINDS
                .iter()
                .copied()
                .find(|k| k.as_str() == name)
                .ok_or_else(|| {
                    refused("/kind", "kind is no kind of audit record").fix(format!(
                        "use one of: {}",
                        KINDS.map(Kind::as_str).join(", ")
                    ))
                })?,
        ),
        Some(_) => return Err(refused("/kind", "kind must be a string")),
    };
    let actor = match b.get("actor") {
        None | Some(Json::Null) => None,
        Some(v) => Some(v.as_i64().filter(|n| *n > 0).ok_or_else(|| {
            refused(
                "/actor",
                "actor must be a user id (a positive whole number)",
            )
        })?),
    };
    let subject = match b.get("subject") {
        None | Some(Json::Null) => None,
        Some(Json::String(s))
            if !s.is_empty()
                && s.chars().count()
                    <= usize::try_from(SUBJECT_CHARS_MAX).unwrap_or(usize::MAX)
                && !s.contains('\0') =>
        {
            Some(s.clone())
        }
        Some(_) => {
            return Err(refused(
                "/subject",
                format!(
                    "subject must be a string of 1 to {SUBJECT_CHARS_MAX} characters without NUL"
                ),
            ));
        }
    };
    Ok(Filter {
        kind,
        actor,
        subject,
        from: instant(b, "from")?,
        to: instant(b, "to")?,
    })
}

/// An optional RFC 3339 instant at `key`, its offset within what Postgres holds (`+-15:59`).
fn instant(b: &Map<String, Json>, key: &str) -> Result<Option<String>, ApiError> {
    match b.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(s)) if zn_engine::compile::is_timestamp(s) && offset_held(s) => {
            Ok(Some(s.clone()))
        }
        Some(_) => Err(refused(
            &format!("/{key}"),
            format!(
                "{key} must be an RFC 3339 instant such as 2026-01-31T00:00:00Z, its offset \
                 within +-15:59"
            ),
        )),
    }
}

/// Whether the offset of an instant `is_timestamp` took is one Postgres holds: `Z`, or `+HH:MM` /
/// `-HH:MM` of at most [`OFFSET_MINUTES_MAX`] minutes.
fn offset_held(s: &str) -> bool {
    if s.ends_with('Z') {
        return true;
    }
    let Some(zone) = s.len().checked_sub(6).and_then(|at| s.get(at..)) else {
        return false;
    };
    let minutes = |p: Option<&str>| p.and_then(|p| p.parse::<u32>().ok());
    match (minutes(zone.get(1..3)), minutes(zone.get(4..6))) {
        (Some(h), Some(m)) => h * 60 + m <= OFFSET_MINUTES_MAX,
        _ => false,
    }
}

/// The optional cursor at `after`: only one a page answered as `next`.
fn after(b: &Map<String, Json>) -> Result<Option<After>, ApiError> {
    match b.get("after") {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(s)) if s.len() <= 64 => {
            After::parse(s).map(Some).ok_or_else(cursor_refused)
        }
        Some(_) => Err(cursor_refused()),
    }
}

fn cursor_refused() -> ApiError {
    refused("/after", "after must be the next cursor of an earlier page")
        .fix("send the next value of the page before, unchanged")
}

/// The gate every audit route passes first, then what only a caller with the right is told: the
/// method, a request key, and the body, read only now (a caller without the right never has its
/// body read: `no_route` for every method, header and body).
async fn gated_body(state: &AppState, caller: &Caller, req: Request) -> Result<Json, ApiError> {
    if !reads_audit(state, caller)? {
        return Err(no_route().await);
    }
    if req.method() != Method::POST {
        return Err(no_method().await);
    }
    if req.headers().contains_key(key::HEADER) {
        return Err(key::no_key_here());
    }
    let headers = req.headers().clone();
    let bytes = Bytes::from_request(req, state).await;
    json_body(&headers, bytes)
}

/// A search page's answer in one pass, holding the page's answer memory until it is written:
/// `{"capped"?, "count"?, "more", "next"?, "records"}`, keys in byte order as everywhere.
fn written(page: Page) -> json::Body {
    let mut out = Out::for_size(page.bytes);
    out.raw("{");
    let mut keys = First::new();
    if let Some(c) = page.count {
        out.key(&mut keys, "capped");
        out.bool(c.capped);
        out.key(&mut keys, "count");
        out.int(c.n);
    }
    out.key(&mut keys, "more");
    out.bool(page.more);
    if page.more
        && let Some(last) = page.records.last()
    {
        out.key(&mut keys, "next");
        out.string(&last.after.text());
    }
    out.key(&mut keys, "records");
    out.raw("[");
    let mut rows = First::new();
    for r in &page.records {
        out.next(&mut rows);
        record(&mut out, r);
    }
    out.raw("]}");
    out.body(page.bytes, page.memory)
}

/// One record as the answer shows it, never a hash.
fn record(out: &mut Out, r: &Record) {
    out.raw("{");
    let mut keys = First::new();
    out.key(&mut keys, "actor");
    match r.actor {
        Some(a) => out.int(a),
        None => out.raw("null"),
    }
    out.key(&mut keys, "at");
    out.string(&r.at);
    out.key(&mut keys, "detail");
    match &r.detail {
        Some(d) => out.json(d),
        None => out.raw("null"),
    }
    out.key(&mut keys, "kind");
    out.string(&r.kind);
    out.key(&mut keys, "seq");
    out.int(r.seq);
    out.key(&mut keys, "subject");
    match &r.subject {
        Some(s) => out.string(s),
        None => out.raw("null"),
    }
    out.key(&mut keys, "via");
    out.string(&r.via);
    out.raw("}");
}

#[cfg(test)]
mod tests;
