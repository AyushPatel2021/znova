//! The caller of a request: the [`Principal`] the auth layer inserted, its expanded role set and the
//! `Ctx` filters resolve against (`docs/decisions.md` section 7.1: nothing else builds a `Ctx`).
//!
//! The principal and its role set are the session's shared ones (an `Arc` each, built when the
//! session was read, SV-3): a request takes two reference counts, never a copy; only a principal
//! inserted without one (the in-process API, test fixtures) has its role set built here.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use zn_auth::Principal;
use zn_engine::compile::Ctx;
use zn_engine::registry::{Operation, Registry, RoleSet};
use zn_sql::audit::Via;
use zn_sql::query::{Cond, TenantId};

use crate::clock;
use crate::error::{ApiError, code};
use crate::state::AppState;

/// Who is calling, ready for the compiler.
#[derive(Debug, Clone)]
pub struct Caller {
    tenant: TenantId,
    tz: Tz,
    pub roles: Arc<RoleSet>,
    /// Company and companies are read from here (`Ctx::company`, `Ctx::companies`).
    pub ctx: Ctx,
    /// The signed-in user, the only source of it; `None` for a schedule run as its role
    /// (docs/decisions.md 2.3), which writes no `created_by`/`updated_by` and passes `params.user` as
    /// null.
    pub user: Option<i64>,
    /// The operator a tool makes the request for (`cli:<operator>`, [`Operator`]): the audit
    /// records of its writes name the operator and no user. `None` for every other request and run.
    operator: Option<Via>,
}

impl Caller {
    /// The caller for `principal` at `now`, whose time zone is `offset` seconds from UTC now, or
    /// unknown to the zone table (`None`: `today` and the zone in UTC, #810); `None` when the
    /// principal's current company is not among its companies (`Ctx::for_user` fails closed; the
    /// principal reader never yields one).
    #[must_use]
    pub fn new(
        registry: &Registry,
        principal: Principal,
        now: SystemTime,
        offset: Option<i32>,
    ) -> Option<Self> {
        let roles = Arc::new(registry.role_set(principal.roles.iter().map(String::as_str)));
        Self::shared(Arc::new(principal), roles, now, offset)
    }

    /// [`Caller::new`] for a shared principal and the role set built with it.
    #[must_use]
    pub fn shared(
        principal: Arc<Principal>,
        roles: Arc<RoleSet>,
        now: SystemTime,
        offset: Option<i32>,
    ) -> Option<Self> {
        // A date's midnight is resolved in the zone by Postgres (decisions 7.1, #810): only a name
        // the zone table knows is passed on; the offset gives `today` alone.
        let zone = if offset.is_some() {
            principal.tz.clone()
        } else {
            zn_engine::compile::UTC.to_owned()
        };
        let offset = offset.unwrap_or(0);
        let shift = Duration::from_secs(u64::from(offset.unsigned_abs()));
        let local = if offset >= 0 {
            now.checked_add(shift)
        } else {
            now.checked_sub(shift)
        };
        let ctx = Ctx::for_user(
            principal.tenant.0,
            principal.user,
            principal.company,
            principal.companies.clone(),
            clock::date(local.unwrap_or(now)),
            zone,
        )?;
        Some(Self {
            tenant: principal.tenant,
            user: Some(principal.user),
            tz: Tz::Principal(principal),
            roles,
            ctx,
            operator: None,
        })
    }

    #[must_use]
    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    /// Binds `$ctx companies` as one array only up to `max` companies
    /// ([`Ctx::with_inline_companies`]).
    #[must_use]
    pub fn with_inline_companies(self, max: usize) -> Self {
        Self {
            ctx: self.ctx.with_inline_companies(max),
            ..self
        }
    }

    /// The caller's IANA time zone (`UTC` for a role run).
    #[must_use]
    pub fn tz(&self) -> &str {
        match &self.tz {
            Tz::Principal(p) => &p.tz,
            Tz::Utc => zn_auth::UTC,
        }
    }

    /// Compiles the caller's filters under the operator's `limits` ([`Ctx::with_filter_limits`]).
    #[must_use]
    pub fn with_filter_limits(self, limits: zn_engine::compile::FilterLimits) -> Self {
        Self {
            ctx: self.ctx.with_filter_limits(limits),
            ..self
        }
    }
}

fn not_signed_in() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        code::NOT_SIGNED_IN,
        "sign in to use this endpoint",
    )
}

impl FromRequestParts<AppState> for Caller {
    type Rejection = ApiError;

