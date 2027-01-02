//! The file steps on the blocking pool (docs/decisions.md 7.8 "Limits"): every blocking file step
//! (a store call of the local driver, a chunk read, a spool file made, written, sniffed or removed)
//! runs through [`Steps::run`], which takes a permit of the process's `ZN_FILES_STORE_STEPS` and of
//! the tenant's `ZN_FILES_STORE_STEPS_PER_TENANT` first and hands it to the blocking thread.
//!
//! A blocking task cannot be cancelled: a caller past its timeout lets go, while the thread finishes
//! the step (an `fsync` on a stalled disk) on its own. The permit goes with the thread and comes back
//! only when the step really ends, so steps that outlive their callers pile up to the permits, never
//! to the blocking pool's size: password hashing, sandbox builds and the other tenants' work keep
//! their threads. A step that gets no permit within its wait answers `503 ZN-F250`.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, OwnedMutexGuard};
use zn_fair::{Busy, Fair, FairStats, Share};
use zn_sql::query::TenantId;

use crate::error::FilesError;

/// The permits of the blocking file steps, shared by the store and the uploads of one process.
#[derive(Debug, Clone)]
pub struct Steps {
    fair: Fair<TenantId>,
    /// How long a step waits for its permit.
    wait: Duration,
}

impl Steps {
    /// Steps under `fair` (the process's steps, a share per tenant), each waiting at most `wait` for
    /// its permit.
    #[must_use]
    pub fn new(fair: Fair<TenantId>, wait: Duration) -> Self {
        Self { fair, wait }
    }

    /// The wait for a permit of a store call: half the store timeout, so a pool full of stalled
    /// steps answers its own code before the call's own timeout does.
    #[must_use]
    pub fn wait_for(store_timeout: Duration) -> Duration {
        store_timeout / 2
    }

    /// Runs `f` on the blocking pool under one of `tenant`'s permits, held until `f` returns.
    ///
    /// # Errors
    /// `ZN-F250` when no permit came free within the wait; `ZN-F244` when the step panicked; `f`'s
    /// own error.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        tenant: TenantId,
        f: impl FnOnce() -> Result<T, FilesError> + Send + 'static,
    ) -> Result<T, FilesError> {
        self.permit(tenant).await?.run(f).await
    }

    /// One of `tenant`'s permits, for a caller whose step owns what it must not lose when none comes
    /// free (an upload's slot): it builds the step only once the permit is there.
    ///
    /// # Errors
    /// `ZN-F250` when no permit came free within the wait.
    pub(crate) async fn permit(&self, tenant: TenantId) -> Result<Permit, FilesError> {
        match self.fair.acquire(&tenant, 1, self.wait).await {
            Ok(share) => Ok(Permit { _share: share }),
            Err(busy) => Err(FilesError::Steps {
                tenant: busy == Busy::Key,
            }),
        }
    }

    /// The permits: in use, waiting, tenants holding some, refusals (rule 20; reported through
    /// `Files::stats`, the pool `files_steps`).
    #[must_use]
    pub(crate) fn stats(&self) -> FairStats {
        self.fair.stats()
    }
}

/// The right to run one blocking file step ([`Steps::permit`]).
#[derive(Debug)]
pub(crate) struct Permit {
    _share: Share<TenantId>,
}

impl Permit {
    /// Runs `f` on the blocking pool under this permit, held until `f` returns. A caller that lets go
    /// meanwhile stops nothing: `f` still runs to its end, and its result is dropped on that thread.
    ///
    /// # Errors
    /// `ZN-F244` when the step panicked; `f`'s own error.
    pub(crate) async fn run<T: Send + 'static>(
        self,
        f: impl FnOnce() -> Result<T, FilesError> + Send + 'static,
    ) -> Result<T, FilesError> {
        tokio::task::spawn_blocking(move || {
            let done = f();
            drop(self);
            done
        })
        .await
        .map_err(|e| FilesError::Store(zn_sql::task::stopped(&e).to_owned()))?
    }
}

/// The turns at one spool file: one step at a time. A step moves its [`Turn`] into the blocking thread,
/// so a turn ends with the step and not with its caller, and the removal, which takes the last turn,
/// finds no step left on the file (`crate::spool::Held`).
#[derive(Debug, Clone, Default)]
pub struct Turns(Arc<Mutex<()>>);

impl Turns {
    /// The next turn, once the step before it has ended. Always asked for before the step's permit, so
    /// that nobody waits here holding one. It has no bound of its own: the caller's timeout is its
    /// bound, and a removal waits as long as the step it follows.
    pub(crate) async fn take(&self) -> Turn {
        Turn {
            _held: self.0.clone().lock_owned().await,
        }
    }
}

