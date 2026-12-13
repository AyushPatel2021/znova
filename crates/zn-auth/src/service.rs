//! Sign-in, sessions and credentials, independent of any transport. [`crate::http`] maps these to
//! routes; other channels (CLI, jobs, module `base`) call them directly. Sign-in itself is in
//! [`login`].

mod login;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use zn_sql::Db;
use zn_sql::query::TenantId;

use crate::cache::{Bounds, Cache, CacheStats};
use crate::config::AuthConfig;
use crate::error::{AuthError, LoginRule};
use crate::limiter::Limiter;
use crate::password::{self, Hasher};
use crate::schema::{LOGIN_MAX_CHARS, Names};
use crate::store::{self, Throttle};
use crate::time::{self, Micros};
use crate::token;
use crate::{Principal, PrincipalSource};

/// A login name as stored: trimmed and lowercased.
///
/// ponytail: Unicode NFC normalisation needs a dependency; add it with the breached-password work.
///
/// # Errors
/// `ZN-A510` when it is empty, longer than 254 characters, or contains a control character.
pub fn normalize_login(raw: &str) -> Result<String, AuthError> {
    let login = raw.trim().to_lowercase();
    if login.is_empty() {
        return Err(AuthError::InvalidLogin(LoginRule::Empty));
    }
    if login.chars().count() > LOGIN_MAX_CHARS {
        return Err(AuthError::InvalidLogin(LoginRule::TooLong {
            max: LOGIN_MAX_CHARS,
        }));
    }
    if login.chars().any(char::is_control) {
        return Err(AuthError::InvalidLogin(LoginRule::Control));
    }
    Ok(login)
}

/// A successful sign-in.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedIn {
    /// The session token for the cookie; shown to no one else and never stored.
    pub token: String,
    pub user: i64,
    /// Cookie lifetime: the session's absolute limit. The idle limit is enforced by the server, so an
    /// active session is never cut short by the browser dropping its cookie.
    pub max_age: Duration,
}

impl std::fmt::Debug for SignedIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignedIn")
            .field("user", &self.user)
            .field("max_age", &self.max_age)
            .finish_non_exhaustive()
    }
}

/// The sign-in and session service; cheap to clone.
pub struct Auth<S> {
    inner: Arc<Inner<S>>,
}

impl<S> Clone for Auth<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<S> std::fmt::Debug for Auth<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Auth")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

struct Inner<S> {
    db: Db,
    source: S,
    hasher: Hasher,
    limiter: Limiter,
    names: Names,
    config: AuthConfig,
    /// Principals per session ([`crate::cache`]).
    cache: Cache,
}

impl<S: PrincipalSource> Auth<S> {
    /// Validates `config` and computes the dummy hash (one hash's time).
    ///
    /// # Errors
    /// `ZN-A518` invalid configuration, `ZN-A513`, `ZN-A516` (also when the limiter's digest key
    /// cannot be drawn).
    pub fn new(db: Db, source: S, config: AuthConfig) -> Result<Self, AuthError> {
        config.validate()?;
        let hasher = Hasher::new(
            config.hash,
            config.hash_concurrency,
            config.hash_per_tenant,
            config.hash_wait,
        )?;
        let limiter = Limiter::new(
            config.per_login,
            config.per_network,
            config.limiter_capacity,
        )?;
        let names = Names::new().map_err(|_| AuthError::Config("table names"))?;
        let cache = Cache::new(Bounds {
            ttl: time::span(config.principal_cache_ttl),
            capacity: config.principal_cache_capacity,
            bytes: config.principal_cache_bytes,
            tenant_bytes: config.principal_cache_tenant_bytes,
            tenant_capacity: config.principal_cache_tenant_capacity,
        });
        Ok(Self {
            inner: Arc::new(Inner {
                db,
                source,
                hasher,
                limiter,
                names,
                config,
                cache,
            }),
        })
    }

    #[must_use]
    pub fn config(&self) -> &AuthConfig {
        &self.inner.config
    }

