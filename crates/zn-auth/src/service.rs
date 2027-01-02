//! Sign-in, sessions and credentials, independent of any transport. [`crate::http`] maps these to
//! routes; other channels (CLI, jobs, module `base`) call them directly. Sign-in itself is in
//! [`login`].

mod login;

pub use login::SignInStats;

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use zn_sql::Db;
use zn_sql::audit::{self, AuditError, Body, Via};
use zn_sql::principal::{PrincipalRead, Start};
use zn_sql::query::TenantId;

use crate::breached::{Breached, BreachedStats};
use crate::cache::{Bounds, Cache, CacheStats, Flight, Kind, Look, MarkBounds, Ran, Signed};
use crate::config::AuthConfig;
use crate::error::{AuthError, LoginRule};
use crate::limiter::Limiter;
use crate::lookups::{LookupStats, Lookups};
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
pub struct Auth<S: PrincipalSource> {
    inner: Arc<Inner<S>>,
}

impl<S: PrincipalSource> Clone for Auth<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<S: PrincipalSource> std::fmt::Debug for Auth<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Auth")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

struct Inner<S: PrincipalSource> {
    db: Db,
    source: S,
    hasher: Hasher,
    limiter: Limiter,
    names: Names,
    config: AuthConfig,
    /// Principals per session ([`crate::cache`]).
    cache: Cache<S::Grants>,
    /// The allowance of lookups that find no session, per client network ([`crate::lookups`]).
    lookups: Lookups,
    /// The breached-password list, or off ([`crate::breached`]).
    breached: Breached,
    /// The sign-in lookups' last logged state, so a failing list warns once, not per sign-in.
    sign_in_lookups: LookupState,
    /// Failed sign-ins answered `ZN-A501` whose count could not be written ([`login`]).
    uncounted: login::Uncounted,
    /// Compare-and-swap rounds of a failure count; a test sets 0 to force `ZN-A515`.
    #[cfg(test)]
    cas_tries: std::sync::atomic::AtomicUsize,
    /// Password sets per signed-in user ([`crate::actors`]).
    actors: crate::actors::Actors,
}

/// Whose allowance a session lookup spends when it finds no session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Count {
    /// Nobody's: an in-process caller, or a path another limit already bounds (sign-in).
    Inside,
    /// The client network of an HTTP request.
    Client(IpAddr),
}

