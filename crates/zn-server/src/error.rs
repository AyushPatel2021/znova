//! Request errors and their JSON body, shared with `zn-auth`: `{"code", "message", "pointer"?, "fix"?}`,
//! plus one list for errors that are many at once (`violations` of logic constraints).
//!
//! Every error has a stable `ZN-H4xx` code (`docs/error-codes.md`); filter and order problems keep
//! their `ZN-F2xx` code. Messages never carry stored values. Anything unexpected is logged with its
//! own code and answered with a generic `ZN-H499`, so internals never reach the caller.

use axum::http::StatusCode;
use axum::http::header::{CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json};
use std::time::Duration;
use zn_engine::compile::CompileError;
use zn_sql::DbError;

/// One error answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    /// JSON pointer into the request body (`/values/name`), when one part of it is at fault.
    pub pointer: Option<String>,
    pub fix: Option<String>,
    /// One extra member of the body, `(key, value)`: the `violations` of `ZN-H422`.
    pub extra: Option<Box<(&'static str, Json)>>,
    /// The `Retry-After` of the answer: set from [`DbError::retry_after`], the one source every
    /// channel uses.
    pub retry_after: Option<Duration>,
}

/// The stable codes of this crate.
pub mod code {
    pub const MALFORMED_JSON: &str = "ZN-H400";
    pub const NOT_SIGNED_IN: &str = "ZN-H401";
    pub const BAD_SHAPE: &str = "ZN-H402";
    pub const OUT_OF_SCOPE: &str = "ZN-H403";
    pub const UNKNOWN_HOST: &str = "ZN-H404";
    pub const NO_MODEL: &str = "ZN-H405";
    pub const NO_RECORD: &str = "ZN-H406";
    pub const UNKNOWN_FIELD: &str = "ZN-H407";
    pub const NOT_WRITABLE: &str = "ZN-H408";
    pub const BAD_VALUE: &str = "ZN-H409";
    pub const REQUIRED: &str = "ZN-H410";
    pub const NO_REFERENCE: &str = "ZN-H411";
    pub const LIST_TOO_LONG: &str = "ZN-H412";
    pub const TOO_LARGE: &str = "ZN-H413";
    pub const NOT_JSON: &str = "ZN-H414";
    pub const VERSION: &str = "ZN-H415";
    pub const UNIQUE: &str = "ZN-H416";
    pub const REFERENCED: &str = "ZN-H417";
    pub const NO_ROUTE: &str = "ZN-H418";
    pub const TIMEOUT: &str = "ZN-H419";
    pub const UNAVAILABLE: &str = "ZN-H420";
    pub const HIDDEN_TARGETS: &str = "ZN-H421";
    pub const CONSTRAINT: &str = "ZN-H422";
    pub const LOGIC: &str = "ZN-H423";
    pub const NO_ACTION: &str = "ZN-H424";
    pub const NOT_A_USER: &str = "ZN-H425";
    pub const INTERNAL: &str = "ZN-H499";
    pub const TENANT_HELD: &str = "ZN-H426";
    pub const NOT_APPLICABLE: &str = "ZN-H427";
    pub const BUSY: &str = "ZN-H452";
    pub const SLOW: &str = "ZN-H453";
    pub const LOCKED: &str = "ZN-H454";
    pub const COMMIT_UNKNOWN: &str = "ZN-H455";
    /// `400`: an `after` cursor that is not one this read gave (`records/cursor.rs`).
    pub const BAD_CURSOR: &str = "ZN-H457";
    /// `400`: an `Idempotency-Key` malformed, repeated or on a route that takes none.
    pub const BAD_KEY: &str = "ZN-H470";
    /// `422`: the key was used for another request (route, path or body differ).
    pub const KEY_REUSED: &str = "ZN-H471";
    /// `409` with `Retry-After`: the key belongs to a request still running.
    pub const KEY_IN_FLIGHT: &str = "ZN-H472";
    /// `422`: the answer is larger than a key keeps; nothing was saved.
    pub const KEY_ANSWER_TOO_LARGE: &str = "ZN-H473";
    /// `503` with `Retry-After`: the tenant holds its share of the request slots (`inflight.rs`).
    pub const TENANT_IN_FLIGHT: &str = "ZN-H441";
    /// `503` with `Retry-After`: every request slot of the process is in use (`inflight.rs`).
    pub const ALL_IN_FLIGHT: &str = "ZN-H442";
    /// `503`: a start waiting for `zn migrate`: the installed schema is not one this release serves
    /// (`schema.rs`).
    pub const SCHEMA_BEHIND: &str = "ZN-H495";
    /// `503`: a start waiting for `zn migrate` could not read the installed schema; it tries again.
    pub const SCHEMA_UNREAD: &str = "ZN-H502";
    /// Logged: a refresh of the held tenants failed and kept the last view (`holds.rs`); several in
    /// a row take readiness down.
    pub const HOLDS_UNREAD: &str = "ZN-H505";
    /// Logged: a read of the host change log failed and kept the host cache as it was
    /// (`tenant/changes.rs`); the TTL bounds what it serves.
    pub const HOST_CHANGES_UNREAD: &str = "ZN-H507";
    /// Refused by the admission check: the tenant is suspended (`admission.rs`); an HTTP caller gets
    /// `404 ZN-H404`, exactly like a host nobody serves.
    pub const TENANT_SUSPENDED: &str = "ZN-H510";
    /// Logged: a read of the suspended tenants failed and kept the last view (`suspended.rs`);
    /// several in a row take readiness down, and at start it refuses the start.
    pub const SUSPENDED_UNREAD: &str = "ZN-H512";
    /// The relaxed columns could not be read at start or in a refresh (docs/decisions.md section 3
    /// "A field made optional during a rolling deploy"): every keyset page fails closed until a
    /// read succeeds.
    pub const RELAXED_UNREAD: &str = "ZN-H538";
    /// A relaxed-column view trusted for less than the oldest a view gets between refreshes.
    pub const RELAXED_SHORT_TRUST: &str = "ZN-H660";
    /// `403`: the record password route used by a caller that is not an account-wide administrator
    /// (`records/password.rs`, docs/decisions.md 7.9).
    pub const PASSWORD_ADMIN: &str = "ZN-A616";
    /// `403`: the record password route on the caller's own record once its credential is no longer
    /// the operator's setup one (`records/password.rs`, docs/decisions.md 7.9).
    pub const OWN_PASSWORD: &str = "ZN-A617";
    /// `403`: a number given on a create by a caller without `sequence.manage`
    /// (`records/sequence.rs`, docs/decisions.md 7.17).
    pub const SEQUENCE_EXPLICIT: &str = "ZN-H810";
    /// `409`: an update writing a numbered field (`records/changes.rs`, docs/decisions.md 7.17).
    pub const SEQUENCE_IMMUTABLE: &str = "ZN-H811";
    /// `409`: an update moving a numbered record into another series, or a draw whose record has
    /// no series date or keeps a number of another period (`records/sequence.rs`, decisions 7.17).
    pub const SEQUENCE_SERIES: &str = "ZN-H812";
    /// `403`: a write that only an account administrator makes (a user record created or deleted,
    /// or its roles, companies, active marker or login changed) by a caller who is not one
    /// (`records/apply.rs`, [`crate::caller::Caller::account_admin`], docs/decisions.md 7.9).
    pub const ACCOUNT_ADMIN: &str = "ZN-A630";
    /// `429` with `Retry-After`: the caller's write allowance is spent for now (`writes.rs`,
    /// docs/decisions.md 8 "Writes per principal").
    pub const WRITE_ALLOWANCE: &str = "ZN-H443";
    /// `409`: a write to, a new reference to or a delete of a record a delete job is deleting
    /// (`records/apply.rs`, docs/decisions.md 2.2 "Deletes too big for one request").
    pub const BEING_DELETED: &str = "ZN-H444";
    /// `422`: a write whose row fails a caller check of its model, judged under the caller's
    /// context (`records/callers.rs`, docs/decisions.md 2.2 "Caller checks").
    pub const CALLER_CHECK: &str = "ZN-H950";
    /// `503` with `Retry-After`: an aggregate read (a group, an exact count) found no slot of the
    /// aggregate share within its wait (`ZN-S337`, docs/decisions.md 8 "Aggregate share").
    pub const AGGREGATE_BUSY: &str = "ZN-H731";
    /// `422`: a money value with a non-zero digit past its currency's decimals (`ZN-S361`, or the
    /// Rust check of an action argument), never rounded (docs/decisions.md 7.20 part 4).
    pub const MONEY_FIT: &str = "ZN-H870";
    /// `409`: a sum of children's money mixes currencies (`ZN-S362`, docs/decisions.md 7.20 part 5).
    pub const MONEY_MIXED: &str = "ZN-H871";
    /// `422`: a currency's decimals outside 0 to 18 on a write of the currency model
    /// (docs/decisions.md 7.20 part 2).
    pub const CURRENCY_DECIMALS: &str = "ZN-H872";
    /// `409`: an update names a currency's decimals, which change through their own route
    /// (docs/decisions.md 7.20 part 2).
    pub const DECIMALS_NAMED: &str = "ZN-H873";
    /// `409` with `Retry-After`: a write's settle met a row whose computed values or constraint a
    /// delete job relies on (`records/apply.rs`, docs/decisions.md 2.2, part 3b; #833).
    pub const RELIED: &str = "ZN-H446";
    /// `409`: an update or a delete of a record its model's `immutable_when` locks
    /// (`records/locked.rs`, docs/decisions.md 2.2 "Locked records").
    pub const IMMUTABLE: &str = "ZN-H449";
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            pointer: None,
            fix: None,
            extra: None,
            retry_after: None,
        }
    }

    #[must_use]
    pub fn at(mut self, pointer: impl Into<String>) -> Self {
        self.pointer = Some(pointer.into());
        self
    }

    #[must_use]
    pub fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    /// `400` with a pointer: the body does not have the expected shape.
    pub fn shape(pointer: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code::BAD_SHAPE, message).at(pointer)
    }

    /// `404`: the model does not exist or the caller has no right on it; the two look the same.
    #[must_use]
    pub fn no_model(model: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            code::NO_MODEL,
            format!("model {model:?} is not found"),
        )
    }

    /// `404`: the record does not exist or the caller may not touch it; the two look the same.
    #[must_use]
    pub fn no_record(id: i64) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            code::NO_RECORD,
            format!("record {id} is not found"),
        )
    }

    /// The first compile error, with its pointer placed under `prefix` (`/filter`, `/order`).
    #[must_use]
    pub fn compile(errors: &[CompileError], prefix: &str) -> Self {
        let Some(e) = errors.first() else {
            return Self::internal("an empty compile error list");
        };
        if e.code == "ZN-F299" {
            return Self::internal(&e.to_string());
        }
        let mut out = Self::new(StatusCode::BAD_REQUEST, e.code, e.message.clone())
            .at(format!("{prefix}{}", e.pointer));
        out.fix.clone_from(&e.fix);
        out
    }

    /// `500`: logs `detail` and answers without it.
    pub fn internal(detail: &str) -> Self {
        tracing::error!(detail, "internal error");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            code::INTERNAL,
            "internal error",
        )
    }

    /// A database failure that no handler expected, for every channel (`docs/decisions.md` section
    /// 8, "Limits per lane"): every connection busy `503 ZN-H452`, a statement past its bound `503
    /// ZN-H453`, a lock wait past its bound or a transaction lost to another (a deadlock `40P01`, a
    /// serialization failure `40001`; rolled back, so nothing was saved, #762) `409 ZN-H454`, the
    /// transaction ended by the server `503
    /// ZN-H419` (as the request deadline), the connection lost before a commit was answered `503
    /// ZN-H455` (no `Retry-After`: read before repeating), Postgres unreachable `503 ZN-H420`,
    /// anything else `500`. `Retry-After` comes from [`DbError::retry_after`]. The log line carries
    /// the lane or SQLSTATE (and the route, from the request's span); the answer never says which
    /// tenant or which statement.
    #[must_use]
    pub fn db(e: &DbError) -> Self {
        let mut answer = Self::db_answer(e);
        answer.retry_after = e.retry_after();
        answer
    }

    fn db_answer(e: &DbError) -> Self {
        let unavailable = || {
            Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                code::UNAVAILABLE,
                "the database is unavailable; retry later",
            )
        };
        match e {
            DbError::Busy { lane, waited_ms } => {
                tracing::warn!(
                    code = code::BUSY,
                    lane = lane.name(),
                    waited_ms,
                    "no connection free"
                );
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    code::BUSY,
                    "the database is busy; retry shortly",
                )
            }
            // A read waits only behind a schema change holding its table.
            DbError::ReadLocked { lane, sqlstate, .. } => read_locked(*lane, sqlstate),
            DbError::Query {
                sqlstate: Some(s), ..
            } if s == zn_sql::QUERY_CANCELED => {
                tracing::warn!(code = code::SLOW, sqlstate = %s, "a statement ran past its bound");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    code::SLOW,
                    "the database took too long for this request",
                )
                .fix("narrow the request (filter, limit), use the capped count, or retry later")
            }
            DbError::Query {
                sqlstate: Some(s), ..
            } if [
                zn_sql::LOCK_NOT_AVAILABLE,
                zn_sql::DEADLOCK_DETECTED,
                zn_sql::SERIALIZATION_FAILURE,
            ]
            .contains(&s.as_str()) =>
            {
                lost_to_another(s)
            }
            DbError::Ended(_) => {
                tracing::warn!(code = code::TIMEOUT, error = %e, "the server ended the transaction");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    code::TIMEOUT,
                    "the request took too long and was stopped",
                )
                .fix("narrow the request (filter, limit) or retry later")
            }
            DbError::CommitUnknown(_) => {
                tracing::warn!(
                    code = code::COMMIT_UNKNOWN,
                    error = %e,
                    "the connection was lost before a commit was answered"
                );
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    code::COMMIT_UNKNOWN,
                    "the outcome is unknown: the change may or may not have been saved",
                )
                .fix(
                    "repeat it with the same Idempotency-Key (after a 429, wait its Retry-After), \
                     or read the record first when you sent none",
                )
            }
            DbError::Connect(_) => {
                tracing::warn!(error = %e, "database unavailable");
                unavailable()
            }
            DbError::Limits(_) | DbError::OldServer(_) => {
                tracing::error!(error = %e, "a database connection was refused for its settings");
                unavailable()
            }
            // Appended (C5b): the answer memory stayed full for the wait; busy, never too big.
            DbError::AnswerMemory {
                tenant_share,
                waited_ms,
            } => answer_memory_busy(*tenant_share, *waited_ms),
            // Appended (#741): rows below a delete kept changing while its walk locked them.
            DbError::Unsettled { tries } => walk_unsettled(*tries),
            // Appended (#606): the aggregate share had no slot within its wait.
            DbError::AggregateBusy {
                tenant_share,
                waited_ms,
            } => aggregate_busy(*tenant_share, *waited_ms),
            // Appended (MO2b): a money refusal with no model to name its field from.
            DbError::Money { .. } => Self::money(e, None),
            _ => Self::internal(&e.to_string()),
        }
    }

    /// The flat JSON body.
    #[must_use]
    pub fn body(&self) -> Json {
        let mut body = Map::new();
        body.insert("code".into(), Json::from(self.code));
        body.insert("message".into(), Json::from(self.message.as_str()));
        if let Some(p) = &self.pointer {
            body.insert("pointer".into(), Json::from(p.as_str()));
        }
        if let Some(f) = &self.fix {
            body.insert("fix".into(), Json::from(f.as_str()));
        }
        if let Some((key, value)) = self.extra.as_deref() {
            body.insert((*key).into(), value.clone());
        }
        Json::Object(body)
    }

    /// A read's database error (#844): a value Postgres refuses for its type or range (SQLSTATE
    /// class `22`, which the engine's checks should have caught first) is `400 ZN-F204` with
    /// generic text and no pointer, logged at `warn` with its code and SQLSTATE only, never the
    /// value; anything else as [`ApiError::db`]. Only reads use it: on a write a class 22 error
    /// is answered by the write's own mapping, and here it could hide a server fault.
    #[must_use]
    pub fn read(e: &DbError) -> Self {
        match e.sqlstate() {
            Some(s) if s.starts_with("22") => {
                tracing::warn!(
                    code = zn_engine::check::code::VALUE_TYPE,
                    sqlstate = %s,
                    "the database refused a value of a read"
                );
                Self::new(
                    StatusCode::BAD_REQUEST,
                    zn_engine::check::code::VALUE_TYPE,
                    "a value is invalid for its type or out of range",
                )
            }
            _ => Self::db(e),
        }
    }
}

