//! A panic never shows its message (CLAUDE.md rules 11 and 19; docs/decisions.md section 8
//! "Observability as built", "Panics"): a handler that panics with a canary payload answers a JSON
//! `500 ZN-H499` carrying its request id, the server keeps serving, and neither the answer nor any log
//! line holds the canary; a panic on another thread logs its location only.
//!
//! Its own test binary: the panic hook is process-wide, so it is installed here and taken away again
//! before any assertion, so a failing assertion still prints its message.
mod common;

use std::sync::OnceLock;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::from_fn;
use axum::routing::get;
use common::{ACME, Result, Server, USER};
use serde_json::Value as Json;
use tower::ServiceExt;
use zn_obs::queue::Memory;
use zn_server::logging::{self, Format};
use zn_server::observe::Settings;

/// The log lines of this test binary, captured once.
fn capture() -> &'static (Memory, Option<logging::Logs>) {
    static LOGS: OnceLock<(Memory, Option<logging::Logs>)> = OnceLock::new();
    LOGS.get_or_init(|| {
        let memory = Memory::default();
        let started = logging::start(
            Some("info"),
            tracing::Level::INFO,
            Format::Json,
            1 << 16,
            64 << 20,
            Box::new(memory.clone()),
        );
        assert!(started.is_ok(), "{started:?}");
        (memory, started.ok())
    })
}

/// Everything written so far, flushed first.
fn log_text() -> String {
    let (memory, logs) = capture();
    if let Some(l) = logs {
        assert!(
            l.flush(Duration::from_secs(5)),
            "the log queue did not drain"
        );
    }
    memory.text()
}

/// What one request answered: status, headers, body text.
type Answer = (StatusCode, HeaderMap, String);

/// What the test saw while the hook was installed, checked after it is taken away.
struct Seen {
    canary: String,
    panicked: Answer,
    /// A handler that panicked after its `COMMIT` was sent.
    committed: Answer,
    after: Answer,
    thread_joined_with_a_panic: bool,
    logs: String,
}

async fn send(app: &axum::Router, path: &str) -> Result<Answer> {
    let req = Request::builder()
        .uri(path)
        .header(header::HOST, ACME)
        .header("x-test-user", USER)
        .body(Body::empty())?;
    let response = app.clone().oneshot(req).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    Ok((
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    ))
}

fn run() -> Result<Seen> {
    capture();
    let canary = format!("canary-panic-{}-bearer", std::process::id());
    logging::panic_hook();
    let seen = zn_sql::block_on(async {
        let s = Server::new().await?;
        let payload = canary.clone();
        let (db, tenant) = (s.state.db().clone(), s.acme);
        let app = zn_server::app_with(
            s.state.clone(),
            Duration::from_secs(10),
            64 * 1024,
            Settings::default(),
            move |r| {
                let (boom, late) = (payload.clone(), payload.clone());
                r.route(
                    "/boom",
                    get(move || {
                        let payload = boom.clone();
                        async move {
                            assert!(payload.is_empty(), "the handler broke holding {payload}");
                            StatusCode::OK
                        }
                    }),
                )
                .route(
                    "/commit-then-boom",
                    get(move || {
                        let (payload, db) = (late.clone(), db.clone());
                        async move {
                            let committed = match db.begin(tenant).await {
                                Ok(tx) => tx.commit().await.is_ok(),
                                Err(_) => false,
                            };
                            assert!(
                                !committed || payload.is_empty(),
                                "the handler broke after its commit holding {payload}"
                            );
                            StatusCode::OK
                        }
                    }),
                )
                .layer(from_fn(common::test_principal))
            },
        );
        let panicked = send(&app, "/api/v1/boom").await?;
        let committed = send(&app, "/api/v1/commit-then-boom").await?;
        let after = send(&app, "/health/live").await?;
        Ok::<_, Box<dyn std::error::Error>>((panicked, committed, after))
    });
    let thread_payload = canary.clone();
    let thread_joined_with_a_panic = std::thread::Builder::new()
        .name("zn-canary".to_owned())
        .spawn(move || {
            assert!(
                thread_payload.is_empty(),
                "a thread broke holding {thread_payload}"
            );
        })?
        .join()
        .is_err();
    let logs = log_text();
    // Taken away before any assertion, so a failing one prints its message.
    drop(std::panic::take_hook());
    let (panicked, committed, after) = seen??;
    Ok(Seen {
        canary,
        panicked,
        committed,
        after,
        thread_joined_with_a_panic,
        logs,
    })
}

#[test]
fn a_panic_answers_500_with_its_request_id_and_never_shows_its_message() -> Result {
    let seen = run()?;
    let (status, headers, body) = &seen.panicked;
    assert_eq!(*status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with("application/json")),
        "{headers:?}"
    );
    let json: Json = serde_json::from_str(body)?;
    assert_eq!(json["code"], "ZN-H499");
    assert_eq!(json["message"], "internal error");
    let id = headers
        .get("zn-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert_eq!(id.len(), 32, "{headers:?}");
    assert_eq!(json["request"], id);
    // The security headers are set on it like on every answer.
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert!(!body.contains(&seen.canary), "{body}");
    assert!(!format!("{headers:?}").contains(&seen.canary));
    // The server keeps serving.
    assert_eq!(seen.after.0, StatusCode::OK, "{}", seen.after.2);
    // Logs: the hook's line names where, never what; the request line has the code.
    assert!(seen.thread_joined_with_a_panic);
    assert!(!seen.logs.contains(&seen.canary), "{}", seen.logs);
    let lines: Vec<Json> = seen
        .logs
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let hooked: Vec<&Json> = lines
        .iter()
        .filter(|l| {
            l["code"] == "ZN-H499"
                && l["msg"]
                    .as_str()
                    .is_some_and(|m| m.contains("a thread panicked"))
        })
        .collect();
    assert_eq!(hooked.len(), 3, "{}", seen.logs);
    for l in &hooked {
        assert_eq!(l["level"], "ERROR", "{l}");
        let location = l["location"].as_str().unwrap_or_default();
        assert!(location.contains("tests/panics.rs:"), "{l}");
    }
    assert!(
        hooked.iter().any(|l| l["thread"] == "zn-canary"),
        "{}",
        seen.logs
    );
    let request = lines
        .iter()
        .find(|l| l["msg"] == "request" && l["trace"] == id)
        .ok_or("no request line for the panicked request")?;
    assert_eq!(request["code"], "ZN-H499", "{request}");
    assert_eq!(request["class"], "5xx", "{request}");
    // Panicked after its commit was sent: the change may be saved, so read before you repeat.
    let (status, _, body) = &seen.committed;
    assert_eq!(*status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let json: Json = serde_json::from_str(body)?;
    assert_eq!(json["code"], "ZN-H455", "{body}");
    assert!(!body.contains(&seen.canary), "{body}");
    Ok(())
}
