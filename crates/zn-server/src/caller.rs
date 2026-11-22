//! The caller of a request: the [`Principal`] the auth layer inserted, its expanded role set and the
//! `Ctx` filters resolve against (`docs/decisions.md` section 7.1: nothing else builds a `Ctx`).

use std::time::{Duration, SystemTime};

use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use zn_auth::Principal;
use zn_engine::compile::Ctx;
use zn_engine::registry::{Registry, RoleSet};
use zn_sql::query::TenantId;

use crate::clock;
use crate::error::{ApiError, code};
use crate::state::AppState;

/// Who is calling, ready for the compiler.
#[derive(Debug, Clone)]
pub struct Caller {
    pub principal: Principal,
    pub roles: RoleSet,
    pub ctx: Ctx,
}

impl Caller {
    /// The caller for `principal` at `now`, whose time zone is `offset` seconds from UTC now.
    #[must_use]
    pub fn new(registry: &Registry, principal: Principal, now: SystemTime, offset: i32) -> Self {
        let roles = registry.role_set(principal.roles.iter().map(String::as_str));
        let shift = Duration::from_secs(u64::from(offset.unsigned_abs()));
        let local = if offset >= 0 {
            now.checked_add(shift)
        } else {
            now.checked_sub(shift)
        };
        let ctx = Ctx {
            user: principal.user,
            company: principal.company,
            companies: principal.companies.clone(),
            tenant: principal.tenant.0,
            today: clock::date(local.unwrap_or(now)),
            utc_offset_minutes: i16::try_from(offset / 60).unwrap_or(0),
        };
        Self {
            principal,
            roles,
            ctx,
        }
    }

    #[must_use]
    pub fn tenant(&self) -> TenantId {
        self.principal.tenant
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

    /// `401 ZN-H401` without a principal, or with one for another tenant than the host's.
    fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> impl Future<Output = Result<Self, ApiError>> + Send {
        let principal = Self::principal(parts);
        let state = state.clone();
        async move {
            let principal = principal?;
            let offset = state
                .zones()
                .offset(state.db(), &principal.tz)
                .await?
                .unwrap_or(0);
            Ok(Self::new(
                state.registry(),
                principal,
                SystemTime::now(),
                offset,
            ))
        }
    }
}

impl Caller {
    /// The principal of the request when it belongs to the host's tenant.
    fn principal(parts: &Parts) -> Result<Principal, ApiError> {
        let tenant = parts.extensions.get::<TenantId>().copied();
        let Some(principal) = parts.extensions.get::<Principal>().cloned() else {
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
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use axum::http::Request;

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
            parts.extensions.insert(p);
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

    #[test]
    fn the_ctx_comes_from_the_principal() {
        let principal = principal();
        let now = UNIX_EPOCH + Duration::from_secs(86_400 * 3 + 5);
        let c = Caller::new(&Registry::default(), principal.clone(), now, 0);
        assert_eq!(
            (
                c.ctx.user,
                c.ctx.company,
                c.ctx.tenant,
                c.ctx.companies.clone()
            ),
            (4, 2, 9, vec![2, 3])
        );
        assert_eq!(c.ctx.today.to_string(), "1970-01-04");
        assert_eq!(c.ctx.utc_offset_minutes, 0);
        assert_eq!(c.tenant(), TenantId(9));
        assert_eq!(c.roles, RoleSet::default());
        // Five seconds into day 3 UTC is still day 2 an hour west, and the offset is in minutes.
        let west = Caller::new(&Registry::default(), principal.clone(), now, -3600);
        assert_eq!(
            (west.ctx.today.to_string(), west.ctx.utc_offset_minutes),
            ("1970-01-03".to_owned(), -60)
        );
        let east = Caller::new(&Registry::default(), principal, now, 5 * 3600 + 1800);
        assert_eq!(
            (east.ctx.today.to_string(), east.ctx.utc_offset_minutes),
            ("1970-01-04".to_owned(), 330)
        );
    }
}
