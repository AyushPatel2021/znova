//! The hash pool's fair share against Postgres 18, as `zn_app` (audit 3.4, CLAUDE.md rule 18): a
//! sign-in flood on one tenant (unknown logins, each hashing the dummy) leaves the other tenants'
//! sign-ins admitted, because one tenant holds at most `hash_per_tenant` of the slots.
//!
//! Admission is proven, never timed (decisions 12: no closed-loop p99): with a zero `hash_wait`, a
//! sign-in that had to wait for a slot is refused at once (`ZN-A505` every slot busy, `ZN-A532` its
//! tenant's share full), so a sign-in that succeeds was admitted at once, on a loaded runner too.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{ADDRESS, PASSWORD, Result, T1, T2, auth, config, database};
use zn_auth::{AuthConfig, AuthError, Rate};
use zn_testkit::fairness::fairness;

const LOGIN: &str = "ada@example.org";

/// Only stops a test whose flood cannot start; nothing is bounded by it.
const FLOOD_STARTS_WITHIN: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_on_one_tenant_leaves_another_tenants_sign_in_admitted() -> Result {
    let t = database().await?;
    let unlimited = Rate {
        burst: 1_000_000,
        per: Duration::from_secs(60),
    };
    let a = Arc::new(auth(
        &t,
        AuthConfig {
            hash_concurrency: 4,
            hash_per_tenant: 2,
            // Admitted at once or refused: no sign-in waits for a slot.
            hash_wait: Duration::ZERO,
            failure_floor: Duration::from_millis(1),
            per_login: unlimited,
            per_network: unlimited,
            ..config()
        },
    )?);
    a.set_password(T2, 7, LOGIN, PASSWORD, false, &common::by())
        .await?;
    // Twelve workers of tenant 1 press its share of two slots the whole time.
    let flood = {
        let a = Arc::clone(&a);
        move || {
            let a = Arc::clone(&a);
            async move {
                let r = a.login(T1, "nobody@example.org", PASSWORD, ADDRESS).await;
                assert!(
                    matches!(
                        r,
                        Err(AuthError::InvalidCredentials | AuthError::TenantBusy)
                    ),
                    "tenant 1 is answered or held at its share, never A505: {r:?}"
                );
            }
        }
    };
    // Ready once tenant 1 has been refused on its share: its slots are full.
    let ready = || a.hash_stats().busy_key > 0;
    // Each sign-in of tenant 2 is admitted at once and succeeds.
    let probe = || {
        let a = Arc::clone(&a);
        async move {
            let signed = a.login(T2, LOGIN, PASSWORD, ADDRESS).await;
            assert_eq!(signed.map(|s| s.user), Ok(7), "tenant 2 admitted at once");
        }
    };
    let report = fairness(flood, 12, ready, FLOOD_STARTS_WITHIN, probe, 20).await?;
    let stats = a.hash_stats();
    assert_eq!(report.probes, 20);
    assert!(
        report.flooded > 0,
        "the flood ran beside the probes: {report:?}"
    );
    assert_eq!(
        stats.busy_total, 0,
        "the pool never ran out: tenant 1 never held more than its share"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_flooding_tenant_is_held_to_its_share() -> Result {
    let t = database().await?;
    let unlimited = Rate {
        burst: 1_000_000,
        per: Duration::from_secs(60),
    };
    let a = Arc::new(auth(
        &t,
        AuthConfig {
            hash_concurrency: 4,
            hash_per_tenant: 1,
            hash_wait: Duration::from_millis(5),
            failure_floor: Duration::from_millis(1),
            per_login: unlimited,
            per_network: unlimited,
            ..config()
        },
    )?);
    let attempts: Vec<_> = (0..8)
        .map(|_| {
            let a = Arc::clone(&a);
            tokio::spawn(async move { a.login(T1, "nobody@example.org", PASSWORD, ADDRESS).await })
        })
        .collect();
    let mut refused = 0;
    let mut answered = 0;
    for attempt in attempts {
        match attempt.await? {
            Err(AuthError::TenantBusy) => refused += 1,
            Err(AuthError::InvalidCredentials) => answered += 1,
            other => panic!("{other:?}"),
        }
    }
    // At least one hashed (the happy path ran), and the share refused the rest with A532, never
    // A505: three slots stayed free for other tenants.
    assert!(answered >= 1 && refused >= 1, "{answered} {refused}");
    assert!(a.hash_stats().busy_key >= 1);
    assert_eq!(a.hash_stats().busy_total, 0);
    Ok(())
}
