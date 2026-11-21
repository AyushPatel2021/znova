//! Authentication and the caller identity (docs/decisions.md section 7.1).
//!
//! Every channel turns a request into a [`Principal`] before touching data; the engine's `scope` path is
//! then the only way to read or write. Users and roles are business data in module `base`, reached
//! through [`PrincipalSource`].

use std::future::Future;

use zn_sql::Db;
use zn_sql::query::TenantId;

/// Who is calling: the tenant, the user, and what the user may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub tenant: TenantId,
    pub user: i64,
    /// Role ids (`<module>:<role>`), before the engine expands `implies`.
    pub roles: Vec<String>,
    /// The company the user works in now.
    pub company: i64,
    /// Every company the user may work in; always contains `company`.
    pub companies: Vec<i64>,
}

/// Loads a user's roles and companies. Module `base` implements it; until then tests use fixtures.
pub trait PrincipalSource: Send + Sync + 'static {
    /// The principal for `user` in `tenant`, or `None` when the user does not exist or is inactive.
    fn load(
        &self,
        db: &Db,
        tenant: TenantId,
        user: i64,
    ) -> impl Future<Output = Result<Option<Principal>, zn_sql::DbError>> + Send;
}
