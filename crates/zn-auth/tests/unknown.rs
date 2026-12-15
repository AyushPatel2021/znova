//! Unknown session tokens against Postgres 18, as `zn_app` (docs/decisions.md 7.1 "Unknown
//! tokens", SEC-2): a token the database did not know is refused from memory for a moment, and
//! lookups that find no session spend their client network's allowance. Statements are counted
//! with `zn_testkit::measure`; every limit is proven by counts, never by time.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use common::{ADDRESS, ELSEWHERE, Fixture, PASSWORD, Result, T1, T2, auth, config, database};
use tokio::sync::Notify;
use zn_auth::{Auth, AuthConfig, AuthError, LookupStats, Principal, PrincipalSource, Rate};
use zn_sql::query::TenantId;
use zn_sql::{Db, DbError};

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
            answers.push(a.signed_from_at(T1, &random(n), ADDRESS, at).await.err());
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
        a.signed_from_at(T2, &random(0), ELSEWHERE, at).await.err(),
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
            answers.push(a.signed_from_at(T1, &dead, ADDRESS, at).await.err());
        }
        answers
    })
    .await;
    assert_eq!(sent.statements, 1);
    assert!(answers.iter().all(|e| *e == Some(AuthError::NotSignedIn)));
    assert_eq!(spent_and_refused(a.lookup_stats()), (1, 0));
    let s = a.cache_stats();
    assert_eq!((s.unknown.stored, s.unknown.hits), (1, 49));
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

/// Lookups that find a session give their token back, and a token found live lately skips the
/// allowance: a network an outsider has refused still serves the live sessions read from it,
/// whose principal entries expired, with no 429 (review MUST 1). Without the live marks such a
/// session was refused like an unknown token.
#[tokio::test]
async fn a_refused_network_still_serves_its_live_sessions() -> Result {
    let t = database().await?;
    // No principal cache: every request of the session reads the database.
    let uncached = |live_ttl| AuthConfig {
        principal_cache_ttl: Duration::ZERO,
        live_cache_ttl: live_ttl,
        ..allowing(1)
    };
    let a = auth(&t, uncached(AuthConfig::default().live_cache_ttl))?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false).await?;
    let session = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    // After the sign-in: a mark serves from the instant it was made.
    let at = SystemTime::now();
    // The outsider behind the same address spends the allowance of one, then is refused.
    assert_eq!(
        a.signed_from_at(T1, &random(1), ADDRESS, at).await.err(),
        Some(AuthError::NotSignedIn)
    );
    let refused = a.signed_from_at(T1, &random(2), ADDRESS, at).await;
    assert!(refused.is_err_and(|e| e.code() == "ZN-A533"));
    // The signed-in user, every request a cold read, is served: marked live at sign-in, then
    // at each read.
    for _ in 0..20 {
        let (served, sent) =
            zn_testkit::measure(a.signed_from_at(T1, &session.token, ADDRESS, at)).await;
        assert_eq!((served?.principal.user, sent.statements), (7, 1));
    }
    let s = a.lookup_stats();
    assert_eq!((s.spent, s.refused), (1, 1), "the session spent nothing");
    assert!(a.cache_stats().live.hits >= 20);
    // A token found unknown moments ago is still answered from memory, as before: 401.
    assert_eq!(
        a.signed_from_at(T1, &random(1), ADDRESS, at).await.err(),
        Some(AuthError::NotSignedIn)
    );
    // Revoked, the session stops skipping at once: its mark went with the user's forget, so on
    // the refused network it now waits like any token never seen live.
    assert!(a.revoke_sessions(T1, 7).await?);
    let after = a.signed_from_at(T1, &session.token, ADDRESS, at).await;
    assert!(after.is_err_and(|e| e.code() == "ZN-A533"));
    assert_eq!(
        a.authenticate(T1, &session.token).await.err(),
        Some(AuthError::NotSignedIn)
    );
    // With the live marks off, the same session is refused like an outsider (the old cost).
    let off = auth(&t, uncached(Duration::ZERO))?;
    let session = off.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    let _ = off.signed_from_at(T1, &random(3), ADDRESS, at).await;
    let refused = off.signed_from_at(T1, &session.token, ADDRESS, at).await;
    assert!(refused.is_err_and(|e| e.code() == "ZN-A533"));
    // In-process callers have no allowance to spend.
    assert_eq!(off.authenticate(T1, &session.token).await?.user, 7);
    Ok(())
}

/// The fixture's principals, except that after [`Gate::arm`] every load says it has started,
/// waits to be released, and answers `None` (the user deactivated) or a database error.
#[derive(Clone, Default)]
struct Gate {
    armed: Arc<AtomicBool>,
    fail: Arc<AtomicBool>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    loads: Arc<AtomicUsize>,
}

impl Gate {
    fn arm(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
        self.armed.store(true, Ordering::SeqCst);
    }
}

impl PrincipalSource for Gate {
    type Grants = ();

    fn grants(&self, _: &Principal) -> Self::Grants {}

    fn load(
        &self,
        db: &Db,
        tenant: TenantId,
        user: i64,
    ) -> impl Future<Output = std::result::Result<Option<Principal>, DbError>> + Send {
        let gate = self.armed.load(Ordering::SeqCst).then(|| self.clone());
        let loaded = Fixture.load(db, tenant, user);
        async move {
            let Some(gate) = gate else {
                return loaded.await;
            };
            gate.loads.fetch_add(1, Ordering::SeqCst);
            gate.entered.notify_one();
            gate.release.notified().await;
            if gate.fail.load(Ordering::SeqCst) {
                Err(DbError::Connect("the fixture's outage".to_owned()))
            } else {
                Ok(None)
            }
        }
    }
}

