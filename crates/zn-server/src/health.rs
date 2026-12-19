//! Health checks for load balancers and orchestrators; they need no tenant and no sign-in, so their
//! answers say only what any caller may know and their cost does not grow with the probes
//! (docs/decisions.md 8 "Readiness is cheap"; CLAUDE.md rules 17 and 18).
//!
//! - `GET /health/live`: the process answers (`200 {"status": "live"}`).
//! - `GET /health/ready`: `200 {"status": "ready"}` when one pooled reader and the control
//!   connection answer, the background session probe has not marked the pool unsafe, and neither the
//!   held tenants' view ([`crate::holds`]) nor the suspended tenants' view ([`crate::suspended`]) is
//!   stale (its last refresh failed and it is older than [`crate::holds::STALE_INTERVALS`] refresh
//!   intervals); otherwise `503 {"code": "ZN-H420", "message": "not ready"}`. Ready but with a
//!   partitioned framework table short of a partition for next month ([`crate::partitions`]), it
//!   answers `200 {"status": "degraded"}`: a shortage hits every instance at once, so a `503` would
//!   take them all out of rotation together; the headroom gauge alerts instead (docs/decisions.md
//!   7.7). Why a process is degraded or not ready goes to the log only, never to the answer.
//!
//! The pings are the only part that leaves the process, and the control connection is one client
//! shared with every host lookup, so they are shared too ([`Ready`]): every probe within
//! `ZN_READY_CACHE_MS` (1 s) of the last ping pair reads its verdict, good or failed, and probes
//! arriving while a pair is out wait for it instead of sending their own (single flight). A pair
//! that has not answered within `ZN_READY_PING_MS` (the point statement timeout plus 1 s) is a
//! failed verdict (its bound, rule 18): the pool's ping rides a reader behind point reads that may
//! each run up to their statement timeout, so a deadline below it would fail every instance's probe
//! together under shared load. A probe flood sends at most one pair per interval; the in-memory
//! checks are read by every probe, so a stale view or an unsafe pool shows at once.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::json;

use crate::error::{ApiError, code, json as respond};
use crate::state::AppState;

/// How long a ping verdict serves every probe when `ZN_READY_CACHE_MS` is not set.
pub const DEFAULT_READY_CACHE: Duration = Duration::from_secs(1);
/// How long a ping pair may take when `ZN_READY_PING_MS` is not set: the default point statement
/// timeout (2 s) plus 1 s, the value `config::ready_ping` derives at the defaults (its test pins
/// 3,000 ms; change both together).
pub const DEFAULT_READY_PING: Duration = Duration::from_secs(3);

pub async fn live() -> Response {
    respond(StatusCode::OK, &json!({"status": "live"}))
}

/// The readiness verdict shared by every probe of a process: the last ping pair's result and when it
/// was taken, behind an async lock that makes concurrent probes wait for one pair.
#[derive(Debug)]
pub struct Ready {
    /// `ZN_READY_CACHE_MS` in milliseconds.
    every: AtomicU64,
    /// The last ping pair: when it ended and whether both answered (the error text for the log).
    last: tokio::sync::Mutex<Option<(Instant, Result<(), String>)>>,
    probes: AtomicU64,
    pings: AtomicU64,
    /// `ZN_READY_PING_MS` in milliseconds.
    deadline: AtomicU64,
}

impl Default for Ready {
    fn default() -> Self {
        Self {
            every: AtomicU64::new(millis(DEFAULT_READY_CACHE)),
            last: tokio::sync::Mutex::new(None),
            probes: AtomicU64::new(0),
            pings: AtomicU64::new(0),
            deadline: AtomicU64::new(millis(DEFAULT_READY_PING)),
        }
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// What readiness probes did since start ([`AppState::ready_stats`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadyStats {
    /// Probes answered.
    pub probes: u64,
    /// Ping pairs sent (the request pool's and the control connection's): at most one per
    /// `ZN_READY_CACHE_MS`, whatever the probes.
    pub pings: u64,
}

impl Ready {
    /// Sets `ZN_READY_CACHE_MS` ([`crate::config::Config::ready_cache`]); the server's start does,
    /// before the listener.
    pub fn set_every(&self, every: Duration) {
        self.every.store(millis(every), Ordering::Relaxed);
    }

    fn every(&self) -> Duration {
        Duration::from_millis(self.every.load(Ordering::Relaxed))
    }

    /// The counts now.
    #[must_use]
    pub fn stats(&self) -> ReadyStats {
        ReadyStats {
            probes: self.probes.load(Ordering::Relaxed),
            pings: self.pings.load(Ordering::Relaxed),
        }
    }

    /// Whether the request pool and the control connection answer ([`Ready::verdict`] of their
    /// ping pair).
    async fn pinged(&self, state: &AppState) -> bool {
        self.verdict(async || match state.db().ping().await {
            Ok(()) => state.control().ping().await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        })
        .await
    }

    /// The last verdict of `ping` while it is younger than the interval, else one new run of it,
    /// made by the first probe to ask while the others wait for it (single flight). A run that has
    /// not answered within the deadline (`ZN_READY_PING_MS`) is a failed verdict, so a hung
    /// connection never holds the probes past it, and a failed verdict is shared like a good one: a
    /// burst sends one failed pair, never one each in turn. A failure is logged once per run, with
    /// its reason.
    async fn verdict(&self, ping: impl AsyncFnOnce() -> Result<(), String>) -> bool {
        let mut last = self.last.lock().await;
        let every = self.every();
        if let Some((at, verdict)) = last.as_ref()
            && at.elapsed() < every
        {
            return verdict.is_ok();
        }
        self.pings.fetch_add(1, Ordering::Relaxed);
        let deadline = self.deadline();
        let verdict = match tokio::time::timeout(deadline, ping()).await {
            Ok(verdict) => verdict,
            Err(_) => Err(format!(
                "the ping pair did not answer within ZN_READY_PING_MS ({} ms)",
                deadline.as_millis()
            )),
        };
        if let Err(e) = &verdict {
            tracing::warn!(code = code::UNAVAILABLE, error = %e, "not ready: the database does not answer");
        }
        let ok = verdict.is_ok();
        *last = Some((Instant::now(), verdict));
        ok
    }

