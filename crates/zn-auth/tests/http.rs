//! The routes and the `protect` middleware, driven through the router like the server does.

mod common;

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes, HttpBody, to_bytes};
use axum::http::header::{RETRY_AFTER, SET_COOKIE};
use axum::http::{Request, Response, StatusCode};
use axum::routing::get;
use common::{PASSWORD, Result, T1, auth, config, database};
use http_body::Frame;
use serde_json::{Value, json};
use tower::ServiceExt;
use zn_auth::http::ClientIp;
use zn_auth::{AuthConfig, Rate};
use zn_sql::query::TenantId;

const LOGIN: &str = "ada@example.org";

struct Call {
    method: &'static str,
    uri: &'static str,
    headers: Vec<(&'static str, String)>,
    body: String,
    /// Replaces `body` when set (a streamed body of unknown length).
    stream: Option<Body>,
    tenant: Option<TenantId>,
    client_ip: bool,
}

/// A body sent in `chunks` pieces of `size` bytes, with no length known up front (chunked encoding).
struct Chunked {
    chunks: usize,
    size: usize,
}

impl HttpBody for Chunked {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, Self::Error>>> {
        if self.chunks == 0 {
            return Poll::Ready(None);
        }
        self.chunks -= 1;
        Poll::Ready(Some(Ok(Frame::data(Bytes::from(vec![b' '; self.size])))))
    }
}

fn call(method: &'static str, uri: &'static str) -> Call {
    Call {
        method,
        uri,
        headers: vec![],
        body: String::new(),
        stream: None,
        tenant: Some(T1),
        client_ip: true,
    }
}

impl Call {
    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    fn json(self, body: &Value) -> Self {
        let mut c = self.header("content-type", "application/json");
        c.body = body.to_string();
        c
    }

    fn cookie(self, token: &str) -> Self {
        self.header("cookie", format!("__Host-zn_session={token}"))
    }

    async fn send(self, app: &Router) -> Result<(StatusCode, Response<Body>, Value)> {
        let mut builder = Request::builder().method(self.method).uri(self.uri);
        for (k, v) in &self.headers {
            builder = builder.header(*k, v);
        }
        let body = self.stream.unwrap_or_else(|| Body::from(self.body));
        let mut req = builder.body(body)?;
        if let Some(t) = self.tenant {
            req.extensions_mut().insert(t);
        }
        if self.client_ip {
            req.extensions_mut().insert(ClientIp(common::ADDRESS));
        }
        let response = app.clone().oneshot(req).await?;
        let status = response.status();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1 << 20).await?;
        // Error and auth bodies are JSON; a plain handler's text comes back as a string.
        let json = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Ok((status, Response::from_parts(parts, Body::empty()), json))
    }
}

fn app(a: &zn_auth::Auth<common::Fixture>) -> Router {
    let api = a.protect(Router::new().route("/api/ping", get(|| async { "pong" })));
    Router::new().nest("/auth", a.routes()).merge(api)
}

/// The session token from a `Set-Cookie` header.
fn token(response: &Response<Body>) -> Option<String> {
    let cookie = response.headers().get(SET_COOKIE)?.to_str().ok()?;
    let value = cookie
        .strip_prefix("__Host-zn_session=")?
        .split(';')
        .next()?;
    (!value.is_empty()).then(|| value.to_owned())
}

fn credentials() -> Value {
    json!({ "login": LOGIN, "password": PASSWORD })
}

#[tokio::test]
async fn login_me_protected_route_and_logout() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let app = app(&a);

    let (status, response, body) = call("POST", "/auth/login")
        .header("sec-fetch-site", "same-origin")
        .json(&credentials())
        .send(&app)
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "user": 7 }));
    let set = response
        .headers()
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        set.contains("Secure") && set.contains("HttpOnly") && set.contains("SameSite=Lax"),
        "{set}"
    );
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let token = token(&response).ok_or("no session cookie")?;

    let (status, _, body) = call("GET", "/auth/me").cookie(&token).send(&app).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "tenant": 1, "user": 7, "roles": ["contacts:user"], "company": 1, "companies": [1], "companies_count": 1, "companies_more": false, "companies_after": null, "tz": "UTC", "password_breached": false })
    );
    let (status, _, body) = call("GET", "/api/ping").cookie(&token).send(&app).await?;
    assert_eq!((status, body), (StatusCode::OK, json!("pong")));

    // Signing in again from the same browser replaces its session.
    let (status, response, _) = call("POST", "/auth/login")
        .cookie(&token)
        .json(&credentials())
        .send(&app)
        .await?;
    assert_eq!(status, StatusCode::OK);
    let previous = token;
    let token = self::token(&response).ok_or("no session cookie")?;
    assert_ne!(token, previous);
    let (status, _, _) = call("GET", "/auth/me").cookie(&previous).send(&app).await?;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the previous session ended"
    );

    let (status, response, _) = call("POST", "/auth/logout")
        .cookie(&token)
        .send(&app)
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let cleared = response
        .headers()
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    let (status, response, body) = call("GET", "/api/ping").cookie(&token).send(&app).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "ZN-A502");
    assert!(
        response.headers().get(SET_COOKIE).is_some(),
        "a dead cookie is cleared"
    );
    // Logout without a session still answers 204.
    let (status, _, _) = call("POST", "/auth/logout").send(&app).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    Ok(())
}

