//! The HTTP face of [`Auth`]: the only module of this crate that uses axum types.
//!
//! The server's tenant layer runs first and puts a [`TenantId`] (and optionally a [`ClientIp`]) into
//! the request extensions; this module reads them and puts the session's shared [`Principal`]
//! there for the handlers.
//!
//! - [`Auth::routes`]: `POST /login` (`{"login", "password"}` as JSON, sets the session cookie),
//!   `POST /logout` (ends the session, clears the cookie, always `204`), `GET /me` (the principal,
//!   its companies, lowest id first, listed up to [`crate::AuthConfig::me_companies`] with their
//!   count, whether the list goes on and `companies_after`, the last id listed when it does (else
//!   `null`); the client reads the rest by keyset through a search of the company model with
//!   `id > companies_after` and `id in $ctx companies`, sorted by `id`, so the pages join without a
//!   gap or an overlap and no answer grows with a user's companies, CLAUDE.md rule 18), and
//!   `password_breached`, whether the session signed in with a breached password).
//!   The server nests them under `/api/v1/auth` (`zn_server::with_auth`).
//! - [`Auth::protect`]: wraps every route of a router; requests without a live session get `401`.
//!
//! Every request through either first passes the Fetch Metadata check: `Sec-Fetch-Site` must be
//! `same-origin` or `none`. `same-site` is refused too, because tenant subdomains are same-site with
//! each other. Without that header (older browsers, non-browser clients), an unsafe method that sends
//! an `Origin` must match `Host`. Errors are the shared flat JSON body
//! `{"code", "message", "pointer"?, "fix"?}` with `Cache-Control: no-store`.

mod guard;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HeaderMap, RETRY_AFTER, SET_COOKIE,
};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Map, Value, json};
use zn_sql::query::TenantId;

use crate::error::AuthError;
use crate::service::Auth;
use crate::token;
use crate::{Principal, PrincipalSource, Signed};

pub use guard::cross_site;

/// Largest accepted sign-in body.
pub const BODY_LIMIT: usize = 8 * 1024;

/// The client's address as the server determined it (from the socket, or from a trusted proxy
/// header). When absent, the socket address from `ConnectInfo` is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientIp(pub IpAddr);

impl<S: PrincipalSource> Auth<S> {
    /// `POST /login`, `POST /logout` and `GET /me` (the last behind [`Auth::protect`]).
    pub fn routes(&self) -> Router {
        let inline = self.config().me_companies;
        let me = self.protect(Router::new().route(
            "/me",
            get(move |req: Request| async move { me(&req, inline) }),
        ));
        Router::new()
            .route("/login", post(login::<S>))
            .route("/logout", post(logout::<S>))
            .with_state(self.clone())
            .merge(me)
    }

    /// Wraps every route `router` has now (add routes first) with the Fetch Metadata check and
    /// session authentication; handlers find the caller as an `Extension<Arc<Principal>>` and what
    /// its source derived as an `Extension<Arc<S::Grants>>`, both shared with the cached session
    /// (never a copy per request).
    pub fn protect(&self, router: Router) -> Router {
        router.layer(from_fn_with_state(self.clone(), protect::<S>))
    }
}

/// The JSON error response for `e`.
#[must_use]
pub fn error_response(e: &AuthError) -> Response {
    let mut body = Map::new();
    body.insert("code".to_owned(), Value::from(e.code()));
    body.insert("message".to_owned(), Value::from(e.public_message()));
    if let Some(pointer) = e.pointer() {
        body.insert("pointer".to_owned(), Value::from(pointer));
    }
    if let Some(fix) = e.fix() {
        body.insert("fix".to_owned(), Value::from(fix));
    }
    let status = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = json_response(status, &Value::Object(body));
    if let AuthError::TooManyAttempts { retry_after } | AuthError::TooManyLookups { retry_after } =
        e
    {
        let secs = retry_after.as_secs().max(1);
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(secs));
    }
    // A database limit that bit (every connection busy, a statement or lock wait past its bound)
    // says when to retry like every other channel (`DbError::retry_after`, decisions 8).
    if let AuthError::Database(db) = e
        && let Some(wait) = db.retry_after()
    {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(wait.as_secs().max(1)));
    }
    if matches!(e, AuthError::NotSignedIn) {
        set_cookie(&mut response, &token::clear_cookie());
    }
    response
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [
            (CONTENT_TYPE, HeaderValue::from_static("application/json")),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body.to_string(),
    )
        .into_response()
}

