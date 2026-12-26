//! Sign-in, sessions and credentials against Postgres 18, as `zn_app`. Lockout is in `lockout.rs`.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use common::{
    ADDRESS, Fixture, INACTIVE, MISROUTED, PASSWORD, Result, T1, T2, auth, config, database,
    failed_count,
};
use tokio::sync::Notify;
use zn_auth::{
    Auth, AuthConfig, AuthError, LoginRule, PasswordRule, Principal, PrincipalSource, Rate,
};
use zn_sql::admin::Admin;
use zn_sql::query::{TenantId, Value};
use zn_sql::{Db, DbError};

const LOGIN: &str = "ada@example.org";

#[tokio::test]
async fn sign_in_authenticate_and_sign_out() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, "  Ada@Example.ORG ", PASSWORD, false, &common::by())
        .await?;
    let signed = a.login(T1, "ADA@example.org", PASSWORD, ADDRESS).await?;
    assert_eq!(signed.user, 7);
    assert_eq!(signed.max_age, a.config().session_absolute);
    let p = a.authenticate(T1, &signed.token).await?;
    assert_eq!(
        (p.tenant, p.user, p.roles.as_slice()),
        (T1, 7, ["contacts:user".to_owned()].as_slice())
    );
    // A second sign-in is a second, independent session.
    let other = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    assert_ne!(other.token, signed.token);
    assert!(a.logout(T1, &signed.token).await?);
    assert_eq!(
        a.authenticate(T1, &signed.token).await,
        Err(AuthError::NotSignedIn)
    );
    assert!(!a.logout(T1, &signed.token).await?, "already ended");
    assert!(!a.logout(T1, "garbage").await?);
    assert_eq!(
        a.authenticate(T1, &other.token).await.map(|p| p.user),
        Ok(7)
    );
    assert_eq!(
        a.authenticate(T1, "garbage").await,
        Err(AuthError::NotSignedIn)
    );
    Ok(())
}

#[tokio::test]
async fn wrong_password_unknown_and_invalid_logins_get_one_answer() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let wrong = a
        .login(T1, LOGIN, "not the right passphrase", ADDRESS)
        .await;
    let unknown = a.login(T1, "nobody@example.org", PASSWORD, ADDRESS).await;
    let invalid = a.login(T1, "   ", PASSWORD, ADDRESS).await;
    let too_long = a.login(T1, LOGIN, &"x".repeat(300), ADDRESS).await;
    for r in [&wrong, &unknown, &invalid, &too_long] {
        assert_eq!(r.as_ref().err(), Some(&AuthError::InvalidCredentials));
    }
    assert_eq!(failed_count(t.db(), T1, LOGIN).await?, 2);
    // A success clears the count.
    a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    assert_eq!(failed_count(t.db(), T1, LOGIN).await?, 0);
    Ok(())
}

#[tokio::test]
async fn every_refusal_takes_at_least_the_floor() -> Result {
    let t = database().await?;
    let floor = Duration::from_millis(300);
    let a = auth(
        &t,
        AuthConfig {
            failure_floor: floor,
            ..config()
        },
    )?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    for (login, password) in [
        ("nobody@example.org", PASSWORD),
        (LOGIN, "not the right passphrase"),
        ("", PASSWORD),
    ] {
        let started = Instant::now();
        let r = a.login(T1, login, password, ADDRESS).await;
        assert_eq!(r.err(), Some(AuthError::InvalidCredentials));
        assert!(
            started.elapsed() >= floor,
            "{login:?}: {:?}",
            started.elapsed()
        );
    }
    Ok(())
}

