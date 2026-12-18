//! Health checks for load balancers and orchestrators; they need no tenant and no sign-in, so their
//! answers say only what any caller may know and their cost does not grow with the probes
//! (docs/decisions.md 8 "Readiness"; CLAUDE.md rules 17 and 18).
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
//! `ZN_READY_CACHE_MS` (1 s) of the last ping pair reads its verdict, and probes arriving while a
//! pair is out wait for it instead of sending their own (single flight). A probe flood sends at most
//! one pair per interval; the in-memory checks are read by every probe, so a stale view or an unsafe
//! pool shows at once.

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
}

impl Default for Ready {
    fn default() -> Self {
        Self {
            every: AtomicU64::new(millis(DEFAULT_READY_CACHE)),
            last: tokio::sync::Mutex::new(None),
            probes: AtomicU64::new(0),
            pings: AtomicU64::new(0),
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

    /// Whether the request pool and the control connection answer: the last pair's verdict while it
    /// is younger than the interval, else one new pair, sent by the first probe to ask while the
    /// others wait for it. A failed pair is logged once, with its reason.
    async fn pinged(&self, state: &AppState) -> bool {
        let mut last = self.last.lock().await;
        if let Some((at, verdict)) = last.as_ref()
            && at.elapsed() < self.every()
        {
            return verdict.is_ok();
        }
        self.pings.fetch_add(1, Ordering::Relaxed);
        let verdict = match state.db().ping().await {
            Ok(()) => state.control().ping().await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = &verdict {
            tracing::warn!(code = code::UNAVAILABLE, error = %e, "not ready: the database does not answer");
        }
        let ok = verdict.is_ok();
        *last = Some((Instant::now(), verdict));
        ok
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
}
