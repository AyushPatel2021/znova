//! How a server ends (#1004): one [`Stop`] listens for SIGTERM and Ctrl-C from the first line of
//! [`crate::serve`] to its end, and [`Ended`] says how the run ended, so the binary gives the async
//! runtime what is left of one deadline (docs/decisions.md section 8 "Shutdown grace").
//!
//! A listener made anew for each wait loses a signal: once a process listened for a signal, the
//! operating system's default action never comes back, so a signal between two listeners does
//! nothing at all.

use std::time::{Duration, Instant};

use tokio::runtime::Runtime;

/// The least a stopped server gives the blocking work still running (a file step) when its requests
/// and jobs used the whole grace; never more than the grace itself.
const LAST_STEPS: Duration = Duration::from_secs(1);

/// SIGTERM and Ctrl-C, listened for from [`Stop::listen`] until it is dropped. A signal that comes
/// while nobody waits in [`Stop::recv`] is kept for the next call.
///
/// A stop during the start drops the start where it stands, whatever step it is in. Two steps hold
/// it up for a while:
/// - `zn_install::load_path` reads the module files on the async thread, so a signal is seen only
///   once they are read.
/// - Dropping a module logic pool joins its engine threads, each after the calls it holds. With
///   `ZN_MIGRATE_ON_START=on` a stop during the install's recomputes can therefore take up to those
///   calls' deadline (`ZN_INSTALL_COMPUTE_MS`, 1 s by default, up to 30 s).
pub struct Stop {
    /// `None` when it could not be listened for: that signal keeps its default action.
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    interrupt: Option<tokio::signal::unix::Signal>,
    /// Kept between two calls of [`Stop::recv`], since it listens from its first poll on.
    #[cfg(not(unix))]
    interrupt: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl Stop {
    /// Starts listening, before it returns. A signal that cannot be listened for is logged and keeps
    /// its default action.
    #[cfg(unix)]
    #[must_use]
    pub fn listen() -> Self {
        use tokio::signal::unix::{SignalKind, signal};
        let listen = |kind: SignalKind, name: &str| {
            signal(kind)
                .inspect_err(|e| {
                    tracing::warn!(
                        signal = name,
                        error = %e,
                        "cannot listen for this signal: it ends the process at once"
                    );
                })
                .ok()
        };
        Self {
            terminate: listen(SignalKind::terminate(), "SIGTERM"),
            interrupt: listen(SignalKind::interrupt(), "SIGINT"),
        }
    }

    /// Starts listening with the first [`Stop::recv`].
    #[cfg(not(unix))]
    #[must_use]
    pub fn listen() -> Self {
        Self {
            interrupt: Box::pin(async {
                if let Err(e) = tokio::signal::ctrl_c().await {
                    tracing::warn!(error = %e, "cannot listen for Ctrl-C: it ends the process at once");
                    std::future::pending::<()>().await;
                }
            }),
        }
    }

    /// Waits for either signal: when it was seen. Cancel safe: a call dropped before it answered
    /// loses no signal.
    #[cfg(unix)]
    pub async fn recv(&mut self) -> Instant {
        tokio::select! {
            () = next(&mut self.terminate) => {}
            () = next(&mut self.interrupt) => {}
        }
        Instant::now()
    }

    /// Waits for Ctrl-C: when it was seen. Cancel safe: a call dropped before it answered loses no
    /// signal. Not called again once it answered.
    #[cfg(not(unix))]
    pub async fn recv(&mut self) -> Instant {
        self.interrupt.as_mut().await;
        Instant::now()
    }
}

/// The next `signal`; never, when it is not listened for.
#[cfg(unix)]
async fn next(signal: &mut Option<tokio::signal::unix::Signal>) {
    let came = match signal {
        Some(signal) => signal.recv().await,
        None => None,
    };
    if came.is_none() {
        std::future::pending::<()>().await;
    }
}

/// How [`crate::serve`] ended, for [`Ended::close`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Stopped or refused during the start: nothing was served.
    Starting,
    /// A signal while serving: the requests in flight and the running jobs had their grace.
    Serving {
        /// When the signal was seen.
        signalled: Instant,
        /// `ZN_SHUTDOWN_GRACE_MS`.
        grace: Duration,
    },
}

impl Ended {
    /// Ends `runtime`. Dropping it instead would wait without a bound for the blocking work that has
    /// begun (module bundles being compiled, the breached list being read). That work is not waited
    /// for after a start that served nothing: nobody reads its result. After serving, it (a file
    /// step) has what is left of the grace, which counts from the signal, so the whole stop keeps to
    /// one deadline.
    ///
    /// Called outside the runtime, before the log queue is flushed, so after serving what its last
    /// tasks log is written too.
    pub fn close(self, runtime: Runtime) {
        match self {
            Self::Starting => runtime.shutdown_background(),
            Self::Serving { signalled, grace } => {
                runtime.shutdown_timeout(left(grace, signalled.elapsed()));
            }
        }
    }
}

/// What is left of `grace` once `gone` of it has passed, at least [`LAST_STEPS`] or the whole grace
/// when that is shorter.
fn left(grace: Duration, gone: Duration) -> Duration {
    grace.saturating_sub(gone).max(grace.min(LAST_STEPS))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: Duration = Duration::from_secs(15);

    #[test]
    fn what_is_left_counts_from_the_signal() {
        assert_eq!(left(GRACE, Duration::ZERO), GRACE);
        assert_eq!(left(GRACE, Duration::from_secs(5)), Duration::from_secs(10));
    }

    #[test]
    fn a_spent_grace_leaves_the_last_steps_a_second() {
        for gone in [14_500, 15_000, 60_000] {
            assert_eq!(left(GRACE, Duration::from_millis(gone)), LAST_STEPS);
        }
    }

    #[test]
    fn a_grace_under_a_second_is_never_passed() {
        let short = Duration::from_millis(300);
        assert_eq!(left(short, Duration::ZERO), short);
        assert_eq!(left(short, Duration::from_secs(9)), short);
        assert_eq!(left(Duration::ZERO, Duration::ZERO), Duration::ZERO);
        assert_eq!(left(Duration::ZERO, GRACE), Duration::ZERO);
    }

    /// Blocking work that never ends by itself: both ends return although it still runs.
    #[test]
    fn closing_waits_for_no_blocking_work_past_its_bound() -> std::io::Result<()> {
        let ends = [
            Ended::Starting,
            Ended::Serving {
                signalled: Instant::now(),
                grace: Duration::from_millis(20),
            },
        ];
        for ended in ends {
            let runtime = tokio::runtime::Builder::new_multi_thread().build()?;
            let (began, running) = std::sync::mpsc::channel();
            let (release, held) = std::sync::mpsc::channel::<()>();
            runtime.spawn_blocking(move || {
                let _ = began.send(());
                let _ = held.recv();
            });
            assert!(running.recv().is_ok(), "{ended:?}");
            ended.close(runtime);
            // Still waiting in `held`: nothing but this send ends it.
            assert!(release.send(()).is_ok(), "{ended:?}");
        }
        Ok(())
    }
}