/// One step's turn at a spool file, given up when dropped ([`Turns::take`]).
#[derive(Debug)]
pub(crate) struct Turn {
    _held: OwnedMutexGuard<()>,
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    use super::*;

    fn steps(total: u32, per_tenant: u32, wait: Duration) -> Steps {
        let fair = Fair::new(total, per_tenant).unwrap_or_else(|e| panic!("{e}"));
        Steps::new(fair, wait)
    }

    /// A step that blocks its thread until `release` is sent, as an `fsync` on a stalled disk.
    fn stalled(steps: &Steps, tenant: i64) -> (mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
        let (release, held) = mpsc::channel::<()>();
        let s = steps.clone();
        let run = tokio::spawn(async move {
            let _ = s
                .run(TenantId(tenant), move || {
                    let _ = held.recv();
                    Ok(())
                })
                .await;
        });
        (release, run)
    }

    /// A hang guard for the waits below, never a bound on their time: a wait that never ends fails
    /// the test instead of hanging the run.
    const HANG: Duration = Duration::from_secs(60);

    /// Yields until `steps` has at least `n` permits in use when `at_least`, fewer than `n` otherwise.
    async fn until(steps: &Steps, n: u32, at_least: bool) {
        let reached = tokio::time::timeout(HANG, async {
            while (steps.stats().in_use >= n) != at_least {
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(reached.is_ok(), "the permits in use never reached {n}");
    }

    async fn until_in_use(steps: &Steps, n: u32) {
        until(steps, n, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_step_runs_and_answers_its_own_result() {
        let s = steps(2, 1, Duration::ZERO);
        assert_eq!(s.run(TenantId(1), || Ok(7)).await.ok(), Some(7));
        let failed = s
            .run(TenantId(1), || -> Result<(), _> {
                Err(FilesError::SpoolFull)
            })
            .await;
        assert!(matches!(failed, Err(FilesError::SpoolFull)), "{failed:?}");
        assert_eq!(s.stats().in_use, 0, "the permits came back");
        assert_eq!(
            Steps::wait_for(Duration::from_secs(60)),
            Duration::from_secs(30)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tenant_at_its_share_is_refused_and_another_tenant_still_runs() {
        let s = steps(3, 2, Duration::ZERO);
        let (r1, j1) = stalled(&s, 1);
        let (r2, j2) = stalled(&s, 1);
        until_in_use(&s, 2).await;
        // At the limit: the tenant's third step gets no permit and runs nothing.
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let third = s
            .run(TenantId(1), move || {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await;
        assert!(
            matches!(third, Err(FilesError::Steps { tenant: true })),
            "{third:?}"
        );
        assert!(
            !ran.load(Ordering::SeqCst),
            "a refused step never reaches a thread"
        );
        // Another tenant takes the last permit; then the process is full for everyone.
        let (r3, j3) = stalled(&s, 2);
        until_in_use(&s, 3).await;
        let full = s.run(TenantId(3), || Ok(())).await;
        assert!(
            matches!(full, Err(FilesError::Steps { tenant: false })),
            "{full:?}"
        );
        assert_eq!((s.stats().busy_key, s.stats().busy_total), (1, 1));
        for r in [r1, r2, r3] {
            let _ = r.send(());
        }
        for j in [j1, j2, j3] {
            let _ = j.await;
        }
        assert_eq!(s.run(TenantId(1), || Ok(1)).await.ok(), Some(1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_step_that_outlives_its_caller_keeps_its_permit_until_it_ends() {
        let s = steps(1, 1, Duration::ZERO);
        let (release, run) = stalled(&s, 1);
        until_in_use(&s, 1).await;
        // The caller gives up (a timeout); the thread is still in the step.
        run.abort();
        let _ = run.await;
        assert_eq!(s.stats().in_use, 1, "the permit stays with the thread");
        let refused = s.run(TenantId(2), || Ok(())).await;
        assert!(
            matches!(refused, Err(FilesError::Steps { tenant: false })),
            "{refused:?}"
        );
        // The step ends: its permit comes back.
        let _ = release.send(());
        until(&s, 1, false).await;
        assert_eq!(s.run(TenantId(2), || Ok(2)).await.ok(), Some(2));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panicking_step_answers_the_store_code_and_gives_its_permit_back() {
        let s = steps(1, 1, Duration::ZERO);
        let panicked = s
            .run(TenantId(1), || -> Result<(), FilesError> {
                panic!("canary-step-text")
            })
            .await;
        match panicked {
            Err(e @ FilesError::Store(_)) => assert!(!e.to_string().contains("canary"), "{e}"),
            other => panic!("expected ZN-F244, got {other:?}"),
        }
        assert_eq!(s.stats().in_use, 0);
    }
}