impl From<DbError> for ApiError {
    fn from(e: DbError) -> Self {
        Self::db(&e)
    }
}

/// A JSON response with `status`.
pub fn json(status: StatusCode, body: &Json) -> Response {
    let mut response = (status, body.to_string()).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = json(self.status, &self.body());
        if let Some(wait) = self.retry_after {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(wait.as_secs().max(1)));
        }
        response
    }
}

/// `503 ZN-H452` for `ZN-S335`: the answer memory stayed full for the wait (C5b; busy, never too
/// big). The log line says which bound held it, never the tenant.
fn answer_memory_busy(tenant_share: bool, waited_ms: u64) -> ApiError {
    tracing::warn!(
        code = code::BUSY,
        zn_sql = "ZN-S335",
        tenant_share,
        waited_ms,
        "no answer memory came within the wait"
    );
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        code::BUSY,
        "the server is busy answering other reads; retry shortly",
    )
}

// ── a delete's walk that did not settle | rows attached during a walk (#741) ──

/// `409 ZN-H454` for [`DbError::Unsettled`]: other changes kept adding or moving rows below a
/// deleted record while its walk locked them, `tries` walks in a row; nothing was deleted, and a
/// retry shortly usually finds them done (`Retry-After` from [`DbError::retry_after`]).
fn walk_unsettled(tries: u32) -> ApiError {
    tracing::warn!(code = code::LOCKED, tries, "a delete's walk did not settle");
    ApiError::new(
        StatusCode::CONFLICT,
        code::LOCKED,
        "other changes kept adding or moving rows below this record; retry shortly",
    )
}

