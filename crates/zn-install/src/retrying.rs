//! Retries of the per-tenant data steps (`docs/decisions.md` section 5): each module's shipped-data
//! load, the role records and each recompute page is one transaction, tried again from scratch while
//! it lost a deadlock (`40P01`) or a lock was not granted in time (`55P03`), like the DDL steps
//! ([`crate::Retry`]). A failed try's transaction rolled back, so the next try starts from what is
//! committed, with fresh state built inside the try. Every wait between tries is jittered
//! ([`Retry::wait`]), so processes that failed together do not retry together.

use zn_sql::DbError;

use crate::apply::Retry;
use crate::error::InstallError;

/// The database error under `e`, if it is one a retry may get past (`ZN-M090` holds only integrity
/// errors, class `23`, which a retry never gets past).
fn database(e: &InstallError) -> Option<&DbError> {
    match e {
        InstallError::Db { error, .. } => Some(error),
        _ => None,
    }
}

/// Whether failed try number `tried` (from 0), failing with `e`, is tried again.
pub(crate) fn again(retry: Retry, tried: u32, e: &InstallError) -> bool {
    database(e).is_some_and(|error| retry.again(tried, error))
}

/// Runs `attempt` until it succeeds, fails with an error no retry gets past, or `retry` has no tries
/// left; waits [`Retry::delay`] between tries. `step` names the step in the log.
///
/// # Errors
/// The last try's error.
pub(crate) async fn retrying<T>(
    retry: Retry,
    step: &str,
    attempt: impl AsyncFnMut() -> Result<T, InstallError>,
) -> Result<T, InstallError> {
    let mut retried = 0;
    retrying_counted(retry, step, &mut retried, attempt).await
}

/// [`retrying`], adding to `retried` each failed try that is tried again (rule 20: an operator sees
/// how often pages waited for locks).
///
/// # Errors
/// The last try's error.
pub(crate) async fn retrying_counted<T>(
    retry: Retry,
    step: &str,
    retried: &mut u64,
    mut attempt: impl AsyncFnMut() -> Result<T, InstallError>,
) -> Result<T, InstallError> {
    let mut tried = 0;
    loop {
        match attempt().await {
            Err(e) if again(retry, tried, &e) => {
                let wait = retry.wait(tried);
                tracing::warn!(step, ?wait, error = %e, "deadlocked or locks busy; trying again");
                tokio::time::sleep(wait).await;
                tried += 1;
                *retried += 1;
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use super::*;

    fn failed(sqlstate: &str) -> DbError {
        DbError::Query {
            sqlstate: Some(sqlstate.to_owned()),
            constraint: None,
            message: "x".into(),
        }
    }

    const QUICK: Retry = Retry {
        attempts: 3,
        first_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(2),
    };

    #[test]
    fn only_database_errors_that_a_retry_gets_past_are_tried_again() {
        let db = |s: &str| InstallError::Db {
            step: "s".into(),
            error: failed(s),
        };
        assert!(again(QUICK, 0, &db("40P01")));
        assert!(again(QUICK, 1, &db("55P03")));
        assert!(!again(QUICK, 2, &db("40P01")), "no tries left");
        assert!(!again(QUICK, 0, &db("23505")));
        assert!(!again(QUICK, 0, &InstallError::Record("x".into())));
    }

    #[tokio::test]
    async fn a_lost_deadlock_is_tried_again_until_it_succeeds_or_tries_run_out() {
        let tries = AtomicU32::new(0);
        let lost = || InstallError::Db {
            step: "s".into(),
            error: failed("40P01"),
        };
        let second = retrying(QUICK, "s", async || {
            if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(lost())
            } else {
                Ok(7)
            }
        })
        .await;
        assert_eq!(second, Ok(7));
        assert_eq!(tries.load(Ordering::SeqCst), 2);
        tries.store(0, Ordering::SeqCst);
        let never = retrying(QUICK, "s", async || -> Result<(), InstallError> {
            tries.fetch_add(1, Ordering::SeqCst);
            Err(lost())
        })
        .await;
        assert_eq!(never.map_err(|e| e.code()), Err("ZN-M080"));
        assert_eq!(tries.load(Ordering::SeqCst), 3, "every try was used");
        tries.store(0, Ordering::SeqCst);
        let other = retrying(QUICK, "s", async || -> Result<(), InstallError> {
            tries.fetch_add(1, Ordering::SeqCst);
            Err(InstallError::Record("x".into()))
        })
        .await;
        assert!(other.is_err());
        assert_eq!(tries.load(Ordering::SeqCst), 1, "not a database error");
    }

    #[tokio::test]
    async fn each_retried_try_is_counted() {
        let tries = AtomicU32::new(0);
        let mut retried = 5;
        let lost = || InstallError::Db {
            step: "s".into(),
            error: failed("55P03"),
        };
        let third = retrying_counted(QUICK, "s", &mut retried, async || {
            if tries.fetch_add(1, Ordering::SeqCst) < 2 {
                Err(lost())
            } else {
                Ok(())
            }
        })
        .await;
        assert_eq!(third, Ok(()));
        assert_eq!(retried, 7, "two retries added to what was counted");
        let never = retrying_counted(QUICK, "s", &mut retried, async || -> Result<(), _> {
            Err(lost())
        })
        .await;
        assert!(never.is_err());
        assert_eq!(retried, 9, "the last failed try is not retried");
    }
}
