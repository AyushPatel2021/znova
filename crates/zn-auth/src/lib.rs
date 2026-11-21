//! Authentication and the caller identity (docs/decisions.md section 7.1).
//!
//! Every channel turns a request into a [`Principal`] before touching data; the engine's `scope` path is
//! then the only way to read or write. Users and roles are business data in module `base`, reached
//! through [`PrincipalSource`].
//!
//! - [`Auth`] signs in with a password (Argon2id, [`password`]), issues opaque session tokens
//!   ([`token`]) stored only as SHA-256 in `zn_session`, and turns a token back into a [`Principal`].
//! - [`http`] exposes it to axum: the login, logout and `me` routes and the `protect` middleware.
//! - [`framework_migrations`] creates `zn_credential` and `zn_session` (tenant-scoped, FORCE RLS).

mod config;
mod error;
pub mod http;
mod limiter;
pub mod password;
mod prefix;
mod schema;
mod service;
mod store;
#[cfg(test)]
mod test_db;
mod time;
pub mod token;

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

pub use config::AuthConfig;
pub use error::{AuthError, LoginRule, PasswordRule};
pub use limiter::{Limiter, Rate};
pub use schema::{FrameworkMigration, LOGIN_MAX_CHARS, framework_migrations};
pub use service::{Auth, SignedIn, normalize_login};
