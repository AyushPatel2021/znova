//! [`fairness`]: one tenant's requests while another tenant floods the same resource (CLAUDE.md
//! rule 18, "a fair share per tenant"; audit 3.4). One helper for every shared resource (the hash
//! pool, sandbox threads, writers), so each fair share is proven the same way: the flood runs on
//! `workers` tasks until `ready` sees it pressing the resource, the probes run one after another,
//! and the flood stops.
//!
//! It times nothing. A wall-clock bound on a shared runner is flaky by design (decisions 12: never
//! closed-loop p99), so each probe proves its own admission from state: run the resource with a zero
//! wait, so "admitted at once" is an answer (served, or refused with the bound that held it), and
//! read the resource's counters before and after.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// How often `ready` is asked while the flood starts.
const POLL: Duration = Duration::from_millis(1);

/// What ran beside the flood.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fairness {
    /// Probes run.
    pub probes: usize,
    /// Flood calls that finished while the probes ran (proof the flood was running).
    pub flooded: u64,
}

/// The flood never made `ready` true within the given time: the test proves nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotReady {
    /// Flood calls that finished while waiting.
    pub flooded: u64,
}

impl std::fmt::Display for NotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the flood never pressed the resource ({} calls finished)",
            self.flooded
        )
    }
}

impl std::error::Error for NotReady {}

/// Runs `flood` in a loop on `workers` tasks; once `ready` answers `true` (asked every millisecond,
/// at most until `within` passed), runs `probes` sequential calls of `probe`, each asserting its own
/// outcome; then stops the flood (its calls in flight are dropped, every task is joined before this
/// returns) and reports. A probe that panics stops the flood too, so a failing test does not leave
/// it running against a database being dropped. `within` only stops a test whose flood cannot
/// start; nothing is bounded by time. Call it inside a multi-threaded tokio runtime.
///
/// # Errors
/// [`NotReady`] when `ready` stayed `false` for `within`; the flood is stopped first.
pub async fn fairness<F, FF, R, P, PF>(
    flood: F,
    workers: usize,
    mut ready: R,
    within: Duration,
    mut probe: P,
    probes: usize,
) -> Result<Fairness, NotReady>
where
    F: Fn() -> FF + Send + Sync + 'static,
    FF: Future<Output = ()> + Send + 'static,
    R: FnMut() -> bool,
    P: FnMut() -> PF,
    PF: Future<Output = ()>,
{
    let flood = Arc::new(flood);
    let done = Arc::new(AtomicU64::new(0));
    let mut flooding = Flooding(
        (0..workers)
            .map(|_| {
                let (flood, done) = (Arc::clone(&flood), Arc::clone(&done));
                tokio::spawn(async move {
                    loop {
                        flood().await;
                        done.fetch_add(1, Ordering::Relaxed);
                    }
                })
            })
            .collect(),
    );
    let deadline = tokio::time::Instant::now() + within;
    let mut started = ready();
    while !started && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(POLL).await;
        started = ready();
    }
    let report = if started {
        let before = done.load(Ordering::Relaxed);
        for _ in 0..probes {
            probe().await;
        }
        Ok(Fairness {
            probes,
            flooded: done.load(Ordering::Relaxed).saturating_sub(before),
        })
    } else {
        Err(NotReady {
            flooded: done.load(Ordering::Relaxed),
        })
    };
    let tasks = std::mem::take(&mut flooding.0);
    for task in &tasks {
        task.abort();
    }
    for task in tasks {
        // Aborted on purpose: a cancelled join is the expected end.
        let _ = task.await;
    }
    report
}

/// The flood's tasks, aborted when dropped: on a probe's panic as well as at the end.
struct Flooding(Vec<tokio::task::JoinHandle<()>>);

impl Drop for Flooding {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_time()
            .build();
        let Ok(runtime) = runtime else {
            panic!("a runtime");
        };
        runtime
    }

    /// A flood that counts its calls, the count bumped in the same poll that finishes the call.
    fn counting(
        calls: &Arc<AtomicU64>,
    ) -> impl Fn() -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static
    {
        let calls = Arc::clone(calls);
        move || {
            let calls = Arc::clone(&calls);
            Box::pin(async move {
                tokio::task::yield_now().await;
                calls.fetch_add(1, Ordering::SeqCst);
            })
        }
    }

    #[test]
    fn probes_run_beside_the_flood_once_ready_and_the_flood_stops() {
        let calls = Arc::new(AtomicU64::new(0));
        let report = runtime().block_on(async {
            let seen = Arc::clone(&calls);
            // Each probe waits until the flood has finished two more calls, so it ran beside them.
            let probe = || {
                let seen = Arc::clone(&seen);
                async move {
                    let start = seen.load(Ordering::SeqCst);
                    while seen.load(Ordering::SeqCst) < start + 2 {
                        tokio::task::yield_now().await;
                    }
                }
            };
            let ready = || calls.load(Ordering::SeqCst) >= 10;
            let report = fairness(
                counting(&calls),
                4,
                ready,
                Duration::from_secs(60),
                probe,
                50,
            )
            .await;
            // Every flood task was joined before the report: the count stays where it ended.
            let ended = calls.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert_eq!(calls.load(Ordering::SeqCst), ended, "the flood stopped");
            report
        });
        let Ok(report) = report else {
            panic!("ready: {report:?}");
        };
        assert_eq!(report.probes, 50);
        assert!(report.flooded > 0, "{report:?}");
    }

    #[test]
    fn a_probe_that_panics_stops_the_flood() {
        let calls = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&calls);
        let rt = runtime();
        let run = rt.spawn(fairness(
            counting(&calls),
            2,
            move || seen.load(Ordering::SeqCst) > 0,
            Duration::from_secs(60),
            || async { panic!("a probe failed on purpose") },
            1,
        ));
        let failed = rt.block_on(run);
        assert!(failed.is_err_and(|e| e.is_panic()));
        // Aborted on the unwind: each task ends at its next poll, so at most one more call each,
        // where a running flood would count thousands.
        let (ended, later) = rt.block_on(async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let ended = calls.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(50)).await;
            (ended, calls.load(Ordering::SeqCst))
        });
        assert!(
            later <= ended + 2,
            "the flood stopped: {ended} then {later}"
        );
    }

    #[test]
    fn a_flood_that_never_gets_ready_is_refused_and_stopped() {
        let calls = Arc::new(AtomicU64::new(0));
        let report = runtime().block_on(async {
            let mut probed = 0;
            let report = fairness(
                counting(&calls),
                2,
                || false,
                Duration::from_millis(20),
                || {
                    probed += 1;
                    std::future::ready(())
                },
                5,
            )
            .await;
            let ended = calls.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert_eq!(calls.load(Ordering::SeqCst), ended, "the flood stopped");
            assert_eq!(probed, 0, "no probe ran");
            report
        });
        let Err(not_ready) = report else {
            panic!("never ready: {report:?}");
        };
        assert!(
            not_ready.to_string().contains("never pressed"),
            "{not_ready}"
        );
    }
}
