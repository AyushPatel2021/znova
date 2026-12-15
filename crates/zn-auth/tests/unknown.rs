//! Unknown session tokens against Postgres 18, as `zn_app` (docs/decisions.md 7.1 "Unknown
//! tokens", SEC-2): a token the database did not know is refused from memory for a moment, and
//! lookups that find no session spend their client network's allowance. Statements are counted
//! with `zn_testkit::measure`; every limit is proven by counts, never by time.

mod common;

use std::net::IpAddr;
use std::time::{Duration, SystemTime};

use common::{ADDRESS, ELSEWHERE, PASSWORD, Result, T1, T2, auth, config, database};
use zn_auth::{AuthConfig, AuthError, LookupStats, Rate};

const LOGIN: &str = "ada@example.org";

/// A well-formed token nobody holds: 43 base64url characters.
fn random(n: usize) -> String {
    format!("{n:0>43}")
}

/// `burst` lookups that find no session per client network, refilled so slowly that no test sees
/// a refill: every limit is counted, never timed.
fn allowing(burst: u32) -> AuthConfig {
    AuthConfig {
        unknown_per_network: Rate {
            burst,
            per: Duration::from_hours(24 * 365),
        },
        ..config()
    }
}

fn spent_and_refused(s: LookupStats) -> (u64, u64) {
    (s.spent, s.refused)
}

/// Before: N random tokens sent N statements. After: from one network, at most the allowance;
/// the rest are refused `ZN-A533` with nothing sent, and another network keeps its own.
#[tokio::test]
async fn random_tokens_send_at_most_the_networks_allowance() -> Result {
    const N: usize = 200;
    const ALLOWED: u32 = 60;
    let t = database().await?;
    let at = SystemTime::now();
    let a = auth(&t, allowing(ALLOWED))?;
    // The path without a client (in-process callers): one statement per token, as before.
    let (refused, before) = zn_testkit::measure(async {
        let mut refused = 0;
        for n in 0..N {
            if a.authenticate(T1, &random(n)).await == Err(AuthError::NotSignedIn) {
                refused += 1;
            }
        }
        refused
    })
    .await;
    assert_eq!((refused, before.statements), (N, u32::try_from(N)?));
    // Through an HTTP request's path: the allowance of the network, then nothing.
    let (answers, after) = zn_testkit::measure(async {
        let mut answers = Vec::new();
        for n in N..2 * N {
            answers.push(
                a.signed_from_at(T1, &random(n), Some(ADDRESS), at)
                    .await
                    .err(),
            );
        }
        answers
    })
    .await;
    assert_eq!(after.statements, ALLOWED);
    let unknown = answers
        .iter()
        .filter(|e| **e == Some(AuthError::NotSignedIn))
        .count();
    let limited: Vec<&AuthError> = answers
        .iter()
        .flatten()
        .filter(|e| e.code() == "ZN-A533")
        .collect();
    assert_eq!(
        (unknown, limited.len()),
        (ALLOWED as usize, N - ALLOWED as usize)
    );
    // Exactly at the limit: the first refusal is the one past the allowance.
    assert_eq!(answers[ALLOWED as usize - 1], Some(AuthError::NotSignedIn));
    assert!(limited.iter().all(|e| e.status() == 429));
    assert_eq!(
        spent_and_refused(a.lookup_stats()),
        (u64::from(ALLOWED), (N - ALLOWED as usize) as u64)
    );
    // Another network, and another tenant's request from it, are untouched.
    assert_eq!(
        a.signed_from_at(T2, &random(0), Some(ELSEWHERE), at)
            .await
            .err(),
        Some(AuthError::NotSignedIn)
    );
    Ok(())
}