/// Signs user 7 in on a gated source with an allowance of one and no live marks.
async fn gated(t: &zn_testkit::TestDb) -> Result<(Auth<Gate>, Gate, String)> {
    let gate = Gate::default();
    let a = Auth::new(
        t.db().clone(),
        gate.clone(),
        AuthConfig {
            live_cache_ttl: Duration::ZERO,
            ..allowing(1)
        },
    )?;
    a.set_password(T1, 7, LOGIN, PASSWORD, false).await?;
    let token = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?.token;
    Ok((a, gate, token))
}

/// k concurrent requests of one token that turns out unknown spend exactly one of the allowance:
/// only the request that runs the read takes it, so with an allowance of one nobody gets 429
/// (review MUST 2 and SHOULD 3). Proven by counters only.
#[tokio::test]
async fn concurrent_requests_of_one_unknown_token_spend_one() -> Result {
    const K: u64 = 8;
    let t = database().await?;
    let (a, gate, token) = gated(&t).await?;
    let at = SystemTime::now();
    gate.arm(false);
    let first = tokio::spawn({
        let (a, token) = (a.clone(), token.clone());
        async move { a.signed_from_at(T1, &token, ADDRESS, at).await.err() }
    });
    gate.entered.notified().await;
    let mut joined = Vec::new();
    for _ in 1..K {
        let (a, token) = (a.clone(), token.clone());
        joined.push(tokio::spawn(async move {
            a.signed_from_at(T1, &token, ADDRESS, at).await.err()
        }));
    }
    // Every request has joined the one flight before the read is released.
    let mut spins = 0_u32;
    while a.cache_stats().misses < K {
        spins += 1;
        if spins > 1_000_000 {
            return Err("the requests never joined".into());
        }
        tokio::task::yield_now().await;
    }
    gate.release.notify_one();
    let mut answers = vec![first.await?];
    for j in joined {
        answers.push(j.await?);
    }
    assert!(
        answers.iter().all(|e| *e == Some(AuthError::NotSignedIn)),
        "{answers:?}"
    );
    let s = a.lookup_stats();
    assert_eq!((s.spent, s.refused), (1, 0));
    assert_eq!(gate.loads.load(Ordering::SeqCst), 1, "one read");
    assert_eq!(a.cache_stats().shared, K - 1);
    Ok(())
}

/// A read that fails in the database spends nothing: the next unknown token of the network still
/// has the allowance of one (review MUST 2). Proven by counters only.
#[tokio::test]
async fn a_database_error_spends_nothing() -> Result {
    let t = database().await?;
    let (a, gate, token) = gated(&t).await?;
    let at = SystemTime::now();
    gate.arm(true);
    let failing = tokio::spawn({
        let (a, token) = (a.clone(), token.clone());
        async move { a.signed_from_at(T1, &token, ADDRESS, at).await.err() }
    });
    gate.entered.notified().await;
    gate.release.notify_one();
    let failed = failing.await?;
    assert_eq!(failed.as_ref().map(AuthError::code), Some("ZN-A512"));
    let s = a.lookup_stats();
    assert_eq!((s.spent, s.refused), (0, 0));
    // The allowance of one is whole: an unknown token reads (401), the next is refused.
    assert_eq!(
        a.signed_from_at(T1, &random(1), ADDRESS, at).await.err(),
        Some(AuthError::NotSignedIn)
    );
    let refused = a.signed_from_at(T1, &random(2), ADDRESS, at).await;
    assert!(refused.is_err_and(|e| e.code() == "ZN-A533"));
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
        assert!(a.logout_from_at(T1, &live.token, ADDRESS, at).await?);
    }
    assert_eq!(spent_and_refused(a.lookup_stats()), (0, 0));
    // The ended token is unknown now: one read, then remembered.
    let ended = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
    a.logout(T1, &ended.token).await?;
    let (first, sent) = zn_testkit::measure(a.logout_from_at(T1, &ended.token, ADDRESS, at)).await;
    assert_eq!((first?, sent.statements), (false, 1));
    let (again, sent) = zn_testkit::measure(a.logout_from_at(T1, &ended.token, ADDRESS, at)).await;
    assert_eq!((again?, sent.statements), (false, 0));
    assert_eq!(
        a.authenticate(T1, &ended.token).await,
        Err(AuthError::NotSignedIn)
    );
    // The allowance of one is spent: another unknown token's sign-out is refused, nothing sent.
    let (refused, sent) = zn_testkit::measure(a.logout_from_at(T1, &random(4), ADDRESS, at)).await;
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
        let _ = a.signed_from_at(T1, &random(n), ADDRESS, at).await;
    }
    for _ in 0..5 {
        let fresh = a.login(T1, LOGIN, PASSWORD, ADDRESS).await?;
        assert_eq!(
            a.signed_from_at(T1, &fresh.token, ADDRESS, at)
                .await?
                .principal
                .user,
            7
        );
        assert!(a.logout(T1, &fresh.token).await?);
        assert_eq!(
            a.signed_from_at(T1, &fresh.token, ADDRESS, at).await.err(),
            Some(AuthError::NotSignedIn)
        );
    }
    Ok(())
}
