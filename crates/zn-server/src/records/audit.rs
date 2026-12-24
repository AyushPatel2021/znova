//! The audit log's read model (docs/decisions.md 7.7 "Reading"): the framework model `zn.audit`,
//! read through its own two routes.
//!
//! ```text
//! POST /api/v1/audit/search  {kind?, actor?, subject?, from?, to?, limit?, after?, count?}
//! POST /api/v1/audit/count   {kind?, actor?, subject?, from?, to?, exact?}
//! ```
//!
//! Reading needs the right `audit.read`, held only by an account-wide administrator: the update
//! right on the principal model with no record rule narrowing it, the gate of `ZN-A616` (7.9
//! "Administrator means may update that user"). It is decided from the caller's cached roles alone,
//! before any database work, and a caller without it gets exactly the answer of a path no route
//! serves (`404 ZN-H418`): the log is unreadable, so it looks missing (rule 19). An API key whose
//! mask leaves out the update right on users has no right, through the same compile path.
//!
//! A search answers `{"records", "more", "next"?, "count"?, "capped"?}`: the tenant's records
//! newest first, `limit` of them (80 by default, a larger one gets `ZN_PAGE_MAX` and `next`), cut
//! earlier when their bytes pass the answer budget, `next` the cursor to send as `after` for the
//! page after the last one, and with `count` the count of every matching record stopped past
//! `COUNT_CAP` (`capped` says so). The count route gives the same count, exact with `exact`. Each is
//! one statement (zn-sql `audit::read`), every filter served by its own index. A value that is not
//! one the read takes is `400 ZN-A579`, with its pointer, before anything is sent.

use axum::body::Bytes;
use axum::extract::State;
use axum::extract::rejection::BytesRejection;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value as Json, json};
use zn_engine::registry::Operation;
use zn_sql::audit::{After, Filter, KINDS, Kind, Record, SUBJECT_CHARS_MAX};
use zn_sql::query::Cond;

use super::{COUNT_CAP, DEFAULT_LIMIT, body, related_scope};
use crate::caller::Caller;
use crate::error::{ApiError, json as respond};
use crate::harden::{json_body, no_route};
use crate::state::AppState;

/// `400`: a value the audit read does not take (`docs/error-codes.md`).
pub const AUDIT_SEARCH: &str = "ZN-A579";

/// The filter keys both routes take.
const FILTER_KEYS: [&str; 5] = ["kind", "actor", "subject", "from", "to"];

/// `POST /audit/search`.
pub async fn search(
    State(state): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    if !reads_audit(&state, &caller)? {
        return Err(no_route().await);
    }
    let json = json_body(&headers, bytes)?;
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
    let mut answer = Map::new();
    if let Some(c) = page.count {
        answer.insert("count".to_owned(), json!(c.n));
        answer.insert("capped".to_owned(), json!(c.capped));
    }
    answer.insert("more".to_owned(), json!(page.more));
    if page.more
        && let Some(last) = page.records.last()
    {
        answer.insert("next".to_owned(), json!(last.after.text()));
    }
    answer.insert(
        "records".to_owned(),
        Json::Array(page.records.iter().map(record).collect()),
    );
    Ok(respond(StatusCode::OK, &Json::Object(answer)))
}

/// `POST /audit/count`: `{"count": n, "capped": bool}`, exact with `exact`.
pub async fn count(
    State(state): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    if !reads_audit(&state, &caller)? {
        return Err(no_route().await);
    }
    let json = json_body(&headers, bytes)?;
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
/// database.
fn reads_audit(state: &AppState, caller: &Caller) -> Result<bool, ApiError> {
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
        Some(Json::String(name)) => Some(
            KINDS
                .iter()
                .copied()
                .find(|k| k.as_str() == name)
                .ok_or_else(|| {
                    refused("/kind", format!("{name:?} is no kind of audit record")).fix(format!(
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

/// An optional RFC 3339 instant at `key`.
fn instant(b: &Map<String, Json>, key: &str) -> Result<Option<String>, ApiError> {
    match b.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(s)) if zn_engine::compile::is_timestamp(s) => Ok(Some(s.clone())),
        Some(_) => Err(refused(
            &format!("/{key}"),
            format!("{key} must be an RFC 3339 instant such as 2026-01-31T00:00:00Z"),
        )),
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

/// One record as the answer shows it.
fn record(r: &Record) -> Json {
    json!({
        "seq": r.seq,
        "at": r.at,
        "kind": r.kind,
        "actor": r.actor,
        "via": r.via,
        "subject": r.subject,
        "detail": r.detail,
    })
}

#[cfg(test)]
mod tests;
