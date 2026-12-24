//! Hardening shared by every route: security headers, the request deadline, JSON-only bodies and
//! JSON answers for unknown routes and methods.

use std::task::Poll;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
    REFERRER_POLICY, STRICT_TRANSPORT_SECURITY, X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::Value as Json;
use zn_sql::{CommitWatch, DbError};

use crate::error::{ApiError, code};

/// Headers on every answer. The API serves JSON only, so the policy allows nothing to load or frame.
const HEADERS: [(HeaderName, &str); 8] = [
    (X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (X_FRAME_OPTIONS, "DENY"),
    (REFERRER_POLICY, "no-referrer"),
    (
        CONTENT_SECURITY_POLICY,
        "default-src 'none'; frame-ancestors 'none'; base-uri 'none'",
    ),
    (CACHE_CONTROL, "no-store"),
    (
        STRICT_TRANSPORT_SECURITY,
        "max-age=63072000; includeSubDomains",
    ),
    (
        HeaderName::from_static("cross-origin-opener-policy"),
        "same-origin",
    ),
    (
        HeaderName::from_static("cross-origin-resource-policy"),
        "same-origin",
    ),
];

/// Middleware: answers `500 ZN-H499` when a handler panics ([`caught`]; `503 ZN-H455` when it
/// panicked after its `COMMIT` was sent, [`panicked`]), `503 ZN-H419` when the
/// request runs past `deadline` (an upload excepted:
/// [`crate::files::exempt`]), and sets the security headers on every answer. A request cut off drops its open transaction, which rolls it back. One
/// cut off after its `COMMIT` was sent (the commit runs on to its answer, `Tx::commit`) may have
/// saved its change, so it answers `503 ZN-H455` (read before you repeat) instead. The deadline is
/// also the latest any logic call of the request may answer ([`zn_logic::runtime::within`]).
pub async fn layer(State(deadline): State<Duration>, req: Request, next: Next) -> Response {
    // An upload is bounded by its own settings instead (`ZN_FILES_UPLOAD_TIMEOUT_MS` and the
    // minimum rate, `crate::files`).
    if crate::files::exempt(&req) {
        let commits = CommitWatch::default();
        let run = caught(commits.watch(next.run(req))).await;
        let mut response = run.unwrap_or_else(|| panicked(&commits));
        let headers = response.headers_mut();
        for (name, value) in HEADERS {
            headers.insert(name, HeaderValue::from_static(value));
        }
        return response;
    }
    let commits = CommitWatch::default();
    let ends = std::time::Instant::now() + deadline;
    let run = caught(zn_logic::runtime::within(
        ends,
        commits.watch(next.run(req)),
    ));
    let mut response = match tokio::time::timeout(deadline, run).await {
        Ok(Some(response)) => response,
        Ok(None) => panicked(&commits),
        Err(_) if commits.sent() => ApiError::db(&DbError::CommitUnknown(
            "the request deadline passed while its commit was in flight".to_owned(),
        ))
        .into_response(),
        Err(_) => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            code::TIMEOUT,
            "the request took too long and was stopped",
        )
        .fix("narrow the request (filter, limit) or retry later")
        .into_response(),
    };
    let headers = response.headers_mut();
    for (name, value) in HEADERS {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// `404 ZN-H418` for a path no route serves.
pub async fn no_route() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, code::NO_ROUTE, "no such endpoint")
}

/// `405 ZN-H418` for a method a route does not serve.
pub async fn no_method() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        code::NO_ROUTE,
        "this endpoint does not accept that method",
    )
}

/// Whether the request declares a JSON body (`application/json`, any parameters).
fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
}

/// The request body as JSON. Requiring the JSON content type also keeps plain cross-site form posts
/// out (they cannot send it without a preflight).
///
/// # Errors
/// `415 ZN-H414` not JSON, `413 ZN-H413` over the body limit, `400 ZN-H400` malformed.
pub fn json_body(
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json, ApiError> {
    if !is_json(headers) {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            code::NOT_JSON,
            "the body must be JSON",
        )
        .fix("send Content-Type: application/json"));
    }
    let bytes = body.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                code::TOO_LARGE,
                "the body is larger than the server accepts",
            )
            .fix("split the request")
        } else {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                code::MALFORMED_JSON,
                "the body could not be read",
            )
        }
    })?;
    serde_json::from_slice(&bytes).map_err(|e| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            code::MALFORMED_JSON,
            format!(
                "the body is not valid JSON (line {}, column {})",
                e.line(),
                e.column()
            ),
        )
    })
}

