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

mod cache;
mod config;
pub mod credential;
mod error;
pub mod http;
mod limiter;
mod lookups;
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
use zn_sql::principal::{UserRow, UserShape};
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
    /// The user's IANA time zone (`Europe/Brussels`); [`UTC`] when the principal declares none, or the
    /// value is null or a zone the host does not know (docs/decisions.md 7.1).
    pub tz: String,
}

/// The time zone of a principal without a known one of its own.
pub const UTC: &str = "UTC";

/// Loads a user's roles, companies and time zone. The server implements it from the installed
/// principal declaration (docs/decisions.md 7.1); tests use fixtures.
///
/// A source with a [`PrincipalSource::shape`] is read together with the session, in one statement
/// ([`zn_sql::principal`]), and turned into a principal by [`PrincipalSource::finish`]; one without
/// is read by [`PrincipalSource::load`] after the session.
pub trait PrincipalSource: Send + Sync + 'static {
    /// What the source derives from a principal once, when it is read, and every request of the
    /// session then shares (the server: the expanded role set).
    type Grants: Send + Sync + 'static;

    /// The principal for `user` in `tenant`, or `None` when the user does not exist or is inactive.
    fn load(
        &self,
        db: &Db,
        tenant: TenantId,
        user: i64,
    ) -> impl Future<Output = Result<Option<Principal>, zn_sql::DbError>> + Send;

    /// The grants of `principal`; built once per read, never per request.
    fn grants(&self, principal: &Principal) -> Self::Grants;

    /// Where users live, for the read that joins the session and its user in one statement;
    /// `None` reads the session alone and then [`PrincipalSource::load`]. A password write also holds
    /// the user's record there and checks that it is still as its caller read it; `None` skips that
    /// ([`Auth::set_password`]).
    ///
    /// # Errors
    /// A declaration that does not resolve; the request is refused with it (`ZN-A512`).
    fn shape(&self) -> Result<Option<&UserShape>, zn_sql::DbError> {
        Ok(None)
    }

    /// The principal of `user` in `tenant` from the active user a joined read found; `None` when
    /// it may not sign in. Called only for a source with a [`PrincipalSource::shape`]: the default
    /// fails closed.
    fn finish(
        &self,
        db: &Db,
        tenant: TenantId,
        user: i64,
        found: UserRow,
    ) -> impl Future<Output = Result<Option<Principal>, zn_sql::DbError>> + Send {
        let _ = (db, tenant, user, found);
        std::future::ready(Err(zn_sql::DbError::Decode(
            "a principal source with a shape must finish what it read".to_owned(),
        )))
    }
}

pub use cache::CacheStats;
pub use config::{
    AuthConfig, PRINCIPAL_CACHE_BYTES, PRINCIPAL_CACHE_TENANT_BYTES,
    PRINCIPAL_CACHE_TENANT_CAPACITY, PRINCIPAL_CACHE_TTL_MAX,
};
pub use error::{AuthError, LoginRule, PasswordRule};
pub use limiter::{Limiter, Rate};
pub use schema::{LOGIN_MAX_CHARS, framework_migrations};
pub use service::{Auth, SetBy, SignedIn, normalize_login};

// Appended: the shared principal of a session (SV-3).
pub use cache::Signed;
pub use store::{SweptPage, sweep_failures, sweep_sessions};

// Appended: unknown tokens and their allowance per network (SEC-2).
pub use config::{
    UNKNOWN_CACHE_BYTES, UNKNOWN_CACHE_TENANT_CAPACITY, UNKNOWN_CACHE_TTL_MAX, UNKNOWN_ENTRY_BYTES,
};
pub use lookups::LookupStats;

// Appended: live tokens skip the allowance; marks' stats (SEC-2 review).
pub use cache::MarkStats;
pub use config::{LIVE_CACHE_TTL_MAX, UNKNOWN_NETWORKS};

// Appended: password strength and the offline breached list (docs/decisions.md 7.9).
pub mod breached;
mod strength;
pub use breached::{BreachedFile, BreachedStats};
pub use config::{
    BREACHED_BYTES_MAX, BREACHED_BYTES_MIN, BREACHED_SHARDS_MAX, BREACHED_TIMEOUT_MAX,
    BREACHED_TIMEOUT_MIN,
};
pub use error::StrengthRule;
pub use password::Context;

// Appended: failed sign-ins whose count could not be written (decisions 7.1, zn-auth as built).
pub use service::SignInStats;

// Appended: password sets per signed-in user (rule 19; docs/decisions.md 7.9).
mod actors;
pub use actors::PasswordSetStats;

// Appended: writes per principal (docs/decisions.md 8 "Writes per principal").
pub mod allowance;
