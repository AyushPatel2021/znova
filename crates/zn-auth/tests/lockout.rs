//! Failed sign-ins: the lock per (login, client network), the per-login backstop, and why neither lets
//! an attacker keep the real user out. Against Postgres 18, as `zn_app`.

mod common;

use std::net::IpAddr;
use std::time::{Duration, SystemTime};

use common::{
    ADDRESS, ELSEWHERE, Fixture, PASSWORD, Result, T1, auth, config, database, failed_count,
    network_counts, patient_db,
};
use tokio::task::JoinSet;
use zn_auth::{Auth, AuthConfig, AuthError};

const LOGIN: &str = "ada@example.org";
const WRONG: &str = "wrong passphrase here";
const SEC: Duration = Duration::from_secs(1);

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap_or(ADDRESS)
}

fn refused<T: std::fmt::Debug>(r: &std::result::Result<T, AuthError>) -> bool {
    matches!(r, Err(AuthError::InvalidCredentials))
}

#[tokio::test]
async fn the_attacker_network_is_locked_and_the_user_elsewhere_is_not() -> Result {
    let t = database().await?;
    let a = auth(
        &t,
        AuthConfig {
            lockout_threshold: 3,
            ..config()
        },
    )?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let t0 = SystemTime::now();
    // Three addresses of one IPv6 /64 are one attacker.
    for host in ["2001:db8:1:2::1", "2001:db8:1:2::2", "2001:db8:1:2::3"] {
        assert!(refused(&a.login_at(T1, LOGIN, WRONG, ip(host), t0).await));
    }
    // That network is locked, even with the right password, and locked attempts are not counted.
    let attacker = ip("2001:db8:1:2::99");
    assert!(refused(
        &a.login_at(T1, LOGIN, PASSWORD, attacker, t0).await
    ));
    assert_eq!(
        network_counts(t.db(), T1, 7).await?,
        [("2001:db8:1:2::/64".to_owned(), 3)]
    );
    // The user, from home, signs in at once; that clears the backstop, not the attacker's lock.
    a.login_at(T1, LOGIN, PASSWORD, ELSEWHERE, t0).await?;
    assert_eq!(failed_count(t.db(), T1, LOGIN).await?, 0);
    assert!(refused(
        &a.login_at(T1, LOGIN, PASSWORD, attacker, t0).await
    ));
    Ok(())
}

#[tokio::test]
async fn counts_and_locks_end_with_their_window() -> Result {
    let t = database().await?;
    let a = auth(
        &t,
        AuthConfig {
            lockout_threshold: 3,
            ..config()
        },
    )?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let window = a.config().lockout_window;
    let t0 = SystemTime::now();
    // One failure per window never adds up to a lock.
    for step in 0..5 {
        let at = t0 + step * (window + SEC);
        assert!(refused(&a.login_at(T1, LOGIN, WRONG, ADDRESS, at).await));
    }
    assert_eq!(network_counts(t.db(), T1, 7).await?[0].1, 1);
    let t1 = t0 + 5 * (window + SEC);
    a.login_at(T1, LOGIN, PASSWORD, ADDRESS, t1).await?;
    assert!(
        network_counts(t.db(), T1, 7).await?.is_empty(),
        "a success deletes the row"
    );
    // Three quick failures lock for one window; after it, the right password works again.
    for _ in 0..3 {
        assert!(refused(&a.login_at(T1, LOGIN, WRONG, ADDRESS, t1).await));
    }
    assert!(refused(
        &a.login_at(T1, LOGIN, PASSWORD, ADDRESS, t1 + window - SEC)
            .await
    ));
    // A failure right after the lock starts a fresh count instead of locking again.
    assert!(refused(
        &a.login_at(T1, LOGIN, WRONG, ADDRESS, t1 + window + SEC)
            .await
    ));
    assert_eq!(network_counts(t.db(), T1, 7).await?[0].1, 1);
    a.login_at(T1, LOGIN, PASSWORD, ADDRESS, t1 + window + 2 * SEC)
        .await?;
    Ok(())
}

#[tokio::test]
async fn the_backstop_slows_a_distributed_attack_but_never_locks_for_ever() -> Result {
    let t = database().await?;
    let a = auth(
        &t,
        AuthConfig {
            lockout_threshold: 3,
            backstop_threshold: 4,
            backoff_max: Duration::from_secs(4),
            ..config()
        },
    )?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let t0 = SystemTime::now();
    // One failure from each of four networks: no network lock, but the backstop backs off 1 s.
    for n in 1..=4 {
        let from = ip(&format!("203.0.113.{n}"));
        assert!(refused(&a.login_at(T1, LOGIN, WRONG, from, t0).await));
    }
    assert_eq!(failed_count(t.db(), T1, LOGIN).await?, 4);
    assert!(refused(
        &a.login_at(T1, LOGIN, PASSWORD, ELSEWHERE, t0).await
    ));
    // Each further failure doubles the backoff (2 s, then 4 s, the cap)...
    let attacker = ip("203.0.113.9");
    assert!(refused(
        &a.login_at(T1, LOGIN, WRONG, attacker, t0 + 2 * SEC).await
    ));
    assert!(refused(
        &a.login_at(T1, LOGIN, PASSWORD, ELSEWHERE, t0 + 3 * SEC)
            .await
    ));
    assert!(refused(
        &a.login_at(T1, LOGIN, WRONG, attacker, t0 + 5 * SEC).await
    ));
    let capped = t0 + 5 * SEC + Duration::from_secs(4);
    assert!(refused(
        &a.login_at(T1, LOGIN, PASSWORD, ELSEWHERE, capped - SEC)
            .await
    ));
    // ...and ends: the user gets in once it has passed, which resets the backstop.
    a.login_at(T1, LOGIN, PASSWORD, ELSEWHERE, capped + SEC)
        .await?;
    assert_eq!(failed_count(t.db(), T1, LOGIN).await?, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_failures_are_all_counted() -> Result {
    let t = database().await?;
    // Eight writers at once on a lane of three: they queue for a connection, and a loaded runner
    // must not turn that queue into `Busy`, so this test's pool waits long (a hung-test guard only).
    let a = Auth::new(patient_db(&t).await?, Fixture, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    let mut set = JoinSet::new();
    for _ in 0..8 {
        let a = a.clone();
        set.spawn(async move { a.login(T1, LOGIN, WRONG, ADDRESS).await });
    }
    while let Some(r) = set.join_next().await {
        assert_eq!(r?.err(), Some(AuthError::InvalidCredentials));
    }
    assert_eq!(failed_count(t.db(), T1, LOGIN).await?, 8);
    assert_eq!(
        network_counts(t.db(), T1, 7).await?,
        [(format!("{ADDRESS}/32"), 8)]
    );
    Ok(())
}