    /// Sets `ZN_READY_PING_MS` ([`crate::config::Config::ready_ping`]); the server's start does,
    /// before the listener.
    pub fn set_deadline(&self, deadline: Duration) {
        self.deadline.store(millis(deadline), Ordering::Relaxed);
    }

    fn deadline(&self) -> Duration {
        Duration::from_millis(self.deadline.load(Ordering::Relaxed))
    }
}

/// Why a process is not ready, for the log; the answer says only "not ready".
fn unready(state: &AppState) -> Option<&'static str> {
    if state.hold_watch().stale() {
        // Logged by the refresh when it turned stale (docs/decisions.md 7.1 "Held tenants listed
        // across tenants"): out of rotation rather than serving on an old view.
        Some("the held tenants could not be read")
    } else if state.suspended_watch().stale() {
        Some("the suspended tenants could not be read")
    } else if state.is_unsafe() {
        // Logged by the session probe that found it.
        Some("the pool was found unsafe")
    } else {
        None
    }
}

pub async fn ready(State(state): State<AppState>) -> Response {
    let gate = state.ready();
    gate.probes.fetch_add(1, Ordering::Relaxed);
    let ok = match unready(&state) {
        Some(why) => {
            tracing::debug!(why, "not ready");
            false
        }
        None => gate.pinged(&state).await,
    };
    if !ok {
        let body = ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            code::UNAVAILABLE,
            "not ready",
        )
        .body();
        return respond(StatusCode::SERVICE_UNAVAILABLE, &body);
    }
    if state.headroom().degraded() {
        // The headroom refresh logs the shortage and what fixes it; the gauge alerts.
        return respond(StatusCode::OK, &json!({"status": "degraded"}));
    }
    respond(StatusCode::OK, &json!({"status": "ready"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interval_is_set_and_counted_in_milliseconds() {
        let r = Ready::default();
        assert_eq!(r.every(), DEFAULT_READY_CACHE);
        r.set_every(Duration::from_millis(100));
        assert_eq!(r.every(), Duration::from_millis(100));
        r.set_every(Duration::MAX);
        assert_eq!(r.every(), Duration::from_millis(u64::MAX));
        assert_eq!(r.stats(), ReadyStats::default());
    }

    /// A ping that counts its runs and answers `answer`, or never when `None`.
    fn counted(
        runs: &AtomicU64,
        answer: Option<Result<(), String>>,
    ) -> impl AsyncFnOnce() -> Result<(), String> + '_ {
        async move || {
            runs.fetch_add(1, Ordering::Relaxed);
            match answer {
                Some(a) => a,
                None => std::future::pending().await,
            }
        }
    }

    #[tokio::test]
    async fn a_burst_shares_one_failed_ping() {
        let r = Ready::default();
        r.set_every(Duration::from_secs(3600));
        let runs = AtomicU64::new(0);
        let failed = || r.verdict(counted(&runs, Some(Err("refused".to_owned()))));
        let burst = tokio::join!(failed(), failed(), failed(), failed(), failed());
        assert_eq!(burst, (false, false, false, false, false));
        assert_eq!(
            runs.load(Ordering::Relaxed),
            1,
            "one failed pair for the burst"
        );
        assert!(!failed().await, "the failure is cached for the interval");
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert_eq!(r.stats().pings, 1);
    }

    #[tokio::test]
    async fn a_ping_that_never_answers_fails_at_its_deadline_and_is_shared() {
        let r = Ready::default();
        // The shortest interval and deadline the settings allow; the hung ping is cut there.
        r.set_every(Duration::from_millis(100));
        r.set_deadline(Duration::from_millis(100));
        let runs = AtomicU64::new(0);
        let hung = || r.verdict(counted(&runs, None));
        let burst = tokio::join!(hung(), hung(), hung());
        assert_eq!(burst, (false, false, false));
        assert_eq!(
            runs.load(Ordering::Relaxed),
            1,
            "one hung pair for the burst"
        );
        // Past the interval a good pair is asked again and replaces the failed verdict.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(r.verdict(counted(&runs, Some(Ok(())))).await);
        assert_eq!(runs.load(Ordering::Relaxed), 2);
    }

    /// A pair slower than the interval but within the deadline is a good verdict: a ping queued
    /// behind a point read still inside its statement timeout never fails the probe (review
    /// 2026-12-19).
    #[tokio::test]
    async fn a_slow_ping_within_its_deadline_is_ready() {
        let r = Ready::default();
        r.set_every(Duration::from_millis(100));
        r.set_deadline(Duration::from_secs(60));
        let slow = async || {
            tokio::time::sleep(Duration::from_millis(300)).await;
            Ok(())
        };
        assert!(
            r.verdict(slow).await,
            "past the interval, within the deadline"
        );
        let d = Ready::default();
        assert_eq!(d.deadline(), DEFAULT_READY_PING);
        d.set_deadline(Duration::from_millis(250));
        assert_eq!(d.deadline(), Duration::from_millis(250));
    }
}