#[tokio::test]
async fn sessions_slide_with_activity_until_the_absolute_limit() -> Result {
    let t = database().await?;
    let hour = Duration::from_hours(1);
    let a = auth(
        &t,
        AuthConfig {
            session_idle: hour,
            session_absolute: 3 * hour,
            ..config()
        },
    )?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let t0 = SystemTime::now();
    let idle = a.login_at(T1, LOGIN, PASSWORD, ADDRESS, t0).await?;
    let active = a.login_at(T1, LOGIN, PASSWORD, ADDRESS, t0).await?;
    // Unused for longer than the idle limit: gone.
    let r = a
        .authenticate_at(T1, &idle.token, t0 + hour + Duration::from_secs(1))
        .await;
    assert_eq!(r, Err(AuthError::NotSignedIn));
    // Used every 50 minutes: lives on past the first hour...
    for step in 1..=3 {
        let at = t0 + step * Duration::from_mins(50);
        let user = a
            .authenticate_at(T1, &active.token, at)
            .await
            .map(|p| p.user);
        assert_eq!(user, Ok(7), "step {step}");
    }
    // ...but never past the absolute limit.
    let r = a
        .authenticate_at(T1, &active.token, t0 + 3 * hour + Duration::from_secs(1))
        .await;
    assert_eq!(r, Err(AuthError::NotSignedIn));
    Ok(())
}

#[tokio::test]
async fn a_password_change_or_revocation_ends_every_session() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let first = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let new_password = "quiet harbour eleven owls";
    a.set_password(
        T1,
        7,
        "ada.new@example.org",
        new_password,
        false,
        &common::by(),
    )
    .await?;
    assert_eq!(
        a.authenticate(T1, &first.token).await,
        Err(AuthError::NotSignedIn)
    );
    // The login changed with it.
    let r = a.login(T1, LOGIN, new_password, ADDRESS).await;
    assert_eq!(r.err(), Some(AuthError::InvalidCredentials));
    let second = a
        .login(T1, "ada.new@example.org", new_password, ADDRESS)
        .await?;
    assert!(a.revoke_sessions(T1, 7, &common::by()).await?);
    assert_eq!(
        a.authenticate(T1, &second.token).await,
        Err(AuthError::NotSignedIn)
    );
    assert!(
        !a.revoke_sessions(T1, 8, &common::by()).await?,
        "no credential"
    );
    Ok(())
}

#[tokio::test]
async fn a_recreated_credential_never_revives_old_sessions() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let old = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner.script("DELETE FROM zn_credential").await?;
    common::expect(
        &owner,
        "cascade",
        "SELECT count(*)::text FROM zn_session",
        "0",
    )
    .await?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    assert_eq!(
        a.authenticate(T1, &old.token).await,
        Err(AuthError::NotSignedIn)
    );
    let epoch = common::credential_value(t.db(), T1, LOGIN, "auth_epoch").await?;
    assert!(
        matches!(epoch, Some(Value::Int(e)) if e > 1_700_000_000_000_000),
        "{epoch:?}"
    );
    Ok(())
}

#[tokio::test]
async fn new_credentials_are_checked() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let taken = a
        .set_password(T1, 8, LOGIN, PASSWORD, false, &common::by())
        .await;
    assert_eq!(taken, Err(AuthError::LoginTaken), "insert path");
    let short = a
        .set_password(T1, 8, "b@example.org", "short phrase", false, &common::by())
        .await;
    assert_eq!(
        short,
        Err(AuthError::WeakPassword(PasswordRule::TooShort { min: 15 }))
    );
    // Eight characters are enough with a second factor.
    a.set_password(T1, 8, "b@example.org", "8 chars!", true, &common::by())
        .await?;
    // Renaming user 8 onto user 7's login goes through the update path.
    let taken = a
        .set_password(T1, 8, LOGIN, PASSWORD, false, &common::by())
        .await;
    assert_eq!(taken, Err(AuthError::LoginTaken), "update path");
    let bad = a
        .set_password(T1, 8, "a\tb", PASSWORD, false, &common::by())
        .await;
    assert_eq!(bad, Err(AuthError::InvalidLogin(LoginRule::Control)));
    Ok(())
}

#[tokio::test]
async fn sign_in_needs_a_principal() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    // An inactive user gets the generic refusal, and its counters are left alone.
    a.set_password(
        T1,
        INACTIVE,
        "inactive@example.org",
        PASSWORD,
        false,
        &common::by(),
    )
    .await?;
    let r = a.login(T1, "inactive@example.org", PASSWORD, ADDRESS).await;
    assert_eq!(r.err(), Some(AuthError::InvalidCredentials));
    assert_eq!(failed_count(t.db(), T1, "inactive@example.org").await?, 0);
    // A principal source answering for another tenant is a fault, never a sign-in.
    let misrouted = "misrouted@example.org";
    a.set_password(T1, MISROUTED, misrouted, PASSWORD, false, &common::by())
        .await?;
    let r = a.login(T1, misrouted, PASSWORD, ADDRESS).await;
    assert!(matches!(r, Err(AuthError::Corrupt(_))), "{r:?}");
    Ok(())
}

