//! Sign-in with a login and password.
//!
//! Unknown login, wrong password, locked account and a user whose principal no longer loads all
//! answer `ZN-A501`, and every such answer is held to `failure_floor` after the request started, so
//! neither the answer nor its timing tells them apart. The hash runs outside any transaction; locked
//! attempts are refused before hashing and are not counted (see [`crate::store`] for the locks).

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
    /// `ZN-A501` wrong login, password or locked account; `ZN-A504` rate limited; `ZN-A505`;
    /// `ZN-A512`; `ZN-A513`-`ZN-A516`.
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
        if matches!(result, Err(AuthError::InvalidCredentials)) {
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
            i.hasher.verify(password, None).await?;
            return Err(AuthError::InvalidCredentials);
        };
        let prefix = Prefix::of(address).to_string();
        let network = store::network_failures(&i.db, &i.names, tenant, cred.user, &prefix).await?;
        if store::locked(&cred, network.as_ref(), now) {
            return Err(AuthError::InvalidCredentials);
        }
        let verdict = i.hasher.verify(password, Some(&cred.password_hash)).await?;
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
            Some(i.hasher.hash(password).await?)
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
        };
        store::start_session(&i.db, &i.names, tenant, &cred, new).await?;
        Ok(SignedIn {
            token: token.value,
            user: cred.user,
            max_age: i.config.session_absolute,
        })
    }
}
