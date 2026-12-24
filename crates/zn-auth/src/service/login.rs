//! Sign-in with a login and password.
//!
//! Unknown login, wrong password, locked account and a user whose principal no longer loads all
//! answer `ZN-A501`, and every such answer is held to `failure_floor` after the request started, so
//! neither the answer nor its timing tells them apart. The hash runs outside any transaction; locked
//! attempts are refused before hashing and are not counted (see [`crate::store`] for the locks).
//!
//! A locked attempt still passes the hash pool's admission (a slot of its tenant's share, taken
//! and given back at once), so under a saturated pool it answers `ZN-A505` or `ZN-A532` exactly
//! like an unknown login, and those busy answers are held to `failure_floor` too.
//!
//! A password that verifies is looked up in the breached list in the same slot, and the session is
//! marked `breached` in its own insert (no statement more); a failed lookup leaves the mark off and
//! never refuses the sign-in (docs/decisions.md 7.9 "At sign-in too").
//!
//! Once the login is found, a failure to read or write its failure counts (a database error or
//! timeout, or `ZN-A515` after the compare-and-swap rounds) answers `ZN-A501` like the wrong password
//! it follows, behind the same floor, since only an existing login could reach it: it is logged as a
//! warning with its code and counted in [`SignInStats`], never answered. A database that does not
//! answer at all still answers `ZN-A512` to every sign-in, at the credential read every login makes.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime};

use zn_sql::query::TenantId;

use super::{Auth, SignedIn, normalize_login};
use crate::PrincipalSource;
use crate::error::AuthError;
use crate::prefix::Prefix;
use crate::store::{self, Failure, NewSession};
use crate::time::{self, Micros};
use crate::token::Token;

impl<S: PrincipalSource> Auth<S> {
    /// Signs in with a login and password from `address`.
    ///
    /// # Errors
    /// `ZN-A501` wrong login, password or locked account; `ZN-A504` rate limited; `ZN-A505`,
    /// `ZN-A532` hashing slots busy; `ZN-A512`; `ZN-A513`-`ZN-A516`.
    pub async fn login(
        &self,
        tenant: TenantId,
        login: &str,
        password: &str,
        address: IpAddr,
    ) -> Result<SignedIn, AuthError> {
        self.login_at(tenant, login, password, address, SystemTime::now())
            .await
    }

    /// [`Auth::login`] at a given time (tests, replays).
    ///
    /// # Errors
    /// As [`Auth::login`].
    pub async fn login_at(
        &self,
        tenant: TenantId,
        login: &str,
        password: &str,
        address: IpAddr,
        at: SystemTime,
    ) -> Result<SignedIn, AuthError> {
        let started = Instant::now();
        let result = self
            .attempt(tenant, login, password, address, time::micros(at))
            .await;
        if matches!(
            result,
            Err(AuthError::InvalidCredentials | AuthError::Busy | AuthError::TenantBusy)
        ) {
            let floor = started + self.inner.config.failure_floor;
            tokio::time::sleep_until(tokio::time::Instant::from_std(floor)).await;
        }
        result
    }