#[tokio::test]
async fn weaker_hashes_are_replaced_at_sign_in() -> Result {
    let t = database().await?;
    let old = auth(&t, config())?;
    old.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let mut stronger = config();
    stronger.hash.iterations = 3;
    let new = auth(&t, stronger)?;
    new.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let stored = common::credential_value(t.db(), T1, LOGIN, "password_hash").await?;
    let Some(Value::Text(stored)) = stored else {
        return Err("no hash".into());
    };
    assert!(stored.contains("t=3"), "{stored}");
    // The old hasher still verifies it: stronger than its own parameters is fine.
    old.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    Ok(())
}

#[tokio::test]
async fn the_rate_limit_refuses_before_hashing() -> Result {
    let t = database().await?;
    let per_login = Rate {
        burst: 2,
        per: Duration::from_mins(10),
    };
    let a = auth(
        &t,
        AuthConfig {
            per_login,
            ..config()
        },
    )?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    // The limiter reads the real clock, so the wait is bounded by the time the logins took (each one
    // hashes), not by a fixed margin: one token comes back every `per / burst`, and the bucket was
    // full no earlier than `started`.
    let refill = per_login.per / per_login.burst;
    let started = Instant::now();
    a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let r = a.login(T1, LOGIN, PASSWORD, ADDRESS).await;
    let earliest = refill.saturating_sub(started.elapsed());
    let Err(AuthError::TooManyAttempts { retry_after }) = r else {
        panic!("the third sign-in must be refused: {r:?}");
    };
    assert!(
        (earliest..=refill).contains(&retry_after),
        "{retry_after:?} not in {earliest:?}..={refill:?}"
    );
    // Another network, or another tenant's login of the same name, is another bucket.
    a.login(T1, LOGIN, PASSWORD, common::ELSEWHERE).await?;
    a.set_password(T2, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    a.login(T2, LOGIN, PASSWORD, ADDRESS).await?;
    Ok(())
}

#[tokio::test]
async fn tenants_never_see_each_other() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    // The same login in another tenant belongs to another user.
    a.set_password(
        T2,
        7,
        LOGIN,
        "another tenant's passphrase",
        false,
        &common::by(),
    )
    .await?;
    let s1 = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    assert_eq!(
        a.authenticate(T2, &s1.token).await,
        Err(AuthError::NotSignedIn)
    );
    assert!(!a.logout(T2, &s1.token).await?);
    assert_eq!(
        a.authenticate(T1, &s1.token).await.map(|p| p.tenant),
        Ok(T1)
    );
    let r = a.login(T2, LOGIN, PASSWORD, ADDRESS).await;
    assert_eq!(r.err(), Some(AuthError::InvalidCredentials));
    assert!(!a.revoke_sessions(T2, 8, &common::by()).await?);
    Ok(())
}

#[tokio::test]
async fn the_epoch_check_never_crosses_tenants() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    // The same user id with the same epoch in both tenants.
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    a.set_password(T2, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script("UPDATE zn_credential SET auth_epoch = 42")
        .await?;
    let s1 = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let s2 = a.login(T2, LOGIN, PASSWORD, ADDRESS).await?;
    // Revoking in T1 ends T1's session; T2's credential (user 7, epoch 42) must not keep it alive.
    assert!(a.revoke_sessions(T1, 7, &common::by()).await?);
    assert_eq!(
        a.authenticate(T1, &s1.token).await,
        Err(AuthError::NotSignedIn)
    );
    assert_eq!(
        a.authenticate(T2, &s2.token).await.map(|p| p.tenant),
        Ok(T2)
    );
    Ok(())
}

