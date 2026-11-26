//! Request errors and their JSON body, shared with `zn-auth`: `{"code", "message", "pointer"?, "fix"?}`,
//! plus one list for errors that are many at once (`violations` of logic constraints).
//!
//! Every error has a stable `ZN-H4xx` code (`docs/error-codes.md`); filter and order problems keep
//! their `ZN-F2xx` code. Messages never carry stored values. Anything unexpected is logged with its
//! own code and answered with a generic `ZN-H499`, so internals never reach the caller.

use axum::http::StatusCode;
use axum::http::header::{CONTENT_TYPE, HeaderValue};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value as Json};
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

    /// A database failure that no handler expected: `503` when Postgres is unreachable, else `500`.
    #[must_use]
    pub fn db(e: &DbError) -> Self {
        match e {
            DbError::Connect(_) => {
                tracing::warn!(error = %e, "database unavailable");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    code::UNAVAILABLE,
                    "the database is unavailable; retry later",
                )
            }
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
        json(self.status, &self.body())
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
    }
}