/// A client repeating a dead cookie costs one read: the repeats are refused from memory with the
/// same answer, spend nothing, and with the memory off each repeat reads again (the old cost).
#[tokio::test]
async fn a_repeated_unknown_token_costs_one_read() -> Result {
    let t = database().await?;
    let at = SystemTime::now();
    let a = auth(&t, allowing(60))?;
    let dead = random(1);
    let (answers, sent) = zn_testkit::measure(async {
        let mut answers = Vec::new();
        for _ in 0..50 {
            answers.push(a.signed_from_at(T1, &dead, Some(ADDRESS), at).await.err());
        }
        answers
    })
    .await;
    assert_eq!(sent.statements, 1);
    assert!(answers.iter().all(|e| *e == Some(AuthError::NotSignedIn)));
    assert_eq!(spent_and_refused(a.lookup_stats()), (1, 0));
    let s = a.cache_stats();
    assert_eq!((s.unknown_stored, s.unknown_hits), (1, 49));
    // The other tenant never saw it.
    let (_, other) = zn_testkit::measure(a.authenticate(T2, &dead)).await;
    assert_eq!(other.statements, 1);
    // Off: every repeat reads.
    let off = auth(
        &t,
        AuthConfig {
            unknown_cache_ttl: Duration::ZERO,
            ..config()
        },
    )?;
    let ((), sent) = zn_testkit::measure(async {
        for _ in 0..50 {
            assert_eq!(
                off.authenticate(T1, &dead).await,
                Err(AuthError::NotSignedIn)
            );
        }
    })
    .await;
    assert_eq!(sent.statements, 50);
    Ok(())
}

/// Lookups that find a session give their token back: a network with live sessions is never
/// limited by them, and cached sessions are served while the network is refused.
#[tokio::test]
async fn live_sessions_never_spend_the_allowance() -> Result {
    let t = database().await?;
    let at = SystemTime::now();
    // No principal cache: every request of the session reads the database.
    let uncached = auth(
        &t,
        AuthConfig {
            principal_cache_ttl: Duration::ZERO,
            ..allowing(1)
        },
    )?;
    uncached.set_password(T1, 7, LOGIN, PASSWORD, false).await?;
    let live = uncached.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    for _ in 0..20 {
        let p = uncached
            .signed_from_at(T1, &live.token, Some(ADDRESS), at)
            .await?;
        assert_eq!(p.principal.user, 7);
    }
    assert_eq!(spent_and_refused(uncached.lookup_stats()), (0, 0));
    // One unknown token spends the allowance of one; the next lookup of any token not answered
    // from memory is refused alike, live or not, so the refusal tells nothing about sessions.
    assert_eq!(
        uncached
            .signed_from_at(T1, &random(1), Some(ADDRESS), at)
            .await
            .err(),
        Some(AuthError::NotSignedIn)
    );
    for token in [random(2), live.token.clone()] {
        let refused = uncached.signed_from_at(T1, &token, Some(ADDRESS), at).await;
        assert!(
            refused.as_ref().is_err_and(|e| e.code() == "ZN-A533"),
            "{refused:?}"
        );
    }
    // A token found unknown moments ago is still answered from memory, as before: 401.
    assert_eq!(
        uncached
            .signed_from_at(T1, &random(1), Some(ADDRESS), at)
            .await
            .err(),
        Some(AuthError::NotSignedIn)
    );
    // In-process callers have no allowance to spend.
    assert_eq!(uncached.authenticate(T1, &live.token).await?.user, 7);
    // With the cache, a session read before the network was refused keeps being served.
    let cached = auth(&t, allowing(1))?;
    let session = cached.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    cached
        .signed_from_at(T1, &session.token, Some(ADDRESS), at)
        .await?;
    let _ = cached
        .signed_from_at(T1, &random(3), Some(ADDRESS), at)
        .await;
    assert_eq!(spent_and_refused(cached.lookup_stats()), (1, 0), "spent");
    let (served, sent) =
        zn_testkit::measure(cached.signed_from_at(T1, &session.token, Some(ADDRESS), at)).await;
    assert_eq!(
        (served.map(|s| s.principal.user), sent.statements),
        (Ok(7), 0)
    );
    Ok(())
}