    fn throttle(&self) -> Throttle {
        let c = &self.inner.config;
        Throttle {
            threshold: i64::from(c.lockout_threshold),
            window: time::span(c.lockout_window),
            backstop: i64::from(c.backstop_threshold),
            backstop_window: time::span(c.backstop_window),
            backoff_max: time::span(c.backoff_max),
        }
    }

    /// The expiry of a session created at `created` and active at `now`.
    fn expiry(&self, created: Micros, now: Micros) -> Micros {
        let c = &self.inner.config;
        now.saturating_add(time::span(c.session_idle))
            .min(created.saturating_add(time::span(c.session_absolute)))
    }

    /// The principal of `user`, checked to belong to `tenant`.
    async fn principal(&self, tenant: TenantId, user: i64) -> Result<Option<Principal>, AuthError> {
        let i = &*self.inner;
        let Some(principal) = i.source.load(&i.db, tenant, user).await? else {
            return Ok(None);
        };
        if principal.tenant != tenant || principal.user != user {
            return Err(AuthError::Corrupt("principal of another tenant or user"));
        }
        Ok(Some(principal))
    }

    /// The caller behind a session token, moving the session's expiry when it was last written more
    /// than [`AuthConfig::touch_every`] ago (`touch_percent` of the idle window). A session read
    /// less than `principal_cache_ttl` ago is answered from memory without a database round trip,
    /// unless it is due a touch ([`crate::cache`]); between touches nothing is written.
    ///
    /// # Errors
    /// `ZN-A502` when the token is malformed, unknown, expired or revoked, or its user no longer
    /// loads; `ZN-A512`; `ZN-A514` when the principal source returns another tenant.
    pub async fn authenticate(
        &self,
        tenant: TenantId,
        token: &str,
    ) -> Result<Principal, AuthError> {
        self.authenticate_at(tenant, token, SystemTime::now()).await
    }

    /// [`Auth::authenticate`] at a given time.
    ///
    /// # Errors
    /// As [`Auth::authenticate`].
    pub async fn authenticate_at(
        &self,
        tenant: TenantId,
        token: &str,
        at: SystemTime,
    ) -> Result<Principal, AuthError> {
        let i = &*self.inner;
        let now = time::micros(at);
        let sha = token::presented(token).ok_or(AuthError::NotSignedIn)?;
        let touch_every = time::span(i.config.touch_every());
        if let Some((_, principal)) = i.cache.get(tenant, &sha, now, touch_every) {
            return Ok(principal);
        }
        let generation = i.cache.generation();
        let Some(mut session) = store::session_by_token(&i.db, &i.names, tenant, &sha, now).await?
        else {
            i.cache.drop_token(tenant, &sha);
            return Err(AuthError::NotSignedIn);
        };
        let Some(principal) = self.principal(tenant, session.user).await? else {
            i.cache.drop_token(tenant, &sha);
            return Err(AuthError::NotSignedIn);
        };
        if now.saturating_sub(session.last_seen) >= touch_every {
            let expires = self.expiry(session.created_at, now);
            store::touch_session(&i.db, &i.names, tenant, &session, &sha, now, expires).await?;
            session.last_seen = now;
            session.expires_at = expires;
        }
        i.cache
            .put(tenant, &sha, (session, principal.clone()), generation, now);
        Ok(principal)
    }

    /// Ends the session of `token`; `false` when there was none (already ended, or garbage).
    ///
    /// # Errors
    /// `ZN-A512`, `ZN-A514`.
    pub async fn logout(&self, tenant: TenantId, token: &str) -> Result<bool, AuthError> {
        let i = &*self.inner;
        let Some(sha) = token::presented(token) else {
            return Ok(false);
        };
        let now = time::micros(SystemTime::now());
        // First, so a database error below cannot leave the session served from memory. Only its
        // own key: the route needs no session, so a token nobody holds must not move the generation
        // (docs/decisions.md 7.1 "Principal cache").
        i.cache.drop_token(tenant, &sha);
        let ended = match store::session_by_token(&i.db, &i.names, tenant, &sha, now).await {
            Ok(Some(session)) => {
                store::end_session(&i.db, &i.names, tenant, session.id, &sha).await
            }
            Ok(None) => Ok(false),
            Err(e) => Err(e),
        };
        match ended {
            // A session ended, or may have: a request that read it meanwhile cannot store it back.
            Ok(true) | Err(_) => i.cache.forget_token(tenant, &sha, now),
            // Nothing ended here: unknown, expired, or ended by someone else, who forgot it.
            Ok(false) => i.cache.drop_token(tenant, &sha),
        }
        ended
    }