impl<S: PrincipalSource> Auth<S> {
    /// Validates `config`, opens the breached list and checks its header (its body is verified by
    /// [`Auth::verify_breached`], or in the background on first use), and computes the dummy hash
    /// (one hash's time).
    ///
    /// # Errors
    /// `ZN-A518` invalid configuration, `ZN-A622` a list file that fails its header checks,
    /// `ZN-A513`, `ZN-A516` (also when the limiter's digest key cannot be drawn).
    pub fn new(db: Db, source: S, config: AuthConfig) -> Result<Self, AuthError> {
        config.validate()?;
        let breached = Breached::open(
            &config.breached,
            config.breached_settings(),
            config.breached_timeout,
        )?;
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
            unknown: MarkBounds {
                ttl: time::span(config.unknown_cache_ttl),
                capacity: config.unknown_cache_capacity(),
                tenant_capacity: config.unknown_cache_tenant_capacity,
            },
            live: MarkBounds {
                ttl: time::span(config.live_cache_ttl),
                capacity: config.live_cache_capacity(),
                tenant_capacity: config.live_cache_tenant_capacity,
            },
        });
        let lookups = Lookups::new(config.unknown_per_network, config.unknown_networks);
        let actors =
            crate::actors::Actors::new(config.password_sets_per_actor, config.password_set_actors);
        Ok(Self {
            inner: Arc::new(Inner {
                db,
                source,
                hasher,
                limiter,
                names,
                config,
                cache,
                lookups,
                breached,
                sign_in_lookups: LookupState::default(),
                uncounted: login::Uncounted::default(),
                #[cfg(test)]
                cas_tries: std::sync::atomic::AtomicUsize::new(store::CAS_TRIES),
                actors,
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
        let principal = i.source.load(&i.db, tenant, user).await?;
        checked(principal, tenant, user)
    }

    /// The caller behind a session token, moving the session's expiry when it was last written more
    /// than [`AuthConfig::touch_every`] ago (`touch_percent` of the idle window). A session read
    /// less than `principal_cache_ttl` ago is answered from memory without a database round trip;
    /// one due a touch sends only the touch and keeps its principal ([`crate::cache`]); between
    /// touches nothing is written. Concurrent requests of one token share one refresh.
    ///
    /// # Errors
    /// `ZN-A502` when the token is malformed, unknown, expired or revoked, or its user no longer
    /// loads; `ZN-A512`; `ZN-A514` when the principal source returns another tenant.
    pub async fn authenticate(
        &self,
        tenant: TenantId,
        token: &str,
    ) -> Result<Arc<Principal>, AuthError> {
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
    ) -> Result<Arc<Principal>, AuthError> {
        self.signed_at(tenant, token, at)
            .await
            .map(|signed| signed.principal)
    }

    /// [`Auth::authenticate`] with the grants the source derived: what the `protect` middleware
    /// hands to the handlers.
    ///
    /// # Errors
    /// As [`Auth::authenticate`].
    pub async fn signed(
        &self,
        tenant: TenantId,
        token: &str,
    ) -> Result<Signed<S::Grants>, AuthError> {
        self.signed_at(tenant, token, SystemTime::now()).await
    }

    /// [`Auth::signed`] at a given time.
    ///
    /// # Errors
    /// As [`Auth::authenticate`].
    pub async fn signed_at(
        &self,
        tenant: TenantId,
        token: &str,
        at: SystemTime,
    ) -> Result<Signed<S::Grants>, AuthError> {
        self.resolve(tenant, token, at, Count::Inside).await
    }

    /// Ends the session of `token`; `false` when there was none (already ended, or garbage).
    ///
    /// # Errors
    /// `ZN-A512`, `ZN-A514`.
    pub async fn logout(&self, tenant: TenantId, token: &str) -> Result<bool, AuthError> {
        self.end(tenant, token, Count::Inside, SystemTime::now())
            .await
    }

    /// Sets `user`'s login and password, creating the credential if needed. Changing it ends every
    /// session of the user and clears the backstop. `second_factor` lowers the minimum length to 8.
    /// The strength rules use the login, `znova` and the first label of `by.host` as context
    /// words. The change commits with its audit record (`password.set` when `by.actor` is `user`,
    /// else `password.reset`; docs/decisions.md 7.7).
    ///
    /// `login` is the login of the user's record exactly as it is stored: a source with a
    /// [`PrincipalSource::shape`] has the write lock that record and compare it, so a user deleted or
    /// given another login since the caller's read is `ZN-A515` with nothing changed (docs/decisions.md
    /// 7.1 "Sign-in and the credential link"). The credential holds its normalised form.
    ///
    /// # Errors
    /// `ZN-A509` length rules, `ZN-A621` strength rules, `ZN-A620` a breached password, `ZN-A622`
    /// no verified breached list yet, `ZN-A626` its check timed out, `ZN-A510` login, `ZN-A517`
    /// login taken, `ZN-A505`, `ZN-A532`, `ZN-A512`, `ZN-A513`, `ZN-A515`, `ZN-A516`; the audit
    /// record's `ZN-A561` (no audit head), `ZN-A562` (a model or user no record names, or `by.actor`
    /// is `user`: a user's own set goes through [`Auth::set_own_password`]),
    /// `ZN-A563`, `ZN-A564`, each leaving the password unchanged.
    pub async fn set_password(
        &self,
        tenant: TenantId,
        user: i64,
        login: &str,
        password: &str,
        second_factor: bool,
        by: &SetBy<'_>,
    ) -> Result<(), AuthError> {
        let how = SetHow {
            second_factor,
            setter: store::Setter::Admin,
        };
        self.set_as(tenant, user, login, password, by, how)
            .await
            .map(drop)
    }

    /// Ends every session of `user` by bumping the auth epoch, with its `session.revoke` audit
    /// record by `by` in the same commit (decisions 7.7; its detail's `keys` is `false`, as this
    /// ends sessions only); `false`, with nothing written, when the user has no credential.
    /// `by.host` is not used.
    ///
    /// # Errors
    /// `ZN-A512`, `ZN-A514`; `ZN-A562` a record body refused (a user below 1, a model that is no
    /// framework name) and `ZN-A563` one over the body limit, both before anything is sent;
    /// `ZN-A561`, `ZN-A564` the append refused (the transaction rolled back).
    pub async fn revoke_sessions(
        &self,
        tenant: TenantId,
        user: i64,
        by: &SetBy<'_>,
    ) -> Result<bool, AuthError> {
        let i = &*self.inner;
        let record = Body::session_revoke(by.actor, by.via.clone(), by.model, user, false)
            .and_then(|body| audit::append(tenant, &body, i.config.audit_body))
            .map_err(AuthError::Audit)?;
        let now = time::micros(SystemTime::now());
        let revoked = store::revoke_sessions(&i.db, &i.names, tenant, user, now, record).await;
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

    // ── One refresh per token: the joined read, or a touch alone (SV-2) ──

    /// The work of one token's flight: a touch when only that is due (`due`, the cached session
    /// and principal), else the joined read; the flight ends for later requests once its outcome
    /// is stored.
    async fn refresh(
        &self,
        tenant: TenantId,
        sha: &str,
        now: time::Micros,
        due: Option<(store::Session, Signed<S::Grants>)>,
        flight: &Arc<Flight<S::Grants>>,
    ) -> Result<Signed<S::Grants>, AuthError> {
        let i = &*self.inner;
        let generation = i.cache.generation();
        let outcome = if let Some((session, signed)) = due {
            i.cache.count(Ran::Touch);
            self.touch(tenant, sha, session, now, generation)
                .await
                .map(|()| signed)
        } else {
            i.cache.count(Ran::Refresh);
            self.read(tenant, sha, now, generation).await
        };
        i.cache.land(tenant, sha, flight);
        outcome
    }

    /// Touches a cached session due one and keeps its principal; a session no longer live is
    /// refused (`ZN-A502`) and its entry dropped.
    async fn touch(
        &self,
        tenant: TenantId,
        sha: &str,
        mut session: store::Session,
        now: time::Micros,
        generation: u64,
    ) -> Result<(), AuthError> {
        let i = &*self.inner;
        let expires = self.expiry(session.created_at, now);
        if !store::touch_session(&i.db, &i.names, tenant, &session, sha, now, expires).await? {
            i.cache.drop_token(tenant, sha);
            return Err(AuthError::NotSignedIn);
        }
        session.last_seen = now;
        session.expires_at = expires;
        i.cache.touched(tenant, sha, session, generation);
        Ok(())
    }

    /// The session of `sha` and its principal from the database: one joined statement when the
    /// source has a shape, else the session and then [`PrincipalSource::load`]; touched when due,
    /// stored unless the tenant forgot something since `generation`.
    async fn read(
        &self,
        tenant: TenantId,
        sha: &str,
        now: time::Micros,
        generation: u64,
    ) -> Result<Signed<S::Grants>, AuthError> {
        let i = &*self.inner;
        let Some((mut session, principal)) = self.load_session(tenant, sha, now).await? else {
            // Dropped whether or not the refusal is remembered (it may be off, full or stale).
            i.cache.drop_token(tenant, sha);
            i.cache.put_unknown(tenant, sha, generation, now);
            return Err(AuthError::NotSignedIn);
        };
        if now.saturating_sub(session.last_seen) >= time::span(i.config.touch_every()) {
            let expires = self.expiry(session.created_at, now);
            if !store::touch_session(&i.db, &i.names, tenant, &session, sha, now, expires).await? {
                i.cache.drop_token(tenant, sha);
                return Err(AuthError::NotSignedIn);
            }
            session.last_seen = now;
            session.expires_at = expires;
        }
        i.cache.put_live(tenant, sha, session.user, generation, now);
        let grants = i.source.grants(&principal);
        let signed = Signed::new(principal, grants).marked(session.breached);
        i.cache
            .put(tenant, sha, (session, signed.clone()), generation, now);
        Ok(signed)
    }

    /// The live session of `sha` and the principal of its user; `None` when either is missing.
    async fn load_session(
        &self,
        tenant: TenantId,
        sha: &str,
        now: time::Micros,
    ) -> Result<Option<(store::Session, Principal)>, AuthError> {
        let i = &*self.inner;
        let Some(shape) = i.source.shape()? else {
            let Some(session) = store::session_by_token(&i.db, &i.names, tenant, sha, now).await?
            else {
                return Ok(None);
            };
            let principal = self.principal(tenant, session.user).await?;
            return Ok(principal.map(|p| (session, p)));
        };
        let read = PrincipalRead {
            shape,
            start: Start::Row {
                select: Box::new(store::session_select(&i.names, tenant, sha, now)),
                user: store::session_user(&i.names),
            },
        };
        let Some(found) = i.db.principal(&read).await? else {
            return Ok(None);
        };
        let session = store::session_row(&found.row)?;
        let Some(user) = found.user else {
            return Ok(None);
        };
        let principal = i.source.finish(&i.db, tenant, session.user, user).await?;
        Ok(checked(principal, tenant, session.user)?.map(|p| (session, p)))
    }

    // ── Unknown tokens: a short memory of refusals, an allowance per network (SEC-2) ──

    /// [`Auth::signed`] for an HTTP request from `client`: a lookup that is not answered from
    /// memory, of a token not found live lately, takes one of the client network's allowance and
    /// keeps it only when it finds no session (`crate::lookups`).
    ///
    /// # Errors
    /// As [`Auth::authenticate`]; `ZN-A533` when the network's allowance is spent (nothing sent).
    pub async fn signed_from(
        &self,
        tenant: TenantId,
        token: &str,
        client: IpAddr,
    ) -> Result<Signed<S::Grants>, AuthError> {
        self.signed_from_at(tenant, token, client, SystemTime::now())
            .await
    }

    /// [`Auth::signed_from`] at a given time (tests, replays).
    ///
    /// # Errors
    /// As [`Auth::signed_from`].
    pub async fn signed_from_at(
        &self,
        tenant: TenantId,
        token: &str,
        client: IpAddr,
        at: SystemTime,
    ) -> Result<Signed<S::Grants>, AuthError> {
        self.resolve(tenant, token, at, Count::Client(client)).await
    }

    /// [`Auth::logout`] for an HTTP request from `client`: a lookup that ends no session spends
    /// the client network's allowance like [`Auth::signed_from`].
    ///
    /// # Errors
    /// As [`Auth::logout`]; `ZN-A533` when the network's allowance is spent (nothing sent).
    pub async fn logout_from(
        &self,
        tenant: TenantId,
        token: &str,
        client: IpAddr,
    ) -> Result<bool, AuthError> {
        self.logout_from_at(tenant, token, client, SystemTime::now())
            .await
    }

    /// [`Auth::logout_from`] at a given time (tests, replays).
    ///
    /// # Errors
    /// As [`Auth::logout_from`].
    pub async fn logout_from_at(
        &self,
        tenant: TenantId,
        token: &str,
        client: IpAddr,
        at: SystemTime,
    ) -> Result<bool, AuthError> {
        self.end(tenant, token, Count::Client(client), at).await
    }

    /// The allowance of lookups that find no session: refused, spent, evicted, networks held
    /// (rule 20).
    #[must_use]
    pub fn lookup_stats(&self) -> LookupStats {
        self.inner.lookups.stats()
    }

    /// The caller behind `token` at `at`: from memory (a principal, or a refusal of a token found
    /// unknown moments ago), else through the token's flight, spending `from`'s allowance when
    /// the read it runs finds no session.
    async fn resolve(
        &self,
        tenant: TenantId,
        token: &str,
        at: SystemTime,
        from: Count,
    ) -> Result<Signed<S::Grants>, AuthError> {
        let i = &*self.inner;
        let now = time::micros(at);
        let sha = token::presented(token).ok_or(AuthError::NotSignedIn)?;
        let touch_every = time::span(i.config.touch_every());
        let (due, live, joined) = match i.cache.look(tenant, &sha, now, touch_every) {
            Look::Hit(signed) => return Ok(signed),
            Look::Unknown => return Err(AuthError::NotSignedIn),
            Look::Refresh { due, live, flight } => (due, live, flight),
        };
        let Some(flight) = joined.flight() else {
            return Err(AuthError::Corrupt("a principal refresh without its flight"));
        };
        // Not counted: a touch (its session was read live moments ago) and a token found live
        // (counted as a live hit only where it would have been counted).
        let counted = match from {
            Count::Client(client) if due.is_none() && !live => Some(client),
            Count::Client(_) if due.is_none() => {
                i.cache.live_skipped();
                None
            }
            Count::Client(_) | Count::Inside => None,
        };
        let mut ran = false;
        let mut outcome = flight
            .get_or_init(|| {
                ran = true;
                self.run(tenant, &sha, now, due, counted, flight)
            })
            .await
            .clone();
        if !ran {
            i.cache.count(Ran::Shared);
            // The runner's network was refused before its read, and this request is not counted
            // (an in-process caller, a live token): it reads once itself rather than share a 429
            // that was never its own. A touch's flight never counts, so this one was a read.
            if counted.is_none() && matches!(outcome, Err(AuthError::TooManyLookups { .. })) {
                outcome = self.refresh(tenant, &sha, now, None, flight).await;
            }
        }
        drop(joined);
        outcome
    }

    /// The runner of a token's flight: takes `counted`'s allowance (only the runner does, so
    /// requests that join spend nothing), refreshes, and keeps the token only when the read found
    /// no session; a runner dropped mid-read (the client went away) gives it back. A refused
    /// network ends the flight with `ZN-A533`, which its counted joiners share; the others read.
    async fn run(
        &self,
        tenant: TenantId,
        sha: &str,
        now: time::Micros,
        due: Option<(store::Session, Signed<S::Grants>)>,
        counted: Option<IpAddr>,
        flight: &Arc<Flight<S::Grants>>,
    ) -> Result<Signed<S::Grants>, AuthError> {
        let i = &*self.inner;
        let allowance = match counted.map(|c| i.lookups.take(c, Instant::now())) {
            Some(Err(retry_after)) => {
                i.cache.land(tenant, sha, flight);
                return Err(AuthError::TooManyLookups { retry_after });
            }
            Some(Ok(taken)) => Some(taken),
            None => None,
        };
        let outcome = self.refresh(tenant, sha, now, due, flight).await;
        if let Some(allowance) = allowance {
            if matches!(outcome, Err(AuthError::NotSignedIn)) {
                allowance.spend();
            } else {
                allowance.give_back(Instant::now());
            }
        }
        outcome
    }

    /// Ends the session of `token`, spending `from`'s allowance when the lookup ends nothing; a
    /// token found unknown moments ago ends nothing without a lookup.
    async fn end(
        &self,
        tenant: TenantId,
        token: &str,
        from: Count,
        at: SystemTime,
    ) -> Result<bool, AuthError> {
        let i = &*self.inner;
        let Some(sha) = token::presented(token) else {
            return Ok(false);
        };
        let now = time::micros(at);
        if i.cache.marked(Kind::Unknown, tenant, &sha, now) {
            return Ok(false);
        }
        let allowance = match from {
            Count::Client(_) if i.cache.marked(Kind::Live, tenant, &sha, now) => {
                i.cache.live_skipped();
                None
            }
            Count::Client(client) => Some(
                i.lookups
                    .take(client, Instant::now())
                    .map_err(|retry_after| AuthError::TooManyLookups { retry_after })?,
            ),
            Count::Inside => None,
        };
        // First, so a database error below cannot leave the session served from memory. Only its
        // own key: the route needs no session, so a token nobody holds must not move the generation
        // (docs/decisions.md 7.1 "Principal cache").
        i.cache.drop_token(tenant, &sha);
        let generation = i.cache.generation();
        let found = store::session_by_token(&i.db, &i.names, tenant, &sha, now).await;
        let unknown = matches!(found, Ok(None));
        let ended = match found {
            Ok(Some(session)) => {
                store::end_session(&i.db, &i.names, tenant, session.id, &sha).await
            }
            Ok(None) => Ok(false),
            Err(e) => Err(e),
        };
        match ended {
            // A session ended, or may have: a request that read it meanwhile cannot store it back.
            Ok(true) | Err(_) => i.cache.forget_token(tenant, &sha, now),
            // No live session: remembered for a moment, so a repeat costs nothing.
            Ok(false) if unknown => {
                i.cache.drop_token(tenant, &sha);
                i.cache.put_unknown(tenant, &sha, generation, now);
            }
            // Ended by someone else meanwhile, who forgot it.
            Ok(false) => i.cache.drop_token(tenant, &sha),
        }
        if let Some(allowance) = allowance {
            if unknown {
                allowance.spend();
            } else {
                allowance.give_back(Instant::now());
            }
        }
        ended
    }

    /// The principal record id whose credential holds `login` in the sign-in form, whatever case or
    /// surrounding spaces `login` is given in; `None` when no credential does (the user never had a
    /// password). For operator tools (`zn tenant token`), never a request path: it reads the
    /// credential table as the application role, tenant-scoped, and returns the id only.
    ///
    /// # Errors
    /// `ZN-A510` for a login sign-in refuses, `ZN-A512`.
    pub async fn user_of_login(
        &self,
        tenant: TenantId,
        login: &str,
    ) -> Result<Option<i64>, AuthError> {
        let i = &*self.inner;
        let login = normalize_login(login)?;
        Ok(store::credential_by_login(&i.db, &i.names, tenant, &login)
            .await?
            .map(|c| c.user))
    }

    // ── The breached list (docs/decisions.md 7.9) ──

    /// Verifies the breached list's body for at most `deadline` before the server listens; a
    /// verification still running then goes on in the background (password sets answer `ZN-A622`
    /// until it passes). `Ok(true)` once a verified list answers, or when the check is off;
    /// `Ok(false)` when the deadline passed first.
    ///
    /// # Errors
    /// `ZN-A622` when the file or its body fails its check.
    pub async fn verify_breached(&self, deadline: Duration) -> Result<bool, AuthError> {
        self.inner.breached.verify(deadline).await
    }

    /// The breached list's checks, files and age (rule 20).
    #[must_use]
    pub fn breached_stats(&self) -> BreachedStats {
        self.inner.breached.stats()
    }

    /// Whether the password just verified for a sign-in is in the breached list, looked up in the
    /// sign-in's own slot. A failed lookup answers `false`: it never refuses a sign-in. It logs a
    /// warning when the lookups start failing or fail with another code, and a notice when they
    /// answer again, never once per sign-in (the counters count each).
    pub(crate) async fn breached_at_sign_in(&self, slot: &password::Slot, password: &str) -> bool {
        let sha1 = crate::breached::sha1(password);
        let outcome = self.inner.breached.contains(slot, sha1).await;
        let code = outcome.as_ref().err().map(AuthError::code);
        match (self.inner.sign_in_lookups.changed(code), &outcome) {
            (true, Err(e)) => tracing::warn!(
                code = e.code(),
                error = %e,
                "breached list lookups at sign-in fail: sessions are not marked until they answer"
            ),
            (true, Ok(_)) => tracing::info!("breached list lookups at sign-in answer again"),
            (false, _) => {}
        }
        outcome.unwrap_or(false)
    }

    // ── own and setup passwords | hardening ──

    /// [`Auth::set_password`] for the operator's setup (`zn tenant create`, `zn tenant token
    /// --reset-password`): the credential is marked setup, so its user may set their own password
    /// once through the record route (docs/decisions.md 7.9).
    ///
    /// # Errors
    /// As [`Auth::set_password`].
    pub async fn set_setup_password(
        &self,
        tenant: TenantId,
        user: i64,
        login: &str,
        password: &str,
        by: &SetBy<'_>,
    ) -> Result<(), AuthError> {
        let how = SetHow {
            second_factor: false,
            setter: store::Setter::Setup,
        };
        self.set_as(tenant, user, login, password, by, how)
            .await
            .map(drop)
    }

    /// [`Auth::set_password`] for a user's own credential through the record route: `Ok(false)`, and
    /// nothing changed, unless the user has a credential marked setup; the mark is then cleared. The
    /// credential read every set sends tells it, before the breached list and the hash, and the
    /// update's filter names the mark again: no statement more than any set. A refused own set
    /// writes no audit record; one that lands writes `password.set` (`by.actor` is the user).
    ///
    /// # Errors
    /// As [`Auth::set_password`].
    pub async fn set_own_password(
        &self,
        tenant: TenantId,
        user: i64,
        login: &str,
        password: &str,
        by: &SetBy<'_>,
    ) -> Result<bool, AuthError> {
        let how = SetHow {
            second_factor: false,
            setter: store::Setter::Own,
        };
        self.set_as(tenant, user, login, password, by, how).await
    }

    /// Every password set: a signed-in actor's allowance (`ZN-A504` past it, [`crate::actors`]), the
    /// strength rules with the login and `by.host` as context words, the audit records for either
    /// way the write can go (a refused one sends nothing), the credential
    /// read (an own set that may not land stops here), the breached list, the hash, then the write
    /// for `how.setter` with its record, in the wave that holds the user's record and checks that it
    /// still has the login `stored`.
    async fn set_as(
        &self,
        tenant: TenantId,
        user: i64,
        stored: &str,
        password: &str,
        by: &SetBy<'_>,
        how: SetHow,
    ) -> Result<bool, AuthError> {
        let i = &*self.inner;
        if let Some(why) = mismatch(how.setter, by.actor, user) {
            return Err(AuthError::Audit(AuditError::Body(why.to_owned())));
        }
        // The actor's sets first, before any check, read or hash, whoever the target is.
        if let Some(actor) = by.actor {
            i.actors
                .take(tenant, actor, std::time::Instant::now())
                .map_err(|retry_after| AuthError::TooManySets { retry_after })?;
        }
        let login = normalize_login(stored)?;
        let context = password::Context {
            login: &login,
            host: by.host,
        };
        password::check_new(password, how.second_factor, &context)?;
        let record = |created| {
            Body::password(by.actor, by.via.clone(), by.model, user, created)
                .and_then(|body| audit::append(tenant, &body, i.config.audit_body))
                .map_err(AuthError::Audit)
        };
        let (created, replaced) = (record(true)?, record(false)?);
        let as_read = i.source.shape()?.map(|shape| store::AsRead {
            shape,
            login: stored,
        });
        // Read before the hash, so an own set that may not land is refused without one.
        let cred = store::credential_by_user(&i.db, &i.names, tenant, user).await?;
        if how.setter == store::Setter::Own && !store::own_may_set(cred.as_ref()) {
            return Ok(false);
        }
        let sha1 = crate::breached::sha1(password);
        // The lookup and the hash share one slot of the tenant's share (decisions 7.9).
        let slot = i.hasher.slot_for(tenant).await?;
        if i.breached.contains(&slot, sha1).await? {
            return Err(AuthError::BreachedPassword);
        }
        let hash = i.hasher.hash_in(&slot, password).await?;
        drop(slot);
        let now = time::micros(SystemTime::now());
        let new = store::NewPassword {
            user,
            login: &login,
            hash,
            now,
            setter: how.setter,
            record: as_read.filter(|_| false),
            created,
            replaced,
        };
        let set = store::write_password(&i.db, &i.names, tenant, cred, new).await;
        // As `set_password`: forgotten unless an own set changed nothing.
        if set != Ok(false) {
            i.cache.forget_user(tenant, user, now);
        }
        set
    }

    /// Password sets refused past the actor's allowance since start (rule 20, [`crate::actors`]).
    #[must_use]
    pub fn password_set_stats(&self) -> crate::PasswordSetStats {
        self.inner.actors.stats()
    }
}

/// How a password is set ([`Auth::set_as`]): whether a second factor lowers the minimum, and which
/// kind of set it is (who and through what is [`SetBy`]).
struct SetHow {
    second_factor: bool,
    setter: store::Setter,
}

/// `principal` when it belongs to `tenant` and `user`: `ZN-A514` otherwise.
fn checked(
    principal: Option<Principal>,
    tenant: TenantId,
    user: i64,
) -> Result<Option<Principal>, AuthError> {
    match principal {
        Some(p) if p.tenant != tenant || p.user != user => {
            Err(AuthError::Corrupt("principal of another tenant or user"))
        }
        p => Ok(p),
    }
}

// ── Stopping the list's background check with the service | review of PR #403, S3 ──

impl<S: PrincipalSource> Drop for Inner<S> {
    fn drop(&mut self) {
        self.breached.stop();
    }
}

// ── Logging a state, not each event | review of PR #403, S1 ──

/// The last state a stream of outcomes logged: `None` while they succeed, else the failing code.
#[derive(Debug, Default)]
struct LookupState(std::sync::Mutex<Option<&'static str>>);

impl LookupState {
    /// Records `now` (`None` for a success, else its code); `true` when it differs from the last
    /// state, which the caller then logs.
    fn changed(&self, now: Option<&'static str>) -> bool {
        let mut last = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *last == now {
            false
        } else {
            *last = now;
            true
        }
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

    #[test]
    fn a_lookup_state_logs_each_change_once() {
        let state = LookupState::default();
        assert!(
            !state.changed(None),
            "succeeding from the start logs nothing"
        );
        assert!(state.changed(Some("ZN-A622")), "the first failure");
        assert!(!state.changed(Some("ZN-A622")), "the same failure again");
        assert!(state.changed(Some("ZN-A626")), "another code");
        assert!(!state.changed(Some("ZN-A626")));
        assert!(state.changed(None), "answering again");
        assert!(!state.changed(None));
    }
}

// ── Who sets a password | AUDIT-1 part 2 (docs/decisions.md 7.7 "What writes it") ──

/// Who sets a password and through what, for its audit record, and the host the request came by
/// (a context word of the strength rules; `None` outside a request).
#[derive(Debug, Clone)]
pub struct SetBy<'a> {
    /// The signed-in user who sets it, `None` for an operator's command.
    pub actor: Option<i64>,
    /// `api` for the record API, `cli:<operator>` for a command.
    pub via: Via,
    /// The principal model whose record `user` is, the record's subject `<model>/<user>`.
    pub model: &'a str,
    pub host: Option<&'a str>,
}

// ── the setter matches the actor | hardening ──

/// Why a set of `user`'s password by `actor` may not go as `setter`, before anything is checked or
/// sent: an administrator's set names someone else (their own would skip the setup gate and record
/// `password.set`), and an own set names the user (anyone else's would record `password.reset` for a
/// change the setup gate allowed). The setup's actor is the operator, never a user.
fn mismatch(setter: store::Setter, actor: Option<i64>, user: i64) -> Option<&'static str> {
    match setter {
        store::Setter::Admin if actor == Some(user) => {
            Some("an administrator's set names another user; a user's own goes through the own set")
        }
        store::Setter::Own if actor != Some(user) => Some("an own set is made by the user"),
        store::Setter::Setup if actor.is_some() => Some("the setup is the operator's, no user's"),
        store::Setter::Admin | store::Setter::Own | store::Setter::Setup => None,
    }
}
