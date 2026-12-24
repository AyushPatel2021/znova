//! The real auth layer end to end: sign in on a tenant's host, use the session cookie on the record
//! API, and find it worthless on another tenant's host and after signing out.
mod common;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, Method, StatusCode, header};
use common::{ACME, BETA, Result, Server};
use serde_json::{Value as Json, json};

/// A request from a browser on the same origin, from a client socket, with an optional cookie and
/// JSON body.
fn request(
    method: Method,
    host: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<&Json>,
) -> Result<Request<Body>> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header("sec-fetch-site", "same-origin");
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    let mut req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))?,
        None => req.body(Body::empty())?,
    };
    let addr: SocketAddr = "192.0.2.10:50000".parse()?;
    req.extensions_mut().insert(ConnectInfo(addr));
    Ok(req)
}

/// `name=value` of the session cookie a sign-in set.
fn session(headers: &HeaderMap) -> Result<String> {
    let set = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .ok_or("no Set-Cookie")?;
    let pair = set.split(';').next().ok_or("empty Set-Cookie")?;
    Ok(pair.trim().to_owned())
}

/// Sends one same-origin request (see [`request`]).
async fn call(
    s: &Server,
    method: Method,
    host: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<&Json>,
) -> Result<(StatusCode, HeaderMap, Json)> {
    s.send(request(method, host, path, cookie, body)?).await
}

const SEARCH: &str = "/api/v1/models/demo:item/search";
const LOGIN: &str = "/api/v1/auth/login";

#[test]
fn a_signed_in_session_works_on_its_tenant_only() -> Result {
    zn_sql::block_on(async {
        let (s, auth) = Server::signed().await?;
        let secret = ["fixture", "opaque", "value"].join("-");
        auth.set_password(s.acme, 7, "user7@acme.test", &secret, false, &common::by()?)
            .await?;
        let none = Some(&json!({}));
        // Not signed in: the record API refuses.
        let (status, _, body) = call(&s, Method::POST, ACME, SEARCH, None, none).await?;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::UNAUTHORIZED, &json!("ZN-A502"))
        );
        let login = json!({"login": "user7@acme.test", "password": secret});
        // The same credentials on the other tenant's host know nobody.
        let (status, _, body) = call(&s, Method::POST, BETA, LOGIN, None, Some(&login)).await?;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::UNAUTHORIZED, &json!("ZN-A501"))
        );
        let (status, headers, body) =
            call(&s, Method::POST, ACME, LOGIN, None, Some(&login)).await?;
        assert_eq!(
            (status, &body["user"]),
            (StatusCode::OK, &json!(7)),
            "{body}"
        );
        let cookie = session(&headers)?;
        let me = "/api/v1/auth/me";
        let (status, _, body) = call(&s, Method::GET, ACME, me, Some(&cookie), None).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        // The session reaches the record API as user 7 with role demo:user.
        let records = "/api/v1/models/demo:item/records";
        let values = json!({"values": {"title": "Mine"}});
        let (status, _, body) = call(
            &s,
            Method::POST,
            ACME,
            records,
            Some(&cookie),
            Some(&values),
        )
        .await?;
        assert_eq!(
            (status, &body["record"]["created_by"]),
            (StatusCode::CREATED, &json!(7)),
            "{body}"
        );
        // A session of one tenant is nothing on another tenant's host.
        let (status, _, _) = call(&s, Method::POST, BETA, SEARCH, Some(&cookie), none).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // A cross-site request never reaches the handlers.
        let mut cross = request(Method::POST, ACME, SEARCH, Some(&cookie), none)?;
        cross.headers_mut().insert(
            "sec-fetch-site",
            header::HeaderValue::from_static("cross-site"),
        );
        let (status, _, body) = s.send(cross).await?;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::FORBIDDEN, &json!("ZN-A503"))
        );
        // Signed out, the cookie is worthless.
        let logout = "/api/v1/auth/logout";
        let (status, _, _) = call(&s, Method::POST, ACME, logout, Some(&cookie), None).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _, _) = call(&s, Method::POST, ACME, SEARCH, Some(&cookie), none).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        Ok(())
    })?
}