    /// `401 ZN-H401` without a principal, with one for another tenant than the host's, or with one
    /// whose current company is not among its companies.
    fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> impl Future<Output = Result<Self, ApiError>> + Send {
        let principal = Self::principal(parts);
        let roles = parts.extensions.get::<Arc<RoleSet>>().cloned();
        let operator = parts.extensions.get::<Operator>().map(|o| o.0.clone());
        let state = state.clone();
        async move {
            let principal = principal?;
            // One instant for the offset and the caller's date, so both are of the same moment.
            let now = SystemTime::now();
            let offset = state
                .zones()
                .offset_at(state.db(), &principal.tz, now)
                .await?;
            let (tenant, user) = (principal.tenant.0, principal.user);
            let roles = roles.unwrap_or_else(|| {
                Arc::new(
                    state
                        .registry()
                        .role_set(principal.roles.iter().map(String::as_str)),
                )
            });
            let caller = Self::shared(principal, roles, now, offset).ok_or_else(|| {
                tracing::warn!(
                    tenant,
                    user,
                    "principal's company is not among its companies"
                );
                not_signed_in()
            })?;
            // Above `ZN_COMPANIES_INLINE` companies, `$ctx companies` reads the caller's links
            // (no cap on a user's companies, docs/decisions.md 7.1).
            // `ZN_FILTER_*`: how large one caller filter may be (CLAUDE.md rule 18).
            Ok(Self {
                operator,
                ..caller
                    .with_inline_companies(state.reads().companies_inline)
                    .with_filter_limits(state.reads().filter)
            })
        }
    }
}

impl Caller {
    /// The principal of the request when it belongs to the host's tenant.
    fn principal(parts: &Parts) -> Result<Arc<Principal>, ApiError> {
        let tenant = parts.extensions.get::<TenantId>().copied();
        let Some(principal) = parts.extensions.get::<Arc<Principal>>().cloned() else {
            return Err(not_signed_in());
        };
        if tenant != Some(principal.tenant) {
            tracing::warn!(
                host_tenant = tenant.map(|t| t.0),
                principal_tenant = principal.tenant.0,
                "principal for another tenant"
            );
            return Err(not_signed_in());
        }
        Ok(principal)
    }

    /// The caller of a job run as `role` in `tenant` (docs/decisions.md 2.3): no user and no current
    /// company (every condition on `$ctx user` or `$ctx company` keeps rows out), exactly the role's
    /// rights (plus what it implies), every company of the tenant without reading or listing one
    /// (`Ctx::role_run`), and `today` in UTC. The job worker runs none where the registry declares
    /// no principal (no company model, so no companies).
    #[must_use]
    pub(crate) fn role(registry: &Registry, tenant: TenantId, role: &str, now: SystemTime) -> Self {
        Self {
            tenant,
            tz: Tz::Utc,
            user: None,
            roles: Arc::new(registry.role_set([role])),
            ctx: Ctx::role_run(tenant.0, clock::date(now)),
            operator: None,
        }
    }
}

/// Where a caller's time zone comes from: the shared principal, or UTC for a role run.
#[derive(Debug, Clone)]
enum Tz {
    Principal(Arc<Principal>),
    Utc,
}

// ── The operator a tool acts for | docs/decisions.md 7.7 "As built (AUDIT-1, the user writers)" ──

/// A request extension only the in-process caller inserts ([`crate::local::Local::as_operator`]):
/// the operator a tool makes the request for, named by the audit records of its writes. No HTTP
/// request can carry it: extensions are set by the server, never read from the wire.
#[derive(Debug, Clone)]
pub struct Operator(pub Via);

impl Caller {
    /// The operator this request is made for ([`Operator`]), `None` for a user's own request and
    /// for a run.
    #[must_use]
    pub fn operator(&self) -> Option<&Via> {
        self.operator.as_ref()
    }
}

// ── Account administration | docs/decisions.md 7.9 "Account administration" ──

/// Whether an update scope's `rows` on the principal model make an account administrator: only an
/// unnarrowed one ([`Cond::True`]); no right (`None`) or one a record rule narrows is not.
pub(crate) fn administers(rows: Option<&Cond>) -> bool {
    rows == Some(&Cond::True)
}

