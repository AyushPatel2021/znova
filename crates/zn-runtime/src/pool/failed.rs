//! Failed builds on one engine thread, backed off (#559; docs/decisions.md 2.1 "Failed builds back
//! off").
//!
//! A tenant's runtime is built on its engine thread at its first call, from bytecode whose trial
//! load passed. A build can still fail (a loaded host past `load_cpu`, an allocation the host
//! refuses, the runtime's memory limit). Before this, every later call for that (tenant, module)
//! built it again on the shared thread, taking engine time from every other tenant there (rule 18).
//! Now a failed build is remembered per (tenant, module) for a window that starts at
//! [`PoolConfig::first_build_window`] (1 s) and doubles with each failure in a row up to
//! [`PoolConfig::load_backoff`], less
//! up to a fifth of it at random so tenants that failed together try again apart. A call inside the
//! window is answered `logic.unavailable` at once, with no build, carrying the rest of the window
//! ([`LogicError::retry_after`]): never the build's own
//! `logic.timeout` or `logic.memory`, which would read as the call's batch being too big and halve
//! an install's recompute pages down to one row within the window. A successful build, a new
//! version of the module and a quiet window after the last one forget it.
//!
//! The thread owns its map, so no lock: each (tenant, module) lands on one thread. It holds at most
//! one entry per (tenant, module) that failed within the last two windows: the sweep drops the rest
//! once a tick, so it never grows with calls.
//!
//! [`PoolConfig::load_backoff`]: super::PoolConfig::load_backoff
//! [`PoolConfig::first_build_window`]: super::PoolConfig::first_build_window

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use super::{ModuleKey, Registered, unavailable};
use crate::error::LogicError;

struct Failure {
    /// The version that failed to build: a newer one is built at once. A weak pointer, so an
    /// uninstalled version's bytecode is never kept alive here, and its allocation, which the weak
    /// pointer keeps, is never reused by another version while the entry lives.
    registered: Weak<Registered>,
    /// What the failed build answered, named in the refusals.
    error: LogicError,
    /// The window of the last failure in a row (before its jitter), for the next to double.
    window: Duration,
    /// The window's end: calls before it are refused without a build.
    until: Instant,
}

/// One engine thread's failed builds.
pub(super) struct Failures {
    failed: HashMap<ModuleKey, Failure>,
    random: RandomState,
}

impl Failures {
    pub(super) fn new() -> Self {
        Self {
            failed: HashMap::new(),
            random: RandomState::new(),
        }
    }

    /// The refusal for a call at `now` that needs `key`'s runtime of `registered`, when its last
    /// build failed and its window has not ended; `None`: build it.
    pub(super) fn refusal(
        &mut self,
        key: &ModuleKey,
        registered: &Arc<Registered>,
        now: Instant,
    ) -> Option<LogicError> {
        let failure = self.failed.get(key)?;
        if !Weak::ptr_eq(&failure.registered, &Arc::downgrade(registered)) {
            // Another version since: it builds at once, and its failures count from the first.
            self.failed.remove(key);
            return None;
        }
        (now < failure.until).then(|| {
            let wait = failure.until.saturating_duration_since(now);
            unavailable(&format!(
                "the module's runtime failed to build on this engine thread ({}); the next build is \
                 tried in {} ms",
                failure.error.code.name(),
                wait.as_millis().max(1)
            ))
            .retry_in(wait)
        })
    }

    /// Records that `key`'s runtime of `registered` failed to build at `now` with `error`: refused for
    /// the next window, `first` after no failure in a row, at most `cap`.
    pub(super) fn failed(
        &mut self,
        key: &ModuleKey,
        registered: &Arc<Registered>,
        error: &LogicError,
        (now, (first, cap)): (Instant, (Duration, Duration)),
    ) {
        let weak = Arc::downgrade(registered);
        let previous = self
            .failed
            .get(key)
            .filter(|f| Weak::ptr_eq(&f.registered, &weak))
            .map(|f| f.window);
        let window = next_window(previous, first, cap);
        let jitter = self.jitter(key, now, window);
        let until = now
            .checked_add(window.saturating_sub(jitter))
            .unwrap_or(now);
        self.failed.insert(
            key.clone(),
            Failure {
                registered: weak,
                error: error.clone(),
                window,
                until,
            },
        );
    }