#[tokio::test]
async fn refusals_carry_codes_and_pointers() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let app = app(&a);

    let (status, _, body) = call("GET", "/api/ping").send(&app).await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("ZN-A502"))
    );
    let wrong = json!({ "login": LOGIN, "password": "not the passphrase" });
    let (status, _, body) = call("POST", "/auth/login").json(&wrong).send(&app).await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("ZN-A501"))
    );
    let (status, _, body) = call("POST", "/auth/login")
        .header("sec-fetch-site", "cross-site")
        .json(&credentials())
        .send(&app)
        .await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("ZN-A503"))
    );
    let (status, _, body) = call("GET", "/api/ping")
        .header("sec-fetch-site", "same-site")
        .send(&app)
        .await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("ZN-A503"))
    );
    let (status, _, body) = call("POST", "/auth/login")
        .header("origin", "https://evil.example.net")
        .header("host", "acme.example.com")
        .json(&credentials())
        .send(&app)
        .await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("ZN-A503"))
    );
    let (status, _, body) = call("POST", "/auth/logout")
        .header("sec-fetch-site", "cross-site")
        .send(&app)
        .await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("ZN-A503"))
    );

    let mut form =
        call("POST", "/auth/login").header("content-type", "application/x-www-form-urlencoded");
    form.body = "login=a&password=b".to_owned();
    let (status, _, body) = form.send(&app).await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::UNSUPPORTED_MEDIA_TYPE, Some("ZN-A507"))
    );
    let big = json!({ "login": LOGIN, "password": "x".repeat(9000) });
    let (status, _, body) = call("POST", "/auth/login").json(&big).send(&app).await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::PAYLOAD_TOO_LARGE, Some("ZN-A508"))
    );
    let (status, _, body) = call("POST", "/auth/login")
        .json(&json!({ "login": LOGIN }))
        .send(&app)
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        (body["code"].as_str(), body["pointer"].as_str()),
        (Some("ZN-A506"), Some("/password"))
    );

    let mut no_tenant = call("POST", "/auth/login").json(&credentials());
    no_tenant.tenant = None;
    let (status, _, body) = no_tenant.send(&app).await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::INTERNAL_SERVER_ERROR, Some("ZN-A511"))
    );
    assert_eq!(body["message"], "internal error");
    let mut no_tenant = call("GET", "/api/ping");
    no_tenant.tenant = None;
    let (status, _, _) = no_tenant.send(&app).await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let mut no_tenant = call("POST", "/auth/logout");
    no_tenant.tenant = None;
    let (status, _, _) = no_tenant.send(&app).await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    Ok(())
}

#[tokio::test]
async fn rate_limited_sign_ins_say_when_to_retry() -> Result {
    let t = database().await?;
    let a = auth(
        &t,
        AuthConfig {
            per_network: Rate {
                burst: 1,
                per: Duration::from_secs(120),
            },
            ..config()
        },
    )?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let app = app(&a);
    // The bucket empties during the first sign-in, so no more than this much time passes before the
    // refusal computes its delay: the lower bound comes from it, never from a fixed wall-clock window.
    let started = Instant::now();
    let (status, _, _) = call("POST", "/auth/login")
        .json(&credentials())
        .send(&app)
        .await?;
    assert_eq!(status, StatusCode::OK);
    let (status, response, body) = call("POST", "/auth/login")
        .json(&credentials())
        .send(&app)
        .await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("ZN-A504"))
    );
    let retry = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let waited = started.elapsed().as_secs() + 1;
    let lowest = 120_u64.saturating_sub(waited).max(1);
    assert!(
        retry.is_some_and(|s| (lowest..=120).contains(&s)),
        "{retry:?} not in {lowest}..=120"
    );
    Ok(())
}