impl Caller {
    /// Whether this caller administers the account (`account_admin`): its update right on the
    /// principal model is not narrowed by any record rule ([`administers`]). No principal model or
    /// no such right is `false`. It reads no database and depends on no record, so its answer tells
    /// nothing about one. The one rule behind every account-wide gate: the password route, the
    /// audit log, numbers given on a create and the writes to user records only an administrator
    /// makes.
    ///
    /// # Errors
    /// The compiler's errors on the principal model's access.
    pub(crate) fn account_admin(&self, state: &AppState) -> Result<bool, ApiError> {
        let Some(principal) = state.registry().principal() else {
            return Ok(false);
        };
        let scope = crate::records::related_scope(state, self, principal.model, Operation::Update)?;
        Ok(administers(scope.as_ref().map(|s| &s.rows)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use axum::http::Request;

    use zn_engine::compile::CompanyScope;

    use super::*;

    fn principal() -> Principal {
        Principal {
            tenant: TenantId(9),
            user: 4,
            roles: vec!["demo:none".into()],
            company: 2,
            companies: vec![2, 3],
            tz: zn_auth::UTC.to_owned(),
        }
    }

    /// Request parts carrying the host's tenant and the principal, each when given.
    fn parts(tenant: Option<TenantId>, principal: Option<Principal>) -> Parts {
        let (mut parts, ()) = Request::new(()).into_parts();
        if let Some(t) = tenant {
            parts.extensions.insert(t);
        }
        if let Some(p) = principal {
            parts.extensions.insert(Arc::new(p));
        }
        parts
    }

    #[test]
    fn only_a_principal_of_the_hosts_tenant_is_a_caller() {
        let code = |p: &Parts| Caller::principal(p).map(|c| c.user).map_err(|e| e.code);
        assert_eq!(code(&parts(Some(TenantId(9)), Some(principal()))), Ok(4));
        let refused = Err(code::NOT_SIGNED_IN);
        assert_eq!(
            code(&parts(Some(TenantId(8)), Some(principal()))),
            refused,
            "another tenant"
        );
        assert_eq!(
            code(&parts(None, Some(principal()))),
            refused,
            "no tenant resolved"
        );
        assert_eq!(
            code(&parts(Some(TenantId(9)), None)),
            refused,
            "not signed in"
        );
        assert_eq!(code(&parts(None, None)), refused);
    }

    fn caller(principal: Principal, now: SystemTime, offset: Option<i32>) -> Caller {
        Caller::new(&Registry::default(), principal, now, offset)
            .unwrap_or_else(|| panic!("the principal's company is among its companies"))
    }

    #[test]
    fn the_ctx_comes_from_the_principal() {
        let principal = principal();
        let now = UNIX_EPOCH + Duration::from_secs(86_400 * 3 + 5);
        let c = caller(principal.clone(), now, Some(0));
        assert_eq!(
            (
                c.ctx.user(),
                c.ctx.company(),
                c.ctx.tenant(),
                c.ctx.companies()
            ),
            (Some(4), Some(2), 9, CompanyScope::Listed(&[2, 3]))
        );
        assert_eq!(c.ctx.today().to_string(), "1970-01-04");
        assert_eq!(c.ctx.zone(), "UTC");
        assert_eq!(c.tenant(), TenantId(9));
        assert_eq!(*c.roles, RoleSet::default());
        assert_eq!(c.user, Some(4));
        // Five seconds into day 3 UTC is still day 2 an hour west; the zone is the principal's.
        let in_zone = |tz: &str| Principal {
            tz: tz.to_owned(),
            ..principal.clone()
        };
        let west = caller(in_zone("Atlantic/Azores"), now, Some(-3600));
        assert_eq!(
            (west.ctx.today().to_string(), west.ctx.zone()),
            ("1970-01-03".to_owned(), "Atlantic/Azores")
        );
        let east = caller(in_zone("Asia/Kolkata"), now, Some(5 * 3600 + 1800));
        assert_eq!(
            (east.ctx.today().to_string(), east.ctx.zone()),
            ("1970-01-04".to_owned(), "Asia/Kolkata")
        );
        // A name the zone table does not know is never passed on: UTC, for today and midnights.
        let unknown = caller(in_zone("Mars/Olympus"), now, None);
        assert_eq!(
            (unknown.ctx.today().to_string(), unknown.ctx.zone()),
            ("1970-01-04".to_owned(), "UTC")
        );
    }

    #[test]
    fn a_company_outside_the_companies_is_no_caller() {
        let now = UNIX_EPOCH;
        let stray = Principal {
            company: 5,
            ..principal()
        };
        assert!(Caller::new(&Registry::default(), stray, now, Some(0)).is_none());
        let none = Principal {
            companies: Vec::new(),
            ..principal()
        };
        assert!(Caller::new(&Registry::default(), none, now, Some(0)).is_none());
    }

    #[test]
    fn a_role_run_has_no_user_and_every_company() {
        let now = UNIX_EPOCH + Duration::from_secs(86_400 * 3 + 5);
        let c = Caller::role(&Registry::default(), TenantId(9), "demo:none", now);
        assert_eq!((c.user, c.ctx.user()), (None, None));
        assert_eq!(
            (c.ctx.company(), c.ctx.companies()),
            (None, CompanyScope::Every)
        );
        assert_eq!(
            (c.ctx.today().to_string(), c.tz()),
            ("1970-01-04".to_owned(), "UTC")
        );
        assert_eq!(c.tenant(), TenantId(9));
    }

    #[test]
    fn only_an_unnarrowed_update_right_administers_the_account() {
        use zn_sql::query::{CmpOp, Col, Value};
        assert!(administers(Some(&Cond::True)));
        assert!(!administers(None));
        assert!(!administers(Some(&Cond::False)));
        let own = Cond::Cmp {
            col: Col {
                alias: zn_sql::Ident::new("t0").unwrap_or_else(|e| panic!("{e}")),
                column: zn_sql::Ident::new("id").unwrap_or_else(|e| panic!("{e}")),
            },
            op: CmpOp::Eq,
            value: Value::Int(3),
        };
        assert!(!administers(Some(&own)));
        assert!(!administers(Some(&Cond::And(vec![Cond::True, own]))));
    }
}