/// A session served from memory ends at once in this process when its user's password is set or
/// their sessions are revoked, and a flood of unknown tokens leaves the cache serving everyone else.
#[tokio::test]
async fn a_cached_session_ends_with_its_credential_and_survives_unknown_tokens() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let first = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    // Cached by the first request; the second costs nothing.
    a.authenticate(T1, &first.token).await?;
    let (hit, sent) = zn_testkit::measure(a.authenticate(T1, &first.token)).await;
    assert_eq!((hit.map(|p| p.user), sent.statements), (Ok(7), 0));
    // Many well-formed tokens nobody holds: each is refused, the cached session still costs nothing.
    for n in 0..50 {
        let unknown = format!("{n:0>width$}", width = first.token.len());
        assert_eq!(
            a.authenticate(T1, &unknown).await,
            Err(AuthError::NotSignedIn)
        );
    }
    let (hit, sent) = zn_testkit::measure(a.authenticate(T1, &first.token)).await;
    assert_eq!((hit.map(|p| p.user), sent.statements), (Ok(7), 0));
    // A new password ends the cached session at once.
    a.set_password(
        T1,
        7,
        LOGIN,
        "another-fixture-passphrase",
        false,
        &common::by(),
    )
    .await?;
    assert_eq!(
        a.authenticate(T1, &first.token).await,
        Err(AuthError::NotSignedIn)
    );
    // So does revoking the user's sessions.
    let second = a
        .login(T1, LOGIN, "another-fixture-passphrase", ADDRESS)
        .await?;
    a.authenticate(T1, &second.token).await?;
    assert!(a.revoke_sessions(T1, 7, &common::by()).await?);
    assert_eq!(
        a.authenticate(T1, &second.token).await,
        Err(AuthError::NotSignedIn)
    );
    Ok(())
}

/// The fixture's principals, except that the first load after [`Gated::arm`] says it has started and
/// then waits to be released.
#[derive(Clone, Default)]
struct Gated {
    armed: Arc<AtomicBool>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Gated {
    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }
}

impl PrincipalSource for Gated {
    type Grants = ();

    fn grants(&self, _: &Principal) -> Self::Grants {}

    fn load(
        &self,
        db: &Db,
        tenant: TenantId,
        user: i64,
    ) -> impl Future<Output = std::result::Result<Option<Principal>, DbError>> + Send {
        let gate = self
            .armed
            .swap(false, Ordering::SeqCst)
            .then(|| self.clone());
        let loaded = Fixture.load(db, tenant, user);
        async move {
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
            loaded.await
        }
    }
}