    async fn attempt(
        &self,
        tenant: TenantId,
        login: &str,
        password: &str,
        address: IpAddr,
        now: Micros,
    ) -> Result<SignedIn, AuthError> {
        let i = &*self.inner;
        let normalized = normalize_login(login).ok();
        // Invalid logins share the empty key, which no valid login can have.
        i.limiter
            .check(
                tenant,
                normalized.as_deref().unwrap_or(""),
                address,
                Instant::now(),
            )
            .map_err(|retry_after| AuthError::TooManyAttempts { retry_after })?;
        let cred = match &normalized {
            Some(login) => store::credential_by_login(&i.db, &i.names, tenant, login).await?,
            None => None,
        };
        let Some(cred) = cred else {
            // No such login: still spend one hash.
            i.hasher.verify(tenant, password, None).await?;
            return Err(AuthError::InvalidCredentials);
        };
        let prefix = Prefix::of(address).to_string();
        // From here on only an existing login gets an answer: every failure answers `ZN-A501`.
        let network =
            match store::network_failures(&i.db, &i.names, tenant, cred.user, &prefix).await {
                Ok(network) => network,
                Err(e) => {
                    // The lock cannot be told: refused, through the same admission as a hash.
                    self.uncounted(&e);
                    i.hasher.admit(tenant).await?;
                    return Err(AuthError::InvalidCredentials);
                }
            };
        if store::locked(&cred, network.as_ref(), now) {
            // The same admission as a hash, without the work: busy answers stay identical.
            i.hasher.admit(tenant).await?;
            return Err(AuthError::InvalidCredentials);
        }
        let slot = i.hasher.slot_for(tenant).await?;
        let verdict = i
            .hasher
            .verify_in(&slot, password, &cred.password_hash)
            .await?;
        let breached = verdict.matches && self.breached_at_sign_in(&slot, password).await;
        drop(slot);
        if !verdict.matches {
            let failure = Failure {
                tenant,
                prefix: &prefix,
                now,
                throttle: self.throttle(),
            };
            let tries = self.cas_tries();
            if let Err(e) = store::record_failure(&i.db, &i.names, &cred, failure, tries).await {
                self.uncounted(&e);
            }
            return Err(AuthError::InvalidCredentials);
        }
        // An inactive or deleted user gets the same answer, and nothing is cleared for it.
        if self.principal(tenant, cred.user).await?.is_none() {
            return Err(AuthError::InvalidCredentials);
        }
        let rehash = if verdict.rehash {
            Some(i.hasher.hash(tenant, password).await?)
        } else {
            None
        };
        let token = Token::generate()?;
        let new = NewSession {
            token_sha256: &token.sha256,
            network: network.as_ref(),
            prefix: &prefix,
            now,
            expires_at: self.expiry(now, now),
            rehash,
            breached,
        };
        store::start_session(&i.db, &i.names, tenant, &cred, new).await?;
        // Committed: no refusal of this token read before now may be stored after it.
        i.cache.issued(tenant, &token.sha256, cred.user, now);
        Ok(SignedIn {
            token: token.value,
            user: cred.user,
            max_age: i.config.session_absolute,
        })
    }
}

// ── failure counts that could not be written answer like a wrong password ──

/// Failed sign-ins answered `ZN-A501` whose failure count could not be read or written, by reason
/// (rule 20: an operator sees them, a caller never does).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignInStats {
    /// `ZN-A515`: the compare-and-swap rounds ran out under concurrent failures.
    pub uncounted_contention: u64,
    /// `ZN-A512`, a statement timeout included: the database refused or did not answer.
    pub uncounted_database: u64,
}

/// The counters behind [`SignInStats`].
#[derive(Debug, Default)]
pub(crate) struct Uncounted {
    contention: AtomicU64,
    database: AtomicU64,
}

impl<S: PrincipalSource> Auth<S> {
    /// Failed sign-ins whose failure count could not be written (rule 20).
    #[must_use]
    pub fn sign_in_stats(&self) -> SignInStats {
        let u = &self.inner.uncounted;
        SignInStats {
            uncounted_contention: u.contention.load(Ordering::Relaxed),
            uncounted_database: u.database.load(Ordering::Relaxed),
        }
    }