// ── a panicking handler answers 500, its message never shown ──

/// Runs `run`, or `None` when it panics: the process's panic hook ([`crate::logging::panic_hook`])
/// logged where, and the payload is dropped unread, so no value, token or statement a panic message
/// carries reaches the answer or the logs; the caller answers with [`panicked`]. No allocation: the
/// future stays pinned on this one's stack.
pub async fn caught(run: impl Future<Output = Response>) -> Option<Response> {
    let mut run = std::pin::pin!(run);
    std::future::poll_fn(|cx| {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run.as_mut().poll(cx))) {
            Ok(Poll::Ready(response)) => Poll::Ready(Some(response)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => {
                drop(payload);
                Poll::Ready(None)
            }
        }
    })
    .await
}

/// The answer to a request whose handler panicked: `500 ZN-H499`, or `503 ZN-H455` (read before you
/// repeat) when its `COMMIT` had been sent, since the change may be saved. A JSON answer the observe
/// layer gives its request id ([`crate::observe::layer`]), so the client gets an answer instead of a
/// closed connection.
#[must_use]
pub fn panicked(commits: &CommitWatch) -> Response {
    if commits.sent() {
        return ApiError::db(&DbError::CommitUnknown(
            "the request panicked after its commit was sent".to_owned(),
        ))
        .into_response();
    }
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        code::INTERNAL,
        "internal error",
    )
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(content_type: Option<&'static str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(t) = content_type {
            h.insert(CONTENT_TYPE, HeaderValue::from_static(t));
        }
        h
    }

    #[test]
    fn bodies_must_be_declared_json_and_parse() {
        let ok = json_body(
            &headers(Some("Application/JSON; charset=utf-8")),
            Ok(Bytes::from_static(b"{\"a\": 1}")),
        );
        assert_eq!(ok, Ok(serde_json::json!({"a": 1})));
        for t in [None, Some("text/plain"), Some("application/jsonx")] {
            let e = json_body(&headers(t), Ok(Bytes::from_static(b"{}"))).err();
            assert_eq!(
                e.map(|e| (e.status, e.code)),
                Some((StatusCode::UNSUPPORTED_MEDIA_TYPE, code::NOT_JSON))
            );
        }
        let e = json_body(
            &headers(Some("application/json")),
            Ok(Bytes::from_static(b"{")),
        )
        .err();
        assert_eq!(e.as_ref().map(|e| e.code), Some(code::MALFORMED_JSON));
        assert!(e.is_some_and(|e| e.message.contains("line 1")));
    }

    #[test]
    fn every_header_value_is_valid() {
        for (name, value) in HEADERS {
            assert!(HeaderValue::from_str(value).is_ok(), "{name}");
        }
    }

    #[test]
    fn a_panicking_future_answers_500_and_others_pass_through() {
        let status = |r: Option<Response>| r.map(|r| r.status());
        let ran = zn_sql::block_on(async {
            let fine = caught(async { StatusCode::ACCEPTED.into_response() }).await;
            // Pending once, then ready: polled again through the catch.
            let mut once = false;
            let later = caught(std::future::poll_fn(move |cx| {
                if once {
                    Poll::Ready(StatusCode::CREATED.into_response())
                } else {
                    once = true;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            }))
            .await;
            let broke = caught(async {
                let fail = std::hint::black_box(true);
                assert!(!fail, "a test panic");
                StatusCode::OK.into_response()
            })
            .await;
            (status(fine), status(later), broke.is_none())
        });
        assert_eq!(
            ran,
            Ok((Some(StatusCode::ACCEPTED), Some(StatusCode::CREATED), true))
        );
        // Nothing committed: 500, as JSON. After a commit was sent: `tests/panics.rs` (`ZN-H455`).
        let answer = panicked(&CommitWatch::default());
        assert_eq!(answer.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            answer
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
    }
}