/// Made-up tokens presented or signed out while a read of a real session is in flight cannot stop
/// that read from being cached: neither a refused token nor a logout that ended nothing moves the
/// generation (docs/decisions.md 7.1 "Principal cache").
#[tokio::test]
async fn unknown_tokens_and_their_logouts_never_stop_a_read_in_flight_from_being_cached() -> Result
{
    let t = database().await?;
    let gate = Gated::default();
    let a = Auth::new(t.db().clone(), gate.clone(), config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let held = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    // One authenticate of the real session, held inside its principal read.
    gate.arm();
    let reader = tokio::spawn({
        let a = a.clone();
        let token = held.token.clone();
        async move { a.authenticate(T1, &token).await.map(|p| p.user) }
    });
    gate.entered.notified().await;
    // Meanwhile, well-formed tokens nobody holds: presented, then signed out.
    for n in 0..50 {
        let unknown = format!("{n:0>width$}", width = held.token.len());
        assert_eq!(
            a.authenticate(T1, &unknown).await,
            Err(AuthError::NotSignedIn)
        );
    }
    for n in 50..100 {
        let unknown = format!("{n:0>width$}", width = held.token.len());
        assert!(!a.logout(T1, &unknown).await?);
    }
    gate.release.notify_one();
    assert_eq!(reader.await?, Ok(7));
    // The held read was stored: the next request of that session sends nothing.
    let (hit, sent) = zn_testkit::measure(a.authenticate(T1, &held.token)).await;
    assert_eq!((hit.map(|p| p.user), sent.statements), (Ok(7), 0));
    Ok(())
}

/// A session is written once `touch_percent` of its idle window has passed, never per request
/// (audit 4.8, owner question 20): an authenticated read inside that window sends one read and no
/// write, even with the cache off; past it one touch moves the expiry; with the cache on, a read
/// inside the window sends nothing at all.
#[tokio::test]
async fn a_read_inside_the_touch_window_writes_nothing() -> Result {
    let t = database().await?;
    let idle = Duration::from_hours(8);
    let uncached = auth(
        &t,
        AuthConfig {
            session_idle: idle,
            touch_percent: 10,
            principal_cache_ttl: Duration::ZERO,
            ..config()
        },
    )?;
    assert_eq!(uncached.config().touch_every(), Duration::from_mins(48));
    uncached
        .set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let t0 = SystemTime::now();
    let s = uncached.login_at(T1, LOGIN, PASSWORD, ADDRESS, t0).await?;
    let read = |at| zn_testkit::measure(uncached.authenticate_at(T1, &s.token, at));
    // Inside the window, at its last microsecond: only the session read.
    for at in [
        Duration::from_mins(1),
        Duration::from_mins(48) - Duration::from_micros(1),
    ] {
        let (who, sent) = read(t0 + at).await;
        assert_eq!((who.map(|p| p.user), sent.statements), (Ok(7), 1), "{at:?}");
    }
    // At the window's end: the read and a touch.
    let (who, touched) = read(t0 + Duration::from_mins(48)).await;
    assert_eq!(who.map(|p| p.user), Ok(7));
    // The read, then the touch in one round trip (`BEGIN`, the tenant, the update, `COMMIT`).
    assert_eq!(
        (touched.statements, touched.round_trips),
        (5, 2),
        "{touched}"
    );
    // The touch moved the expiry: alive past the first idle window.
    let late = t0 + idle + Duration::from_mins(30);
    assert_eq!(
        uncached
            .authenticate_at(T1, &s.token, late)
            .await
            .map(|p| p.user),
        Ok(7)
    );
    // With the cache on, a read inside the window is answered from memory.
    let cached = auth(&t, config())?;
    let s = cached.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    cached.authenticate(T1, &s.token).await?;
    let (who, sent) = zn_testkit::measure(cached.authenticate(T1, &s.token)).await;
    assert_eq!((who.map(|p| p.user), sent.statements), (Ok(7), 0));
    let stats = cached.cache_stats();
    assert!(
        stats.hits >= 1 && stats.stored >= 1 && stats.entries == 1,
        "{stats:?}"
    );
    Ok(())
}

/// A tenant whose principals are forgotten in a loop (admins editing users) never empties another
/// tenant's cached sessions (audit2 C1).
#[tokio::test]
async fn forgetting_one_tenants_principals_leaves_another_tenants_cached() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T2, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let s = a.login(T2, LOGIN, PASSWORD, ADDRESS).await?;
    a.authenticate(T2, &s.token).await?;
    for _ in 0..100 {
        a.forget_principals(T1);
    }
    let (who, sent) = zn_testkit::measure(a.authenticate(T2, &s.token)).await;
    assert_eq!((who.map(|p| p.user), sent.statements), (Ok(7), 0));
    // Forgetting its own tenant drops it.
    a.forget_principals(T2);
    let (who, sent) = zn_testkit::measure(a.authenticate(T2, &s.token)).await;
    assert_eq!(who.map(|p| p.user), Ok(7));
    assert!(sent.statements > 0, "read again");
    Ok(())
}

// ── One refresh per token, touches that keep the principal (SV-2) ──

/// Only stops a hung test; nothing is bounded by it.
const HUNG: Duration = Duration::from_mins(1);