fn set_cookie(response: &mut Response, cookie: &str) {
    match HeaderValue::from_str(cookie) {
        Ok(value) => {
            response.headers_mut().append(SET_COOKIE, value);
        }
        // Tokens are base64url, so this cannot happen; never send a response without the cookie
        // it promises.
        Err(_) => *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// The session token from any `Cookie` header (HTTP/2 may split cookies across several).
fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(token::from_cookie_header)
}

fn tenant(req: &Request) -> Result<TenantId, AuthError> {
    req.extensions()
        .get::<TenantId>()
        .copied()
        .ok_or(AuthError::MissingContext("tenant"))
}

/// The client address: the server's [`ClientIp`], else the socket's. Neither is a wiring fault,
/// never a shared bucket for every unknown client.
fn client_ip(req: &Request) -> Result<IpAddr, AuthError> {
    if let Some(ClientIp(ip)) = req.extensions().get::<ClientIp>() {
        return Ok(*ip);
    }
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
        .ok_or(AuthError::MissingContext("client address"))
}

fn check_origin(req: &Request) -> Result<(), AuthError> {
    if cross_site(req.method(), req.headers()) {
        Err(AuthError::CrossSite)
    } else {
        Ok(())
    }
}

async fn protect<S: PrincipalSource>(
    State(auth): State<Auth<S>>,
    mut req: Request,
    next: Next,
) -> Response {
    // Everything read from the request is owned before the first await: a borrow of the request
    // (whose body is not `Sync`) would make the future not `Send`.
    // A lookup that finds no session spends the client network's allowance (`crate::lookups`); a
    // session cookie without a client address is a wiring fault (`ZN-A511`), as for a sign-in,
    // never a shared bucket.
    let prepared = check_origin(&req).and_then(|()| {
        let tenant = tenant(&req)?;
        let token = session_cookie(req.headers()).ok_or(AuthError::NotSignedIn)?;
        Ok((tenant, token.to_owned(), client_ip(&req)?))
    });
    let signed = match prepared {
        Ok((tenant, token, client)) => auth.signed_from(tenant, &token, client).await,
        Err(e) => Err(e),
    };
    match signed {
        Ok(Signed {
            principal,
            grants,
            breached,
        }) => {
            let extensions = req.extensions_mut();
            extensions.insert(principal);
            extensions.insert(grants);
            extensions.insert(BreachedMark(breached));
            next.run(req).await
        }
        Err(e) => error_response(&e),
    }
}

/// The login and password of a sign-in body.
fn credentials(body: &[u8]) -> Result<(String, String), AuthError> {
    let bad = |message, pointer: &str| AuthError::BadRequest {
        message,
        pointer: pointer.to_owned(),
    };
    let value: Value =
        serde_json::from_slice(body).map_err(|_| bad("the body is not valid JSON", ""))?;
    let Value::Object(mut fields) = value else {
        return Err(bad("the body must be a JSON object", ""));
    };
    let mut take = |name: &str, pointer: &str| match fields.remove(name) {
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(bad("must be a string", pointer)),
        None => Err(bad("is required", pointer)),
    };
    Ok((take("login", "/login")?, take("password", "/password")?))
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
}

async fn read_body(req: Request) -> Result<Vec<u8>, AuthError> {
    if !is_json(req.headers()) {
        return Err(AuthError::NotJson);
    }
    let declared = req
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|n| n > BODY_LIMIT) {
        return Err(AuthError::BodyTooLarge { limit: BODY_LIMIT });
    }
    let body: Body = req.into_body();
    to_bytes(body, BODY_LIMIT)
        .await
        .map(|b| b.to_vec())
        .map_err(|_| AuthError::BodyTooLarge { limit: BODY_LIMIT })
}