// ── the aggregate share | docs/decisions.md 8 "Aggregate share" (#606) ──

/// `503 ZN-H731` for [`DbError::AggregateBusy`]: no aggregate slot came within the wait; nothing was
/// sent. The log line says which bound held it (`tenant_share`), never the tenant; the answer is one
/// for both bounds, so a caller never learns another tenant's load (`Retry-After` from
/// [`DbError::retry_after`]).
fn aggregate_busy(tenant_share: bool, waited_ms: u64) -> ApiError {
    tracing::warn!(
        code = code::AGGREGATE_BUSY,
        zn_sql = "ZN-S337",
        tenant_share,
        waited_ms,
        "no aggregate slot came within the wait"
    );
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        code::AGGREGATE_BUSY,
        "the server is busy with other totals and groups; retry shortly",
    )
}

// ── a write that lost to another change | #762 ──

/// `409 ZN-H454`: a write's lock wait ran past its bound (`55P03`), or the write lost a deadlock
/// (`40P01`) or a serialization conflict (`40001`) and was rolled back; the log line says which.
fn lost_to_another(sqlstate: &str) -> ApiError {
    let what = if sqlstate == zn_sql::LOCK_NOT_AVAILABLE {
        "a lock wait ran past its bound"
    } else {
        "a transaction lost to another"
    };
    tracing::warn!(code = code::LOCKED, sqlstate, "{what}");
    ApiError::new(
        StatusCode::CONFLICT,
        code::LOCKED,
        "another change holds this record; retry shortly",
    )
}