/// Concurrent requests of one token share one refresh: while the first one's read is held, every
/// other request of the token joins it, and all get its answer.
#[tokio::test]
async fn concurrent_requests_of_one_token_share_one_refresh() -> Result {
    const N: u64 = 16;
    let t = database().await?;
    let gate = Gated::default();
    let a = Auth::new(t.db().clone(), gate.clone(), config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let s = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let before = a.cache_stats();
    gate.arm();
    let tasks: Vec<_> = (0..N)
        .map(|_| {
            let a = a.clone();
            let token = s.token.clone();
            tokio::spawn(async move { a.authenticate(T1, &token).await.map(|p| p.user) })
        })
        .collect();
    tokio::time::timeout(HUNG, gate.entered.notified()).await?;
    // Every request has missed, and so joined the flight, before the read goes on.
    tokio::time::timeout(HUNG, async {
        while a.cache_stats().misses - before.misses < N {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    gate.release.notify_one();
    for task in tasks {
        assert_eq!(task.await?, Ok(7));
    }
    let after = a.cache_stats();
    assert_eq!(
        (
            after.refreshes - before.refreshes,
            after.shared - before.shared
        ),
        (1, N - 1)
    );
    // Concurrent first requests on one task send what one sends: the session read, once.
    let s = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let one = || Box::pin(a.authenticate(T1, &s.token));
    let (answers, sent) = zn_testkit::measure(Box::pin(async {
        let (first, second, third, fourth) = tokio::join!(one(), one(), one(), one());
        [first, second, third, fourth]
    }))
    .await;
    for answer in answers {
        assert_eq!(answer.map(|p| p.user), Ok(7));
    }
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    Ok(())
}

/// A refresh whose requests all went away leaves nothing behind: the next request of the token
/// runs its own and is answered.
#[tokio::test]
async fn a_refresh_nobody_waits_for_leaves_nothing_behind() -> Result {
    let t = database().await?;
    let gate = Gated::default();
    let a = Auth::new(t.db().clone(), gate.clone(), config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let s = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    gate.arm();
    let held = tokio::spawn({
        let a = a.clone();
        let token = s.token.clone();
        async move { a.authenticate(T1, &token).await.map(|p| p.user) }
    });
    tokio::time::timeout(HUNG, gate.entered.notified()).await?;
    held.abort();
    assert!(held.await.is_err_and(|e| e.is_cancelled()));
    let (who, sent) = zn_testkit::measure(a.authenticate(T1, &s.token)).await;
    assert_eq!((who.map(|p| p.user), sent.statements), (Ok(7), 1));
    let stats = a.cache_stats();
    assert_eq!((stats.refreshes, stats.shared), (2, 0), "{stats:?}");
    Ok(())
}

/// The settings of the touch tests: touches due every 48 minutes, entries served for a minute.
fn touching() -> AuthConfig {
    AuthConfig {
        session_idle: Duration::from_hours(8),
        touch_percent: 10,
        principal_cache_ttl: Duration::from_mins(1),
        ..config()
    }
}

/// A cached session due a touch sends the touch alone, in one round trip, and keeps the cached
/// principal; the touch never lengthens how long that principal is served.
#[tokio::test]
async fn a_due_touch_sends_only_the_touch_and_keeps_the_principal() -> Result {
    let t = database().await?;
    let a = auth(&t, touching())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let t0 = SystemTime::now();
    let s = a.login_at(T1, LOGIN, PASSWORD, ADDRESS, t0).await?;
    let due = t0 + Duration::from_mins(48);
    let at = |offset: i64| {
        let shift = Duration::from_secs(offset.unsigned_abs());
        if offset < 0 { due - shift } else { due + shift }
    };
    let read = |when| zn_testkit::measure(a.authenticate_at(T1, &s.token, when));
    // Ten seconds before a touch is due: the session read, stored.
    let (first, sent) = read(at(-10)).await;
    let first = first?;
    assert_eq!((sent.statements, sent.round_trips), (1, 1), "{sent}");
    // Served from memory ten seconds after: the touch alone, the principal kept.
    let (again, sent) = read(at(10)).await;
    assert!(Arc::ptr_eq(&first, &again?), "the cached principal is kept");
    assert_eq!((sent.statements, sent.round_trips), (4, 1), "{sent}");
    // The touch moved the session's last activity: the next request is answered from memory.
    let (hit, sent) = read(at(20)).await;
    assert!(Arc::ptr_eq(&first, &hit?));
    assert_eq!(sent.statements, 0);
    // A minute after the read the entry ends as before the touch: read again.
    let (late, sent) = read(at(50)).await;
    assert_eq!(late.map(|p| p.user), Ok(7));
    assert_eq!(sent.statements, 1, "{sent}");
    let stats = a.cache_stats();
    assert_eq!((stats.touches, stats.refreshes), (1, 2), "{stats:?}");
    Ok(())
}

/// A touch refuses a session another process revoked meanwhile, and drops its entry: a cached
/// principal is never kept past a revocation its touch finds.
#[tokio::test]
async fn a_due_touch_refuses_a_session_revoked_elsewhere() -> Result {
    let t = database().await?;
    let a = auth(&t, touching())?;
    let elsewhere = auth(&t, touching())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let t0 = SystemTime::now();
    let s = a.login_at(T1, LOGIN, PASSWORD, ADDRESS, t0).await?;
    let due = t0 + Duration::from_mins(48);
    a.authenticate_at(T1, &s.token, due - Duration::from_secs(10))
        .await?;
    assert!(elsewhere.revoke_sessions(T1, 7, &common::by()).await?);
    let (refused, sent) =
        zn_testkit::measure(a.authenticate_at(T1, &s.token, due + Duration::from_secs(10))).await;
    assert_eq!(refused, Err(AuthError::NotSignedIn));
    assert_eq!(
        (sent.statements, sent.round_trips),
        (4, 1),
        "the touch alone"
    );
    assert_eq!(a.cache_stats().entries, 0, "its entry is dropped");
    assert_eq!(
        a.authenticate_at(T1, &s.token, due + Duration::from_secs(11))
            .await,
        Err(AuthError::NotSignedIn)
    );
    Ok(())
}

/// A refresh cancelled while another request waits for it is taken over by that request, which
/// runs the read itself and is answered.
#[tokio::test]
async fn a_cancelled_refresh_is_taken_over_by_its_waiter() -> Result {
    let t = database().await?;
    let gate = Gated::default();
    let a = Auth::new(t.db().clone(), gate.clone(), config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let s = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let start = |a: &Auth<Gated>| {
        let a = a.clone();
        let token = s.token.clone();
        tokio::spawn(async move { a.authenticate(T1, &token).await.map(|p| p.user) })
    };
    gate.arm();
    let first = start(&a);
    tokio::time::timeout(HUNG, gate.entered.notified()).await?;
    let second = start(&a);
    // The second has missed, and so joined the first one's flight.
    tokio::time::timeout(HUNG, async {
        while a.cache_stats().misses < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    first.abort();
    assert!(first.await.is_err_and(|e| e.is_cancelled()));
    assert_eq!(tokio::time::timeout(HUNG, second).await??, Ok(7));
    let stats = a.cache_stats();
    assert_eq!((stats.refreshes, stats.shared), (2, 0), "{stats:?}");
    Ok(())
}

// ── Ending sessions in the caller's commit | docs/decisions.md 7.7 "Ending sessions" ──

/// Sends the revoke statement of `users` in a write wave of its own; its affected-row count.
async fn revoke_in_wave(db: &Db, users: &[i64], now: SystemTime) -> Result<u64> {
    let Some(item) = zn_auth::credential::revoke_item(T1, users, now)? else {
        return Ok(0);
    };
    let mut wave = zn_sql::Wave::new();
    wave.push(zn_sql::Item::Fixed(item));
    let answers = db
        .write(T1, zn_sql::Opening::default(), wave, zn_sql::End::Commit)
        .await?;
    match answers.get(0) {
        Some(zn_sql::Answer::Count(n)) => Ok(*n),
        other => Err(format!("a bump answers a count, got {other:?}").into()),
    }
}

#[tokio::test]
async fn the_revoke_statement_in_a_callers_wave_ends_every_session_each_time() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    assert!(zn_auth::credential::revoke_item(T1, &[], SystemTime::now())?.is_none());
    let first = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let second = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    // A user with no credential matches no row; the user with one, once however often named.
    assert_eq!(
        revoke_in_wave(t.db(), &[7, 8, 7], SystemTime::now()).await?,
        1
    );
    a.forget_principals(T1);
    for s in [&first, &second] {
        assert_eq!(
            a.authenticate(T1, &s.token).await,
            Err(AuthError::NotSignedIn)
        );
    }
    // The password still signs in, and a session minted after the first bump dies on a second,
    // even with a clock behind the stored epoch (the bump only ever raises it).
    let third = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    assert_eq!(
        a.authenticate(T1, &third.token).await.map(|p| p.user),
        Ok(7)
    );
    assert_eq!(
        revoke_in_wave(t.db(), &[7], SystemTime::UNIX_EPOCH).await?,
        1
    );
    a.forget_principals(T1);
    assert_eq!(
        a.authenticate(T1, &third.token).await,
        Err(AuthError::NotSignedIn)
    );
    Ok(())
}