    /// Forgets `key`'s failures: its runtime built.
    pub(super) fn built(&mut self, key: &ModuleKey) {
        self.failed.remove(key);
    }

    /// Drops the failures whose window ended a whole window ago (the next build of those starts
    /// from the first window again) or whose version is gone. Once a tick.
    pub(super) fn prune(&mut self, now: Instant) {
        self.failed.retain(|_, f| {
            f.registered.strong_count() > 0
                && f.until
                    .checked_add(f.window)
                    .is_some_and(|quiet| now < quiet)
        });
    }

    /// The failures remembered now.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.failed.len()
    }

    /// Up to a fifth of `window`, at random per (key, instant).
    fn jitter(&self, key: &ModuleKey, now: Instant, window: Duration) -> Duration {
        let span = u64::try_from((window / 5).as_nanos()).unwrap_or(u64::MAX);
        if span == 0 {
            return Duration::ZERO;
        }
        Duration::from_nanos(self.random.hash_one((key, now)) % span)
    }
}

/// The window after a failure whose previous failure in a row got `previous` (`None`: the first,
/// which gets `first`), at most `cap`.
pub(super) fn next_window(previous: Option<Duration>, first: Duration, cap: Duration) -> Duration {
    previous.map_or(first, |p| p.saturating_mul(2)).min(cap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Bytecode;
    use crate::error::LogicCode;

    fn registered(version: &str) -> Arc<Registered> {
        Arc::new(Registered {
            version: version.to_owned(),
            code: Bytecode::new("test", "logic/m.ts", vec![1]),
        })
    }

    fn timeout() -> LogicError {
        LogicError::new(LogicCode::Timeout, "the build ran past load_cpu")
    }

    const CAP: Duration = Duration::from_secs(30);
    const FIRST_WINDOW: Duration = super::super::config::FIRST_BUILD_WINDOW;
    /// The default windows: 1 s first, 30 s at most.
    const WINDOWS: (Duration, Duration) = (FIRST_WINDOW, CAP);

    #[test]
    fn windows_double_from_one_second_to_the_cap() {
        let mut w = None;
        let mut seen = Vec::new();
        for _ in 0..7 {
            let next = next_window(w, FIRST_WINDOW, CAP);
            seen.push(next.as_secs());
            w = Some(next);
        }
        assert_eq!(seen, [1, 2, 4, 8, 16, 30, 30]);
        // The cap at its limits: 1 ms holds every window at 1 ms, one hour lets them grow to it.
        assert_eq!(
            next_window(None, FIRST_WINDOW, Duration::from_millis(1)),
            Duration::from_millis(1)
        );
        let hour = super::super::MAX_LOAD_BACKOFF;
        assert_eq!(next_window(Some(hour), FIRST_WINDOW, hour), hour);
        // The first window at its limits: 1 ms doubles from there, one hour is the cap at once.
        let ms = Duration::from_millis(1);
        assert_eq!(next_window(None, ms, CAP), ms);
        assert_eq!(next_window(Some(ms), ms, CAP), ms * 2);
        assert_eq!(next_window(None, hour, CAP), CAP);
        assert_eq!(next_window(None, hour, hour), hour);
        assert_eq!(
            next_window(Some(Duration::MAX), FIRST_WINDOW, hour),
            hour,
            "never overflows"
        );
    }

    #[test]
    fn a_failed_build_is_refused_unavailable_inside_its_window_and_built_after() {
        let (key, r) = (ModuleKey::new(1, "m"), registered("1.0.0"));
        let mut f = Failures::new();
        let t0 = Instant::now();
        assert!(f.refusal(&key, &r, t0).is_none(), "never failed: build");
        f.failed(&key, &r, &timeout(), (t0, WINDOWS));
        let refused = f.refusal(&key, &r, t0).map(|e| (e.code, e.message.clone()));
        let Some((code, message)) = refused else {
            panic!("refused inside the window");
        };
        assert_eq!(
            code,
            LogicCode::Unavailable,
            "never the build's own timeout"
        );
        assert!(message.contains("logic.timeout"), "{message}");
        // It carries the rest of its window: at most the window, more than its jittered part.
        let wait = f.refusal(&key, &r, t0).and_then(|e| e.retry_after());
        assert!(
            wait.is_some_and(|w| w >= FIRST_WINDOW * 4 / 5 && w <= FIRST_WINDOW),
            "{wait:?}"
        );
        let later = f
            .refusal(&key, &r, t0 + Duration::from_millis(500))
            .and_then(|e| e.retry_after());
        assert!(later.is_some_and(|w| w <= FIRST_WINDOW / 2), "{later:?}");
        // The window is 1 s less up to a fifth: refused before 800 ms, built from 1 s on.
        assert!(
            f.refusal(&key, &r, t0 + Duration::from_millis(799))
                .is_some()
        );
        assert!(f.refusal(&key, &r, t0 + FIRST_WINDOW).is_none());
        // Other tenants and modules on the thread build as before.
        assert!(f.refusal(&ModuleKey::new(2, "m"), &r, t0).is_none());
        assert!(f.refusal(&ModuleKey::new(1, "n"), &r, t0).is_none());
    }

    #[test]
    fn failures_in_a_row_double_the_window_and_a_build_forgets_them() {
        let (key, r) = (ModuleKey::new(1, "m"), registered("1.0.0"));
        let mut f = Failures::new();
        let mut now = Instant::now();
        for window in [1, 2, 4, 8] {
            f.failed(&key, &r, &timeout(), (now, WINDOWS));
            let w = Duration::from_secs(window);
            assert!(
                f.refusal(
                    &key,
                    &r,
                    now + (w * 4 / 5).saturating_sub(Duration::from_millis(1))
                )
                .is_some(),
                "{window}"
            );
            now += w;
            assert!(f.refusal(&key, &r, now).is_none(), "{window}");
        }
        f.built(&key);
        assert_eq!(f.len(), 0);
        f.failed(&key, &r, &timeout(), (now, WINDOWS));
        assert!(
            f.refusal(&key, &r, now + FIRST_WINDOW).is_none(),
            "from one second again"
        );
    }

    #[test]
    fn a_new_version_builds_at_once_and_counts_from_the_first_window() {
        let key = ModuleKey::new(1, "m");
        let (old, new) = (registered("1.0.0"), registered("1.1.0"));
        let mut f = Failures::new();
        let t0 = Instant::now();
        f.failed(&key, &old, &timeout(), (t0, WINDOWS));
        f.failed(&key, &old, &timeout(), (t0, WINDOWS));
        assert!(
            f.refusal(&key, &new, t0).is_none(),
            "another version builds"
        );
        assert_eq!(f.len(), 0);
        f.failed(&key, &old, &timeout(), (t0, WINDOWS));
        f.failed(&key, &new, &timeout(), (t0, WINDOWS));
        assert!(
            f.refusal(&key, &new, t0 + FIRST_WINDOW).is_none(),
            "its first window"
        );
    }

    #[test]
    fn the_sweep_keeps_a_failure_for_two_windows_and_drops_a_gone_version() {
        let mut f = Failures::new();
        let t0 = Instant::now();
        let r = registered("1.0.0");
        let (kept, gone) = (ModuleKey::new(1, "m"), ModuleKey::new(2, "m"));
        f.failed(&kept, &r, &timeout(), (t0, WINDOWS));
        let dropped = registered("0.9.0");
        f.failed(&gone, &dropped, &timeout(), (t0, WINDOWS));
        drop(dropped);
        f.prune(t0);
        assert_eq!(f.len(), 1, "an uninstalled version's failure goes");
        f.prune(t0 + FIRST_WINDOW * 4 / 5);
        assert_eq!(f.len(), 1, "inside its quiet window, the streak is kept");
        f.prune(t0 + FIRST_WINDOW * 2);
        assert_eq!(f.len(), 0, "a whole window quiet after the last: forgotten");
    }

    #[test]
    fn jitter_stays_within_a_fifth_of_the_window() {
        let f = Failures::new();
        let t0 = Instant::now();
        for n in 0..200u64 {
            let key = ModuleKey::new(i64::try_from(n).unwrap_or(0), "m");
            let j = f.jitter(&key, t0 + Duration::from_nanos(n), CAP);
            assert!(j < CAP / 5, "{j:?}");
        }
        assert_eq!(
            f.jitter(&ModuleKey::new(1, "m"), t0, Duration::from_nanos(4)),
            Duration::ZERO
        );
    }
}