    /// Logs and counts a failure count that could not be read or written: its code only, never the
    /// login or the error's text, and the caller answers `ZN-A501`.
    fn uncounted(&self, e: &AuthError) {
        let u = &self.inner.uncounted;
        let counter = if matches!(e, AuthError::Contention) {
            &u.contention
        } else {
            &u.database
        };
        counter.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            code = e.code(),
            "a failed sign-in was not counted; answered as a wrong password"
        );
    }

    /// Compare-and-swap rounds of a failure count.
    #[cfg(not(test))]
    #[allow(clippy::unused_self, reason = "the same call as the test build's")]
    fn cas_tries(&self) -> usize {
        store::CAS_TRIES
    }

    /// Compare-and-swap rounds of a failure count: a test sets 0 to force `ZN-A515`.
    #[cfg(test)]
    fn cas_tries(&self) -> usize {
        self.inner.cas_tries.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use std::time::Duration;

    use zn_sql::{Db, DbError};

    use super::*;
    use crate::test_db::{T1, database};
    use crate::{AuthConfig, Principal};

    const LOGIN: &str = "ada@example.org";
    const PHRASE: &str = "maple orbit lantern seven";
    const ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));

    /// Every user exists, in company 1.
    struct Everyone;

    impl PrincipalSource for Everyone {
        type Grants = ();

        fn grants(&self, _: &Principal) -> Self::Grants {}

        fn load(
            &self,
            _db: &Db,
            tenant: TenantId,
            user: i64,
        ) -> impl Future<Output = Result<Option<Principal>, DbError>> + Send {
            std::future::ready(Ok(Some(Principal {
                tenant,
                user,
                roles: vec![],
                company: 1,
                companies: vec![1],
                tz: crate::UTC.to_owned(),
            })))
        }
    }

    /// The answer of a sign-in and whether it took at least `floor`.
    async fn timed(
        a: &Auth<Everyone>,
        tenant: TenantId,
        login: &str,
        floor: Duration,
    ) -> (Result<i64, AuthError>, bool) {
        let started = Instant::now();
        let r = a.login(tenant, login, PHRASE, ADDRESS).await;
        (r.map(|s| s.user), started.elapsed() >= floor)
    }

    #[tokio::test]
    async fn busy_answers_hold_the_floor_and_a_locked_account_answers_like_an_unknown_one()
    -> crate::test_db::Result {
        let t = database().await?;
        let floor = Duration::from_millis(150);
        let a = Auth::new(
            t.db().clone(),
            Everyone,
            AuthConfig {
                hash_concurrency: 2,
                hash_per_tenant: 1,
                hash_wait: Duration::from_millis(5),
                failure_floor: floor,
                lockout_threshold: 2,
                breached: crate::BreachedFile::Off,
                ..AuthConfig::default()
            },
        )?;
        a.set_password(T1, 7, LOGIN, PHRASE, false, &crate::test_db::by())
            .await?;
        // The happy path first: a free pool signs in.
        assert_eq!(timed(&a, T1, LOGIN, Duration::ZERO).await.0, Ok(7));
        // Two wrong passwords from this network lock the login here.
        for _ in 0..2 {
            let r = a
                .login(T1, LOGIN, "not the right passphrase", ADDRESS)
                .await;
            assert_eq!(r.err(), Some(AuthError::InvalidCredentials));
        }
        assert_eq!(
            timed(&a, T1, LOGIN, floor).await,
            (Err(AuthError::InvalidCredentials), true),
            "locked, with a free pool: one answer"
        );
        // Tenant 1 at its share: the locked login and an unknown one answer alike, after the floor.
        let held = a.inner.hasher.hold(T1, 1);
        assert!(held.is_some());
        for login in [LOGIN, "nobody@example.org"] {
            assert_eq!(
                timed(&a, T1, login, floor).await,
                (Err(AuthError::TenantBusy), true),
                "{login}"
            );
        }
        // Every slot busy (tenants 1 and 2 hold one each): tenant 3 gets A505, after the floor.
        let other = a.inner.hasher.hold(TenantId(2), 1);
        assert!(other.is_some());
        let t3 = TenantId(3);
        for login in [LOGIN, "nobody@example.org"] {
            assert_eq!(
                timed(&a, t3, login, floor).await,
                (Err(AuthError::Busy), true),
                "{login}"
            );
        }
        // Every slot busy by other tenants (2 and 3), tenant 1 under its share: its locked login and
        // an unknown one both answer A505, after the floor.
        drop(held);
        let third = a.inner.hasher.hold(t3, 1);
        assert!(third.is_some());
        for login in [LOGIN, "nobody@example.org"] {
            assert_eq!(
                timed(&a, T1, login, floor).await,
                (Err(AuthError::Busy), true),
                "{login}"
            );
        }
        drop((other, third));
        assert_eq!(a.hash_stats().in_use, 0);
        Ok(())
    }

    /// Only stops a hung test; nothing is bounded by it.
    const HUNG: Duration = Duration::from_mins(1);

    /// Waits until `ready` holds, or panics after [`HUNG`].
    async fn until(mut ready: impl FnMut() -> bool) {
        let started = Instant::now();
        while !ready() {
            assert!(started.elapsed() < HUNG, "the condition never held");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn waiters_of_a_tenant_at_its_share_never_hold_up_another_tenants_sign_in()
    -> crate::test_db::Result {
        // Admission, not time (decisions 12): tenant 1 holds its whole share and has three sign-ins
        // queued behind it; tenant 2 signs in while all three still wait, and the pool never ran
        // out. Released, tenant 1's waiters are served and answer A501.
        let t = database().await?;
        let a = Arc::new(Auth::new(
            t.db().clone(),
            Everyone,
            AuthConfig {
                hash_concurrency: 4,
                hash_per_tenant: 2,
                hash_wait: Duration::from_secs(5),
                failure_floor: Duration::from_millis(1),
                breached: crate::BreachedFile::Off,
                ..AuthConfig::default()
            },
        )?);
        let t2 = TenantId(2);
        a.set_password(t2, 7, LOGIN, PHRASE, false, &crate::test_db::by())
            .await?;
        let held = a.inner.hasher.hold(T1, 2);
        assert!(held.is_some());
        let waiting: Vec<_> = (0..3)
            .map(|_| {
                let a = Arc::clone(&a);
                tokio::spawn(async move {
                    a.login(T1, "nobody@example.org", PHRASE, ADDRESS)
                        .await
                        .map(|s| s.user)
                })
            })
            .collect();
        until(|| a.hash_stats().waiters == 3).await;
        assert_eq!(timed(&a, t2, LOGIN, Duration::ZERO).await.0, Ok(7));
        let stats = a.hash_stats();
        assert_eq!(
            (stats.waiters, stats.busy_total, stats.busy_key),
            (3, 0, 0),
            "tenant 1's three still wait, nobody was refused: {stats:?}"
        );
        drop(held);
        for w in waiting {
            assert_eq!(w.await?, Err(AuthError::InvalidCredentials));
        }
        let stats = a.hash_stats();
        assert_eq!((stats.in_use, stats.waiters), (0, 0), "{stats:?}");
        Ok(())
    }

    /// The whole HTTP answer to `e`: status, headers and body.
    async fn answer(e: &AuthError) -> (u16, Vec<(String, String)>, Vec<u8>) {
        let response = crate::http::error_response(e);
        let status = response.status().as_u16();
        let mut headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        headers.sort();
        let body = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .map(|b| b.to_vec())
            .unwrap_or_default();
        (status, headers, body)
    }

    #[tokio::test]
    async fn a_failure_count_that_cannot_be_written_answers_like_an_unknown_login()
    -> crate::test_db::Result {
        let t = database().await?;
        let floor = Duration::from_millis(100);
        let a = Auth::new(
            t.db().clone(),
            Everyone,
            AuthConfig {
                failure_floor: floor,
                breached: crate::BreachedFile::Off,
                ..AuthConfig::default()
            },
        )?;
        a.set_password(T1, 7, LOGIN, PHRASE, false, &crate::test_db::by())
            .await?;
        let wrong = "not the right passphrase";
        let attempt = |login: &'static str, password: &'static str| {
            let a = &a;
            async move {
                let started = Instant::now();
                let r = a.login(T1, login, password, ADDRESS).await;
                (r.map(|s| s.user), started.elapsed() >= floor)
            }
        };
        let unknown = attempt("nobody@example.org", wrong).await;
        assert_eq!(unknown, (Err(AuthError::InvalidCredentials), true));
        let expected = answer(&AuthError::InvalidCredentials).await;
        assert_eq!(expected.0, 401);
        // The happy path first: the failure count is written and nothing is uncounted.
        assert_eq!(attempt(LOGIN, wrong).await, unknown);
        assert_eq!(a.sign_in_stats(), SignInStats::default());

        // Contention: the compare-and-swap rounds run out (none allowed), `ZN-A515` inside.
        a.inner.cas_tries.store(0, Ordering::Relaxed);
        let contended = attempt(LOGIN, wrong).await;
        assert_eq!(contended, unknown, "the answer and its floor");
        assert_eq!(a.sign_in_stats().uncounted_contention, 1);
        a.inner.cas_tries.store(store::CAS_TRIES, Ordering::Relaxed);

        // The count's write refused by the database, `ZN-A512` inside.
        t.as_owner("REVOKE INSERT, UPDATE ON zn_login_failure FROM zn_app")
            .await?;
        t.as_owner("DELETE FROM zn_login_failure").await?;
        assert_eq!(attempt(LOGIN, wrong).await, unknown);
        assert_eq!(
            a.sign_in_stats(),
            SignInStats {
                uncounted_contention: 1,
                uncounted_database: 1
            }
        );

        // The count's read refused before the hash: refused, never signed in, the same answer.
        t.as_owner("REVOKE SELECT ON zn_login_failure FROM zn_app")
            .await?;
        assert_eq!(attempt(LOGIN, wrong).await, unknown);
        assert_eq!(attempt(LOGIN, PHRASE).await, unknown, "fails closed");
        assert_eq!(a.sign_in_stats().uncounted_database, 3);
        // Whatever happened inside, the caller got the unknown login's answer, byte for byte.
        for e in [
            AuthError::Contention,
            AuthError::Database(DbError::Connect("x".to_owned())),
        ] {
            assert_ne!(
                answer(&e).await,
                expected,
                "{e:?} would have told them apart"
            );
        }
        assert_eq!(answer(&AuthError::InvalidCredentials).await, expected);

        // Rights back: the right password signs in again.
        t.as_owner("GRANT SELECT, INSERT, UPDATE ON zn_login_failure TO zn_app")
            .await?;
        assert_eq!(attempt(LOGIN, PHRASE).await.0, Ok(7));
        Ok(())
    }
}
