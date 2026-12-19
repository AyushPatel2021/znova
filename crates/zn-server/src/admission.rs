//! Tenant admission: the one entry point every channel calls before it serves a tenant (the HTTP
//! layer here; the job worker, the CLI and every later channel through [`tenant_admission`]), so a
//! tenant refused on one channel is refused on all of them (CLAUDE.md rule 9).
//!
//! A tenant is refused while it is suspended (its status in the control table is not active;
//! [`crate::suspended`] keeps the view, read at start and refreshed every `ZN_SUSPENDED_REFRESH_MS`,
//! docs/decisions.md 7.1 "Suspended tenants listed while serving"), and while it is held
//! (`docs/decisions.md` 5 "Shipped data", "Recompute
//! pages"): the last install run could not move its data to the target (its shipped data did not
//! load, or a row alone ran a compute past the logic deadline; `zn_install::hold`), so it stays where
//! it was and nothing may act on it until an operator fixes the cause and an install run moves it to
//! the target. Every other tenant is admitted. Both checks read memory only: no statement per
//! request (CLAUDE.md rule 17). An HTTP caller asking for a suspended tenant gets `404 ZN-H404`, the
//! answer of a host nobody serves (rule 19: suspension is never told apart from absence before
//! sign-in); the job worker runs framework work only for a refused tenant. The holds are read at startup ([`crate::startup::install`],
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
    /// `ZN-H510`: the tenant is suspended ([`crate::suspended`]); an HTTP caller sees `404 ZN-H404`.
    Suspended(TenantId),
}

impl Refused {
    /// The stable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Held(_) => code::TENANT_HELD,
            Self::Suspended(_) => code::TENANT_SUSPENDED,
        }
    }

    /// The answer for an HTTP channel: for a held tenant `503` with the code, never the install
    /// error's code or text (the answer comes before sign-in; the operator reads them with `zn tenant
    /// token` or in the install run's log); for a suspended tenant exactly the answer of a host nobody
    /// serves (`404 ZN-H404`), never its own code.
    #[must_use]
    pub fn api_error(&self) -> ApiError {
        match self {
            Self::Held(_) => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                self.code(),
                "this site is held: the last upgrade could not move its data; an operator must \
                 fix it and run the install again",
            ),
            Self::Suspended(_) => crate::tenant::unknown_host_error(),
        }
    }
}

/// Whether `tenant` may be served now, on any channel: two lookups in memory, no statement.
///
/// # Errors
/// [`Refused::Suspended`] (`ZN-H510`) while the tenant is suspended, checked first so a suspended
/// tenant that is also held still answers like a missing one; [`Refused::Held`] (`ZN-H426`) while it
/// is held.
pub fn tenant_admission(state: &AppState, tenant: TenantId) -> Result<(), Refused> {
    admit(&state.suspended(), &state.holds(), tenant)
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
            Self::Suspended(t) => write!(
                f,
                "{}: tenant {} is suspended; make it active again to serve it",
                self.code(),
                t.0
            ),
        }
    }
}

impl std::error::Error for Refused {}

// ── One verdict for the server and the CLI | review 2026-12-19b ──

/// The admission verdict over the views it reads: the suspended tenants and the holds. Every
/// channel gets it through here, the server's through [`tenant_admission`] over its live views and
/// the `zn` CLI over what it read for its one tenant, so a condition added here reaches both.
///
/// # Errors
/// [`Refused::Suspended`] (`ZN-H510`) while the tenant is suspended, checked first so a suspended
/// tenant that is also held still answers like a missing one; [`Refused::Held`] (`ZN-H426`) while it
/// is held.
pub fn admit(
    suspended: &crate::suspended::Suspended,
    holds: &Holds,
    tenant: TenantId,
) -> Result<(), Refused> {
    if suspended.contains(tenant) {
        return Err(Refused::Suspended(tenant));
    }
    match holds.get(tenant) {
        Some(h) => Err(Refused::Held(h.clone())),
        None => Ok(()),
    }
}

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

    #[test]
    fn a_suspended_tenant_answers_exactly_like_an_unknown_host() {
        let refused = Refused::Suspended(TenantId(7));
        assert_eq!(refused.code(), "ZN-H510");
        let e = refused.api_error();
        let unknown = crate::tenant::unknown_host_error();
        assert_eq!(
            (e.status, e.code, e.body()),
            (unknown.status, unknown.code, unknown.body()),
            "nothing tells suspension from absence"
        );
        assert_eq!(
            refused.to_string(),
            "ZN-H510: tenant 7 is suspended; make it active again to serve it"
        );
    }

    /// The verdict over the two views: a suspended tenant first (also when held), then a held one,
    /// every other tenant admitted.
    #[test]
    fn admit_reads_the_suspended_view_before_the_holds() {
        use crate::suspended::Suspended;
        let holds = Holds::new(vec![hold(1), hold(2)], 3);
        let suspended = Suspended::new([TenantId(2), TenantId(4)]);
        assert_eq!(
            admit(&suspended, &holds, TenantId(1)),
            Err(Refused::Held(hold(1)))
        );
        assert_eq!(
            admit(&suspended, &holds, TenantId(2)),
            Err(Refused::Suspended(TenantId(2))),
            "suspended and held answers like a missing tenant"
        );
        assert_eq!(admit(&suspended, &holds, TenantId(3)), Ok(()));
        assert_eq!(
            admit(&suspended, &holds, TenantId(4)),
            Err(Refused::Suspended(TenantId(4)))
        );
        assert_eq!(
            admit(&Suspended::none(), &Holds::none(), TenantId(1)),
            Ok(())
        );
    }
}
