//! Tenant admission: the one entry point every channel calls before it serves a tenant (the HTTP
//! layer here; the job worker, the CLI and every later channel through [`tenant_admission`]), so a
//! tenant refused on one channel is refused on all of them (CLAUDE.md rule 9).
//!
//! Today a tenant is refused while it is held (`docs/decisions.md` 5 "Shipped data", "Recompute
//! pages"): the last install run could not move its data to the target (its shipped data did not
//! load, or a row alone ran a compute past the logic deadline; `zn_install::hold`), so it stays where
//! it was and nothing may act on it until an operator fixes the cause and an install run moves it to
//! the target. Every other
//! tenant is admitted. The holds are read at startup ([`crate::startup::install`],
//! [`crate::startup::attach`]) and are a required part of [`AppState`]; they sit in a swappable cell
//! ([`AppState::replace_holds`]) that [`crate::holds::watch`] refreshes while serving
//! (`ZN_HOLDS_REFRESH_MS`), so a hold made or removed by an install run in another process reaches
//! every channel without a restart (docs/decisions.md 7.1 "Held tenants listed across tenants").

use std::collections::HashMap;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use zn_install::Hold;
use zn_sql::query::TenantId;

use crate::error::{ApiError, code};
use crate::state::AppState;

/// The held tenants among the `tenants` an install run walked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Holds {
    held: HashMap<TenantId, Hold>,
    tenants: usize,
}

impl Holds {
    /// `held` among `tenants` tenants in all.
    #[must_use]
    pub fn new(held: Vec<Hold>, tenants: usize) -> Self {
        Self {
            held: held.into_iter().map(|h| (h.tenant, h)).collect(),
            tenants,
        }
    }

    /// No tenant held (a database with no shipped data, or tests).
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// The hold of `tenant`, if it is held.
    #[must_use]
    pub fn get(&self, tenant: TenantId) -> Option<&Hold> {
        self.held.get(&tenant)
    }

    /// How many tenants are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.held.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Whether there is at least one tenant and every one is held: nothing could be served.
    #[must_use]
    pub fn every_tenant(&self) -> bool {
        self.tenants > 0 && self.held.len() >= self.tenants
    }

    /// The holds a refresh listed ([`crate::holds`]). A refresh counts no tenants (that would read
    /// every tenant), so [`Holds::every_tenant`] is false for it: only a start refuses for every
    /// tenant held (`ZN-H439`), and a process already serving answers each held tenant `ZN-H426`.
    #[must_use]
    pub fn listed(held: Vec<Hold>) -> Self {
        Self::new(held, 0)
    }

    /// The holds, in no order.
    pub fn iter(&self) -> impl Iterator<Item = &Hold> {
        self.held.values()
    }
}

/// Why a tenant is not admitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// `ZN-H426`: the tenant is held; `hold` carries the install error's code and text when they were
    /// read (an install run in this process, the operator's commands), else none ([`crate::holds`]).
    Held(Hold),
}

impl Refused {
    /// The stable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Held(_) => code::TENANT_HELD,
        }
    }

    /// The answer for an HTTP channel: `503` with the code, never the install error's code or text
    /// (the answer comes before sign-in; the operator reads them with `zn tenant token` or in the
    /// install run's log).
    #[must_use]
    pub fn api_error(&self) -> ApiError {
        match self {
            Self::Held(_) => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                self.code(),
                "this site is held: the last upgrade could not move its data; an operator must \
                 fix it and run the install again",
            ),
        }
    }
}

/// Whether `tenant` may be served now, on any channel.
///
/// # Errors
/// [`Refused::Held`] (`ZN-H426`) while the tenant is held.
pub fn tenant_admission(state: &AppState, tenant: TenantId) -> Result<(), Refused> {
    match state.holds().get(tenant) {
        Some(h) => Err(Refused::Held(h.clone())),
        None => Ok(()),
    }
}

/// Middleware, inside the tenant layer and before auth: admits the request's tenant or answers
/// [`Refused::api_error`].
pub async fn layer(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let refused = req
        .extensions()
        .get::<TenantId>()
        .and_then(|&tenant| tenant_admission(&state, tenant).err());
    match refused {
        Some(r) => r.api_error().into_response(),
        None => next.run(req).await,
    }
}

/// The answer for an operator's channel (the `zn` CLI): the code, the tenant and the install error
/// that holds it, whose text the operator may see.
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // A hold the listing found carries no code (`crate::holds::listed`): no empty "code:".
            Self::Held(h) if h.code.is_empty() => write!(
                f,
                "{}: tenant {} is held: the last install run could not move its data to the \
                 target ({}); fix what it names and run the install again",
                self.code(),
                h.tenant.0,
                h.message
            ),
            Self::Held(h) => write!(
                f,
                "{}: tenant {} is held: the last install run could not move its data to the \
                 target ({}: {}); fix what it names and run the install again",
                self.code(),
                h.tenant.0,
                h.code,
                h.message
            ),
        }
    }
}

impl std::error::Error for Refused {}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold(tenant: i64) -> Hold {
        Hold {
            tenant: TenantId(tenant),
            code: "ZN-M090".into(),
            message: "m".into(),
        }
    }

    #[test]
    fn holds_tell_one_tenant_from_every_tenant() {
        let none = Holds::none();
        assert!(none.is_empty() && !none.every_tenant());
        assert!(!Holds::new(vec![], 0).every_tenant(), "no tenant at all");
        let one = Holds::new(vec![hold(1)], 2);
        assert_eq!(one.len(), 1);
        assert_eq!(one.get(TenantId(1)), Some(&hold(1)));
        assert_eq!(one.get(TenantId(2)), None);
        assert!(!one.every_tenant());
        assert!(Holds::new(vec![hold(1), hold(2)], 2).every_tenant());
    }

    #[test]
    fn a_held_tenant_is_refused_with_its_code() {
        let refused = Refused::Held(hold(1));
        assert_eq!(refused.code(), "ZN-H426");
        let e = refused.api_error();
        assert_eq!(e.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            !e.message.contains("ZN-M090"),
            "no install code before sign-in: {}",
            e.message
        );
    }

    #[test]
    fn an_operator_reads_the_install_error_that_holds_the_tenant() {
        let text = Refused::Held(hold(4)).to_string();
        assert!(text.starts_with("ZN-H426: tenant 4 is held"), "{text}");
        assert!(text.contains("(ZN-M090: m)"), "{text}");
        // A hold the listing found has no code: the message alone, never an empty "code:".
        let listed = Refused::Held(crate::holds::listed(TenantId(4))).to_string();
        assert!(
            listed.contains(&format!("target ({}); fix", crate::holds::LISTED)),
            "{listed}"
        );
        assert!(!listed.contains("(: "), "{listed}");
    }
}