    /// Sets `user`'s login and password, creating the credential if needed. Changing it ends every
    /// session of the user and clears the backstop. `second_factor` lowers the minimum length to 8.
    ///
    /// # Errors
    /// `ZN-A509` length rules, `ZN-A510` login, `ZN-A517` login taken, `ZN-A505`, `ZN-A512`,
    /// `ZN-A513`, `ZN-A515`, `ZN-A516`.
    pub async fn set_password(
        &self,
        tenant: TenantId,
        user: i64,
        login: &str,
        password: &str,
        second_factor: bool,
    ) -> Result<(), AuthError> {
        let i = &*self.inner;
        let login = normalize_login(login)?;
        password::check_new(password, second_factor)?;
        let hash = i.hasher.hash(tenant, password).await?;
        let now = time::micros(SystemTime::now());
        let set = store::set_password(&i.db, &i.names, tenant, user, &login, hash, now).await;
        i.cache.forget_user(tenant, user, now);
        set
    }

    /// Ends every session of `user` by bumping the auth epoch; `false` when the user has no
    /// credential.
    ///
    /// # Errors
    /// `ZN-A512`, `ZN-A514`.
    pub async fn revoke_sessions(&self, tenant: TenantId, user: i64) -> Result<bool, AuthError> {
        let i = &*self.inner;
        let now = time::micros(SystemTime::now());
        let revoked = store::revoke_sessions(&i.db, &i.names, tenant, user, now).await;
        i.cache.forget_user(tenant, user, now);
        revoked
    }

    /// Drops every principal of `tenant` held in memory, so the next request of each session reads
    /// it again. The record API calls it after a write to the principal or the role model (a user
    /// deactivated, roles or companies changed); other processes see such a change within
    /// `principal_cache_ttl`.
    pub fn forget_principals(&self, tenant: TenantId) {
        let now = time::micros(SystemTime::now());
        self.inner.cache.forget_tenant(tenant, now);
    }

    /// What the principal cache holds and did: entries, bytes, shards, hits, misses, discarded and
    /// refused puts, evictions (rule 20).
    #[must_use]
    pub fn cache_stats(&self) -> CacheStats {
        self.inner.cache.stats()
    }

    /// The password-hashing slots: in use, waiters, refusals per bound (rule 20).
    #[must_use]
    pub fn hash_stats(&self) -> zn_fair::FairStats {
        self.inner.hasher.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logins_are_trimmed_and_lowercased() {
        assert_eq!(
            normalize_login("  Ada.Example@Example.ORG "),
            Ok("ada.example@example.org".to_owned())
        );
        assert_eq!(normalize_login("\u{c9}MILE"), Ok("\u{e9}mile".to_owned()));
        assert_eq!(
            normalize_login("   "),
            Err(AuthError::InvalidLogin(LoginRule::Empty))
        );
        assert_eq!(
            normalize_login(&"a".repeat(255)),
            Err(AuthError::InvalidLogin(LoginRule::TooLong { max: 254 }))
        );
        assert!(normalize_login(&"a".repeat(254)).is_ok());
        assert_eq!(
            normalize_login("a\u{7}b"),
            Err(AuthError::InvalidLogin(LoginRule::Control))
        );
    }

    #[test]
    fn signed_in_debug_hides_the_token() {
        let s = SignedIn {
            token: "secret-token".to_owned(),
            user: 7,
            max_age: Duration::from_secs(1),
        };
        let shown = format!("{s:?}");
        assert!(
            !shown.contains("secret-token") && shown.contains("user: 7"),
            "{shown}"
        );
    }
}