#[tokio::test]
async fn body_limits_and_missing_client_address() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    let app = app(&a);
    // Declared too large: refused before reading.
    let (status, _, body) = call("POST", "/auth/login")
        .header("content-length", "9000")
        .json(&credentials())
        .send(&app)
        .await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::PAYLOAD_TOO_LARGE, Some("ZN-A508"))
    );
    // Streamed in chunks with no length: refused once 8 KiB have arrived.
    let mut chunked = call("POST", "/auth/login").header("content-type", "application/json");
    chunked.stream = Some(Body::new(Chunked {
        chunks: 9,
        size: 1024,
    }));
    let (status, _, body) = chunked.send(&app).await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::PAYLOAD_TOO_LARGE, Some("ZN-A508"))
    );
    // A chunked body under the limit is read whole.
    let mut small = call("POST", "/auth/login").header("content-type", "application/json");
    small.stream = Some(Body::new(Chunked { chunks: 2, size: 8 }));
    let (status, _, body) = small.send(&app).await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("ZN-A506"))
    );
    // Without the client address the server must supply, sign-in is a wiring fault.
    let mut no_ip = call("POST", "/auth/login").json(&credentials());
    no_ip.client_ip = false;
    let (status, _, body) = no_ip.send(&app).await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::INTERNAL_SERVER_ERROR, Some("ZN-A511"))
    );
    Ok(())
}

/// Unknown session tokens (SEC-2): refused `401 ZN-A502` exactly as before, the body and the
/// cleared cookie unchanged whether the refusal came from the database or from memory; once the
/// network's allowance of lookups finding no session is spent, `429 ZN-A533` with `Retry-After`,
/// the cookie kept on a request (nothing says it is dead) and cleared on a sign-out.
#[tokio::test]
async fn unknown_tokens_answer_as_before_then_say_when_to_retry() -> Result {
    let t = database().await?;
    let a = auth(
        &t,
        AuthConfig {
            unknown_per_network: Rate {
                burst: 2,
                per: Duration::from_hours(24 * 365),
            },
            // The longest memory: these few requests take far less, so no answer depends on time.
            unknown_cache_ttl: zn_auth::UNKNOWN_CACHE_TTL_MAX,
            ..config()
        },
    )?;
    let app = app(&a);
    let dead = "0".repeat(43);
    let mut answers = Vec::new();
    // The first answer reads the database, the second comes from memory.
    for _ in 0..2 {
        let (status, response, body) = call("GET", "/api/ping").cookie(&dead).send(&app).await?;
        let cleared = response
            .headers()
            .get(SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.contains("Max-Age=0"));
        answers.push((status, body, cleared));
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(
        answers[0],
        (
            StatusCode::UNAUTHORIZED,
            json!({
                "code": "ZN-A502",
                "message": "not signed in, or the session has ended",
                "fix": "sign in again",
            }),
            true
        )
    );
    assert_eq!(a.cache_stats().unknown.hits, 1);
    // The second unknown token spends the allowance of two; the third is refused before any read.
    let (status, _, _) = call("GET", "/api/ping")
        .cookie(&"1".repeat(43))
        .send(&app)
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, response, body) = call("GET", "/api/ping")
        .cookie(&"2".repeat(43))
        .send(&app)
        .await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("ZN-A533"))
    );
    let wait = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    assert!(wait.is_some_and(|s| s >= 1), "{wait:?}");
    assert!(response.headers().get(SET_COOKIE).is_none(), "cookie kept");
    // A sign-out refused alike still drops the cookie the browser asked to drop.
    let (status, response, body) = call("POST", "/auth/logout")
        .cookie(&"3".repeat(43))
        .send(&app)
        .await?;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("ZN-A533"))
    );
    let cleared = response
        .headers()
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.contains("Max-Age=0"));
    assert!(cleared, "the sign-out's cookie is cleared");
    assert!(response.headers().get(RETRY_AFTER).is_some());
    // A token found unknown moments ago still answers 401 from memory, and a malformed one never
    // reaches the allowance.
    let (status, _, _) = call("GET", "/api/ping").cookie(&dead).send(&app).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = call("GET", "/api/ping").cookie("short").send(&app).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let s = a.lookup_stats();
    assert_eq!((s.spent, s.refused), (2, 2));
    // A session cookie without a client address is a wiring fault on every route, like a sign-in
    // (never a shared bucket); without a cookie nothing needs the address.
    for (method, uri) in [("GET", "/api/ping"), ("POST", "/auth/logout")] {
        let mut no_ip = call(method, uri).cookie(&"4".repeat(43));
        no_ip.client_ip = false;
        let (status, _, body) = no_ip.send(&app).await?;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::INTERNAL_SERVER_ERROR, Some("ZN-A511")),
            "{uri}"
        );
        let mut bare = call(method, uri);
        bare.client_ip = false;
        let (status, _, _) = bare.send(&app).await?;
        assert_ne!(status, StatusCode::INTERNAL_SERVER_ERROR, "{uri}");
    }
    Ok(())
}