async fn login<S: PrincipalSource>(State(auth): State<Auth<S>>, req: Request) -> Response {
    let signed_in = async {
        check_origin(&req)?;
        let tenant = tenant(&req)?;
        let ip = client_ip(&req)?;
        let previous = session_cookie(req.headers()).map(str::to_owned);
        let (login, password) = credentials(&read_body(req).await?)?;
        let signed_in = auth.login(tenant, &login, &password, ip).await?;
        // A new sign-in replaces the browser's previous session instead of leaving it alive. Best
        // effort: the new session is already committed, so a failure here never fails the sign-in
        // (that would leave the new session unused and the browser without its cookie); the old one
        // still ends at its idle or absolute limit, and `end` forgets its cached principal before the
        // statement, so a failure never leaves it served from memory.
        if let Some(previous) = previous
            && let Err(e) = auth.logout(tenant, &previous).await
        {
            tracing::warn!(
                code = e.code(),
                "the previous session was not ended at sign-in"
            );
        }
        Ok(signed_in)
    }
    .await;
    match signed_in {
        Ok(s) => {
            let mut response = json_response(StatusCode::OK, &json!({ "user": s.user }));
            set_cookie(
                &mut response,
                &token::set_cookie(&s.token, s.max_age.as_secs()),
            );
            response
        }
        Err(e) => error_response(&e),
    }
}

async fn logout<S: PrincipalSource>(State(auth): State<Auth<S>>, req: Request) -> Response {
    // With a cookie, the client address is required like everywhere else (`ZN-A511`).
    let prepared = check_origin(&req).and_then(|()| {
        let tenant = tenant(&req)?;
        match session_cookie(req.headers()) {
            Some(token) => Ok(Some((tenant, token.to_owned(), client_ip(&req)?))),
            None => Ok(None),
        }
    });
    let ended = match prepared {
        Ok(Some((tenant, token, client))) => {
            auth.logout_from(tenant, &token, client).await.map(|_| ())
        }
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    };
    match ended {
        Ok(()) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            set_cookie(&mut response, &token::clear_cookie());
            response
        }
        // Refused before the lookup: the browser still drops the cookie it asked to drop (the
        // session, unread, ends at its idle limit), and is told when a retry could end it.
        Err(e @ AuthError::TooManyLookups { .. }) => {
            let mut response = error_response(&e);
            set_cookie(&mut response, &token::clear_cookie());
            response
        }
        Err(e) => error_response(&e),
    }
}

/// The principal as JSON. `companies` is ascending (the principal source reads them lowest first),
/// so `companies_after` is a keyset cursor for the rest.
#[must_use]
pub fn principal_json(p: &Principal, inline: usize) -> Value {
    let listed = p.companies.get(..inline).unwrap_or(&p.companies);
    let more = listed.len() < p.companies.len();
    json!({
        "tenant": p.tenant.0,
        "user": p.user,
        "roles": p.roles,
        "company": p.company,
        "companies": listed,
        "companies_count": p.companies.len(),
        "companies_more": more,
        "companies_after": if more { listed.last().copied() } else { None },
        "tz": p.tz,
    })
}

fn me(req: &Request, inline: usize) -> Response {
    match req.extensions().get::<Arc<Principal>>() {
        Some(p) => {
            let mut body = principal_json(p, inline);
            let breached = req.extensions().get::<BreachedMark>().is_some_and(|b| b.0);
            if let Value::Object(fields) = &mut body {
                fields.insert("password_breached".to_owned(), Value::Bool(breached));
            }
            json_response(StatusCode::OK, &body)
        }
        None => error_response(&AuthError::NotSignedIn),
    }
}

/// Set by [`Auth::protect`] on every request it lets through: whether the session signed in with
/// a password that is in the breached list, so the client asks for a change (docs/decisions.md
/// 7.9 "At sign-in too").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BreachedMark(pub bool);

#[cfg(test)]
mod tests;
