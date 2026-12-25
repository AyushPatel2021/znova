//! The in-process caller for tools: the server's own router ([`crate::app`]) driven without a socket,
//! so a tool reaches records through the same path as an HTTP request (one access path for every
//! channel, CLAUDE.md rule 9). The tenant layer resolves the host, the admission layer refuses a held
//! tenant (`ZN-H426`) and a suspended one (`ZN-H510`, from the view the caller read with
//! [`crate::suspended::start`]; [`crate::admission::tenant_admission`]), the caller's roles decide
//! access, and defaults, computes and logic constraints run. No axum type crosses this surface: a
//! request is a path and a JSON body, an answer a status code and a JSON body.
//!
//! - [`Local::as_principal`]: every API request is made as a fixed principal, with no auth layer (the
//!   `zn tenant create` bootstrap, which acts as the administrator it is creating).
//! - [`Local::with_auth`]: the production auth layer and its sign-in routes ([`crate::with_auth`]);
//!   a request carries a session cookie, or none.
//!
//! Requests are same-origin and come from the loopback address.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{Method, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::Response;
use serde_json::Value;
use tower::ServiceExt;
use zn_auth::{Auth, Principal, PrincipalSource};
use zn_sql::audit::Via;

use crate::caller::Operator;
use crate::state::AppState;

/// Deadline of one request.
pub const DEADLINE: Duration = Duration::from_secs(60);
/// Largest body sent or read.
pub const BODY_LIMIT: usize = 1 << 20;

/// `ZN-H438`: an in-process request could not be made or its answer not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalError(pub String);

impl fmt::Display for LocalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ZN-H438: {}", self.0)
    }
}

impl std::error::Error for LocalError {}

/// What the router answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    /// The JSON body; `null` when the body is empty or not JSON.
    pub json: Value,
    /// The body as text (lossy UTF-8), for messages.
    pub text: String,
}

/// The router of one server state, called on one host.
#[derive(Clone)]
pub struct Local {
    app: Router,
    host: String,
}

impl Local {
    /// The router of `state`, every API request made as `principal`.
    #[must_use]
    pub fn as_principal(state: AppState, host: &str, principal: Principal) -> Self {
        let app = crate::app(state, DEADLINE, BODY_LIMIT, move |records| {
            records.layer(from_fn_with_state(std::sync::Arc::new(principal), insert))
        });
        Self {
            app,
            host: host.to_owned(),
        }
    }

    /// The router of `state` behind `auth`, as [`crate::serve`] builds it.
    #[must_use]
    pub fn with_auth<S: PrincipalSource>(state: AppState, host: &str, auth: &Auth<S>) -> Self {
        let app = crate::app(state, DEADLINE, BODY_LIMIT, crate::with_auth(auth));
        Self {
            app,
            host: host.to_owned(),
        }
    }

    /// `POST path` (from `/api/v1/...`) with `body` as JSON, and the session `cookie` when given.
    ///
    /// # Errors
    /// `ZN-H438` when the request cannot be built (a host or cookie that is not a header value) or the
    /// answer is larger than [`BODY_LIMIT`].
    pub async fn post(
        &self,
        path: &str,
        body: &Value,
        cookie: Option<&str>,
    ) -> Result<Answer, LocalError> {
        let fail = |e: &dyn fmt::Display| LocalError(format!("POST {path}: {e}"));
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::HOST, &self.host)
            .header("sec-fetch-site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            builder = builder.header(header::COOKIE, format!("{}={c}", zn_auth::token::COOKIE));
        }
        let mut req = builder
            .body(Body::from(body.to_string()))
            .map_err(|e| fail(&e))?;
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))));
        // Counted and logged as the `local` channel, apart from client requests.
        req.extensions_mut().insert(zn_obs::Channel::Local);
        let response = match self.app.clone().oneshot(req).await {
            Ok(r) => r,
            Err(never) => match never {},
        };
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), BODY_LIMIT)
            .await
            .map_err(|e| fail(&e))?;
        Ok(Answer {
            status,
            json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            text: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }
}

/// Puts the fixed principal into every request, shared like a session's (the role set is built
/// per request by the caller: no source derived one).
async fn insert(
    State(principal): State<std::sync::Arc<Principal>>,
    mut req: Request,
    next: Next,
) -> Response {
    req.extensions_mut().insert(principal);
    // The bootstrap's writes charge nobody (docs/decisions.md 8 "Writes per principal").
    req.extensions_mut().insert(crate::writes::Bootstrap::new());
    next.run(req).await
}

// ── The operator a tool acts for | docs/decisions.md 7.7 "Who and how" ──

impl Local {
    /// [`Local::as_principal`] for a tool acting for `operator` (`cli:<operator>`): the audit
    /// records of its writes name the operator and no user (`zn tenant create`, whose principal is
    /// the administrator it is creating, user 0, before that user exists).
    #[must_use]
    pub fn as_operator(state: AppState, host: &str, principal: Principal, operator: Via) -> Self {
        let made = (std::sync::Arc::new(principal), Operator(operator));
        let app = crate::app(state, DEADLINE, BODY_LIMIT, move |records| {
            records.layer(from_fn_with_state(
                std::sync::Arc::new(made),
                insert_operated,
            ))
        });
        Self {
            app,
            host: host.to_owned(),
        }
    }
}

/// [`insert`] with the operator the requests are made for.
async fn insert_operated(
    State(made): State<std::sync::Arc<(std::sync::Arc<Principal>, Operator)>>,
    mut req: Request,
    next: Next,
) -> Response {
    req.extensions_mut().insert(made.0.clone());
    req.extensions_mut().insert(made.1.clone());
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_carry_their_code() {
        assert_eq!(
            LocalError("POST /x: bad".to_owned()).to_string(),
            "ZN-H438: POST /x: bad"
        );
    }
}
