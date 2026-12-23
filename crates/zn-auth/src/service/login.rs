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

use std::net::IpAddr;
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
        let network = store::network_failures(&i.db, &i.names, tenant, cred.user, &prefix).await?;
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
            store::record_failure(&i.db, &i.names, &cred, failure).await?;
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
}