/// `503`, busy: a read waited behind a schema change (`55P03`) or lost a deadlock there (`40P01`),
/// never a conflict over a record; the log line names the SQLSTATE it saw.
fn read_locked(lane: zn_sql::Lane, sqlstate: &str) -> ApiError {
    let what = if sqlstate == zn_sql::DEADLOCK_DETECTED {
        "a read lost a deadlock behind a schema change"
    } else {
        "a read waited past its lock bound behind a schema change"
    };
    tracing::warn!(code = code::BUSY, lane = lane.name(), sqlstate, "{what}");
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        code::BUSY,
        "the database is busy; retry shortly",
    )
}

// ── Money refusals (docs/decisions.md 7.20 parts 4 and 5, MO2b) ──

impl ApiError {
    /// A [`DbError::Money`] as an answer at `pointer` (the field its index names, `/values/<field>`):
    /// `422 ZN-H870` a value that does not fit its currency (`ZN-S361`), `409 ZN-H871` a sum mixing
    /// currencies (`ZN-S362`), `422 ZN-H411` no currency with decimals behind a value (`ZN-S365`,
    /// the missing reference's code), `500` decimals out of range (`ZN-S363`, which the write check
    /// `ZN-H872` keeps out). Names the field only, never the decimals or the currency. Anything
    /// else as [`ApiError::db`].
    #[must_use]
    pub fn money(e: &DbError, pointer: Option<String>) -> Self {
        use zn_sql::money::MoneyState;
        let DbError::Money { state, .. } = e else {
            return Self::db(e);
        };
        let (status, code, message) = match state {
            MoneyState::Fit => (
                StatusCode::UNPROCESSABLE_ENTITY,
                code::MONEY_FIT,
                "an amount has more decimals than its currency keeps",
            ),
            MoneyState::Mixed => (
                StatusCode::CONFLICT,
                code::MONEY_MIXED,
                "a total adds amounts in another currency",
            ),
            MoneyState::NoCurrency => (
                StatusCode::UNPROCESSABLE_ENTITY,
                code::NO_REFERENCE,
                "an amount names no currency with decimals",
            ),
            MoneyState::Decimals => return Self::internal(&e.to_string()),
        };
        let answer = Self::new(status, code, message);
        match pointer {
            Some(p) => answer.at(p),
            None => answer,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_body_is_flat_and_optional_parts_are_left_out() {
        let e = ApiError::shape("/values/name", "expected a string").fix("send text");
        assert_eq!(
            e.body(),
            serde_json::json!({"code": "ZN-H402", "message": "expected a string",
                               "pointer": "/values/name", "fix": "send text"})
        );
        let e = ApiError::no_record(4);
        assert_eq!(
            e.body(),
            serde_json::json!({"code": "ZN-H406", "message": "record 4 is not found"})
        );
        assert_eq!(e.status, StatusCode::NOT_FOUND);
        assert_eq!(ApiError::no_model("a:b").status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn compile_errors_keep_their_code_under_a_prefix() {
        let errors = [CompileError {
            code: "ZN-F201",
            pointer: "/and/0/0".into(),
            message: "no field".into(),
            fix: Some("use one of: a".into()),
        }];
        let e = ApiError::compile(&errors, "/filter");
        assert_eq!(
            (e.code, e.pointer.as_deref(), e.fix.as_deref()),
            ("ZN-F201", Some("/filter/and/0/0"), Some("use one of: a"))
        );
        assert_eq!(ApiError::compile(&[], "").code, code::INTERNAL);
        let bug = [CompileError {
            code: "ZN-F299",
            pointer: String::new(),
            message: "invariant".into(),
            fix: None,
        }];
        assert_eq!(ApiError::compile(&bug, "").code, code::INTERNAL);
    }

    #[test]
    fn database_errors_hide_details() {
        let down = ApiError::from(DbError::Connect("refused at 10.0.0.1".into()));
        assert_eq!(
            (down.status, down.code),
            (StatusCode::SERVICE_UNAVAILABLE, code::UNAVAILABLE)
        );
        assert!(!down.message.contains("10.0.0.1"));
        let other = ApiError::from(DbError::Decode("oid 9".into()));
        assert_eq!(
            (other.status, other.code, other.message.as_str()),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                code::INTERNAL,
                "internal error"
            )
        );
        let response = ApiError::no_record(1).into_response();
        assert_eq!(
            response.headers().get(CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/json"))
        );
        assert_eq!(response.headers().get(RETRY_AFTER), None);
    }

    #[test]
    fn each_limit_failure_has_its_answer_and_retry_after() {
        let query = |s: &str| DbError::Query {
            sqlstate: Some(s.to_owned()),
            constraint: None,
            message: "canceling statement due to statement timeout on tenant 41".into(),
        };
        let busy = |lane| DbError::Busy {
            lane,
            waited_ms: 1000,
        };
        let cases = [
            (
                busy(zn_sql::Lane::Write),
                StatusCode::SERVICE_UNAVAILABLE,
                code::BUSY,
                Some("1"),
            ),
            (
                busy(zn_sql::Lane::Range),
                StatusCode::SERVICE_UNAVAILABLE,
                code::BUSY,
                Some("1"),
            ),
            (
                query("57014"),
                StatusCode::SERVICE_UNAVAILABLE,
                code::SLOW,
                Some("2"),
            ),
            (
                DbError::ReadLocked {
                    lane: zn_sql::Lane::Range,
                    sqlstate: zn_sql::LOCK_NOT_AVAILABLE,
                    message: "canceling statement due to lock timeout".into(),
                },
                StatusCode::SERVICE_UNAVAILABLE,
                code::BUSY,
                Some("1"),
            ),
            (
                query("55P03"),
                StatusCode::CONFLICT,
                code::LOCKED,
                Some("1"),
            ),
            (
                DbError::Ended(
                    "terminating connection due to idle-in-transaction timeout (25P03)".into(),
                ),
                StatusCode::SERVICE_UNAVAILABLE,
                code::TIMEOUT,
                None,
            ),
            (
                DbError::Ended("connection closed".into()),
                StatusCode::SERVICE_UNAVAILABLE,
                code::TIMEOUT,
                None,
            ),
            (
                DbError::CommitUnknown("connection closed".into()),
                StatusCode::SERVICE_UNAVAILABLE,
                code::COMMIT_UNKNOWN,
                None,
            ),
            (
                DbError::Limits("the write lane asked for statement_timeout = 5000 ms".into()),
                StatusCode::SERVICE_UNAVAILABLE,
                code::UNAVAILABLE,
                None,
            ),
            (
                DbError::OldServer("170004".into()),
                StatusCode::SERVICE_UNAVAILABLE,
                code::UNAVAILABLE,
                None,
            ),
            (
                query("23505"),
                StatusCode::INTERNAL_SERVER_ERROR,
                code::INTERNAL,
                None,
            ),
        ];
        for (e, status, code, retry) in cases {
            let answer = ApiError::db(&e);
            assert_eq!((answer.status, answer.code), (status, code), "{e}");
            // The answer never names a tenant, a statement or a setting (rule 19).
            for hidden in ["41", "tenant", "statement_timeout", "5000", "SELECT"] {
                assert!(!answer.message.contains(hidden), "{}", answer.message);
            }
            let response = answer.into_response();
            assert_eq!(
                response
                    .headers()
                    .get(RETRY_AFTER)
                    .map(HeaderValue::as_bytes),
                retry.map(str::as_bytes),
                "{e}"
            );
        }
        assert_eq!(ApiError::no_record(1).retry_after, None);
    }

    #[test]
    fn every_channel_sees_the_same_retry_after() {
        let query = |s: &str| DbError::Query {
            sqlstate: Some(s.to_owned()),
            constraint: None,
            message: "x".into(),
        };
        // Every channel sees the same wait: the answer's header agrees with `DbError::retry_after`,
        // which zn-auth's answers use.
        for e in [
            query("57014"),
            query("55P03"),
            query("40P01"),
            query("40001"),
            DbError::Busy {
                lane: zn_sql::Lane::Write,
                waited_ms: 1,
            },
            DbError::ReadLocked {
                lane: zn_sql::Lane::Point,
                sqlstate: zn_sql::DEADLOCK_DETECTED,
                message: "x".into(),
            },
            DbError::CommitUnknown("x".into()),
            DbError::Unsettled { tries: 3 },
        ] {
            let response = ApiError::db(&e).into_response();
            let header = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|h| h.to_str().ok())
                .map(str::to_owned);
            let shared = e.retry_after().map(|d| d.as_secs().to_string());
            assert_eq!(header, shared, "{e}");
        }
    }

    // ── a delete's walk that did not settle | rows attached during a walk (#741) ──

    #[test]
    fn a_walk_that_did_not_settle_is_a_conflict_to_retry_shortly() {
        let answer = ApiError::db(&DbError::Unsettled { tries: 3 });
        assert_eq!(
            (answer.status, answer.code),
            (StatusCode::CONFLICT, code::LOCKED)
        );
        assert!(
            answer.message.contains("retry shortly"),
            "{}",
            answer.message
        );
        let response = answer.into_response();
        assert_eq!(
            response
                .headers()
                .get(RETRY_AFTER)
                .map(HeaderValue::as_bytes),
            Some(&b"1"[..])
        );
    }

    // ── the aggregate share (#606) ──

    #[test]
    fn a_busy_aggregate_share_is_one_answer_for_both_bounds() {
        let answer = |tenant_share| {
            ApiError::db(&DbError::AggregateBusy {
                tenant_share,
                waited_ms: 1000,
            })
        };
        let (tenant, total) = (answer(true), answer(false));
        assert_eq!(tenant.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(tenant.code, code::AGGREGATE_BUSY);
        assert_eq!(tenant.retry_after, Some(std::time::Duration::from_secs(1)));
        // The bound is never part of the answer.
        assert_eq!(tenant.body(), total.body());
        assert_eq!(tenant.retry_after, total.retry_after);
        assert_eq!(
            tenant.body(),
            serde_json::json!({"code": "ZN-H731",
                               "message": "the server is busy with other totals and groups; retry shortly"})
        );
        let response = tenant.into_response();
        assert_eq!(
            response
                .headers()
                .get(RETRY_AFTER)
                .map(HeaderValue::as_bytes),
            Some(&b"1"[..])
        );
    }

    // ── a write that lost to another change | #762 ──

    #[test]
    fn a_transaction_lost_to_another_is_a_conflict_to_retry_shortly() {
        for state in ["40P01", "40001"] {
            let e = DbError::Query {
                sqlstate: Some(state.to_owned()),
                constraint: None,
                message: "deadlock detected: Process 41 waits for ShareLock on relation 5000"
                    .into(),
            };
            let answer = ApiError::db(&e);
            assert_eq!(
                (answer.status, answer.code),
                (StatusCode::CONFLICT, code::LOCKED),
                "{state}"
            );
            // Postgres's detail names processes and relations: never in the answer (rule 19).
            for hidden in ["41", "5000", "deadlock", "Process", "relation"] {
                assert!(!answer.message.contains(hidden), "{}", answer.message);
            }
            let response = answer.into_response();
            assert_eq!(
                response
                    .headers()
                    .get(RETRY_AFTER)
                    .map(HeaderValue::as_bytes),
                Some(&b"1"[..]),
                "{state}"
            );
        }
    }

    #[test]
    fn a_value_a_read_refuses_is_400_without_the_value_and_other_errors_keep_theirs() {
        let query = |s: &str, message: &str| DbError::Query {
            sqlstate: Some(s.to_owned()),
            constraint: None,
            message: message.into(),
        };
        for state in ["22003", "22021", "22008", "22012", "22P02"] {
            let e = ApiError::read(&query(state, "value zq-canary-844 out of range"));
            assert_eq!(
                (e.status, e.code),
                (StatusCode::BAD_REQUEST, "ZN-F204"),
                "{state}"
            );
            assert_eq!(e.pointer, None);
            let shown = format!("{} {:?} {}", e.message, e, e.body());
            assert!(!shown.contains("zq-canary-844"), "{shown}");
        }
        // Outside class 22, the answer `ApiError::db` gives.
        let slow = ApiError::read(&query("57014", "canceling statement"));
        assert_eq!(
            (slow.status, slow.code),
            (StatusCode::SERVICE_UNAVAILABLE, code::SLOW)
        );
        let other = ApiError::read(&query("23505", "duplicate"));
        assert_eq!(
            (other.status, other.code),
            (
                ApiError::db(&query("23505", "duplicate")).status,
                ApiError::db(&query("23505", "duplicate")).code
            )
        );
    }

    #[test]
    fn a_money_refusal_answers_at_its_field_and_names_no_value() {
        use zn_sql::money::MoneyState;
        let refused = |state| DbError::Money {
            state,
            at: Some(1),
            row: Some(42),
        };
        let at = Some("/values/amount".to_owned());
        for (state, status, code) in [
            (MoneyState::Fit, StatusCode::UNPROCESSABLE_ENTITY, "ZN-H870"),
            (MoneyState::Mixed, StatusCode::CONFLICT, "ZN-H871"),
            (
                MoneyState::NoCurrency,
                StatusCode::UNPROCESSABLE_ENTITY,
                "ZN-H411",
            ),
        ] {
            let e = ApiError::money(&refused(state), at.clone());
            assert_eq!((e.status, e.code), (status, code), "{state:?}");
            assert_eq!(e.pointer.as_deref(), Some("/values/amount"));
            assert!(!e.message.contains("42"), "{}", e.message);
            assert_eq!(ApiError::money(&refused(state), None).pointer, None);
        }
        let range = ApiError::money(&refused(MoneyState::Decimals), at);
        assert_eq!(range.status, StatusCode::INTERNAL_SERVER_ERROR);
        // Another database error is answered as any other.
        let other = DbError::Connect("x".into());
        assert_eq!(
            ApiError::money(&other, None).code,
            ApiError::db(&other).code
        );
        // The general answer of a database error routes a money refusal here.
        assert_eq!(
            ApiError::db_answer(&refused(MoneyState::Mixed)).code,
            "ZN-H871"
        );
    }
}