/// Requests without a client address share one network of their own.
#[tokio::test]
async fn requests_without_an_address_share_one_allowance() -> Result {
    let t = database().await?;
    let at = SystemTime::now();
    let a = auth(&t, allowing(2))?;
    let none: Option<IpAddr> = None;
    for n in 0..2 {
        assert_eq!(
            a.signed_from_at(T1, &random(n), none, at).await.err(),
            Some(AuthError::NotSignedIn)
        );
    }
    let (refused, sent) = zn_testkit::measure(a.signed_from_at(T1, &random(9), none, at)).await;
    assert!(refused.is_err_and(|e| e.code() == "ZN-A533"));
    assert_eq!(sent.statements, 0);
    // A client with an address is counted apart.
    assert_eq!(
        a.signed_from_at(T1, &random(9), Some(ADDRESS), at)
            .await
            .err(),
        Some(AuthError::NotSignedIn)
    );
    Ok(())
}

/// A sign-out spends the allowance only when it ends nothing, repeats of an unknown token end
/// nothing without a read, and the sign-in's own sign-out of the previous cookie is never limited.
#[tokio::test]
async fn sign_out_spends_only_when_it_ends_nothing() -> Result {
    let t = database().await?;
    let at = SystemTime::now();
    let a = auth(&t, allowing(1))?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false).await?;
    for _ in 0..3 {
        let live = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
        assert!(a.logout_from_at(T1, &live.token, Some(ADDRESS), at).await?);
    }
    assert_eq!(spent_and_refused(a.lookup_stats()), (0, 0));
    // The ended token is unknown now: one read, then remembered.
    let ended = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    a.logout(T1, &ended.token).await?;
    let (first, sent) =
        zn_testkit::measure(a.logout_from_at(T1, &ended.token, Some(ADDRESS), at)).await;
    assert_eq!((first?, sent.statements), (false, 1));
    let (again, sent) =
        zn_testkit::measure(a.logout_from_at(T1, &ended.token, Some(ADDRESS), at)).await;
    assert_eq!((again?, sent.statements), (false, 0));
    assert_eq!(
        a.authenticate(T1, &ended.token).await,
        Err(AuthError::NotSignedIn)
    );
    // The allowance of one is spent: another unknown token's sign-out is refused, nothing sent.
    let (refused, sent) =
        zn_testkit::measure(a.logout_from_at(T1, &random(4), Some(ADDRESS), at)).await;
    assert!(refused.is_err_and(|e| e.code() == "ZN-A533"));
    assert_eq!(sent.statements, 0);
    // A sign-in replacing an unknown previous cookie ends it without the allowance.
    assert!(!a.logout(T1, &random(5)).await?);
    assert_eq!(spent_and_refused(a.lookup_stats()), (1, 1));
    Ok(())
}

/// A token issued by sign-in is served at once, whatever unknown tokens came before it, and an
/// ended session's token is refused from memory only after it ended.
#[tokio::test]
async fn an_issued_token_is_never_shadowed_by_an_unknown_one() -> Result {
    let t = database().await?;
    let at = SystemTime::now();
    let a = auth(&t, config())?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false).await?;
    for n in 0..20 {
        let _ = a.signed_from_at(T1, &random(n), Some(ADDRESS), at).await;
    }
    for _ in 0..5 {
        let fresh = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
        assert_eq!(
            a.signed_from_at(T1, &fresh.token, Some(ADDRESS), at)
                .await?
                .principal
                .user,
            7
        );
        assert!(a.logout(T1, &fresh.token).await?);
        assert_eq!(
            a.signed_from_at(T1, &fresh.token, Some(ADDRESS), at)
                .await
                .err(),
            Some(AuthError::NotSignedIn)
        );
    }
    Ok(())
}
