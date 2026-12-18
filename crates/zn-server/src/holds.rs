//! The held tenants while serving (docs/decisions.md 7.1 "Held tenants listed across tenants",
//! section 5 "Shipped data"): the admission view ([`crate::admission`]) is read at start and then
//! refreshed every `ZN_HOLDS_REFRESH_MS` (5 s, jittered), so a hold an install run makes while this
//! process serves (`zn migrate`, the normal path since migrations left the start) refuses the tenant
//! on every channel, and a tenant whose hold a run deleted is admitted again, without a restart
//! (CLAUDE.md rule 19). The HTTP layer and the job worker read the same view through
//! [`crate::admission::tenant_admission`], so both see a refresh at once.
//!
//! - [`read`]: the ids of every held tenant through the cross-tenant listing `zn_held_tenants`
//!   (tenant ids only, CLAUDE.md rule 8): one statement per page of
//!   [`zn_sql::across::MAX_HELD_LIMIT`] held tenants, so one statement whatever the number of
//!   tenants while fewer than 10,000 are held (a full page asks once more). The start reads it too.
//! - [`refresh`]: one read under a deadline (the interval, so a refresh never overlaps the next),
//!   swapped in whole with [`AppState::replace_holds`]. A failed read (`ZN-H505`, logged) keeps the
//!   last view: it never admits everyone on an error. When the last refresh failed and the view is
//!   older than [`STALE_INTERVALS`] intervals (60 s at the default), the view is stale and readiness
//!   answers `503` until a read succeeds, so the orchestrator takes the process out of rotation
//!   instead of serving on an old view; a brief saturation of the reader lane does not take every
//!   instance down at once. Requests that still reach it are admitted against the last view.
//! - [`watch`]: the background loop, started once nothing can fail before serving.
//! - [`Watch`]: the counts the operator listener reads ([`crate::metrics::Tenants`]): refreshes by
//!   result, the failures in a row, and the age of the view.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use zn_install::Hold;
use zn_sql::across::MAX_HELD_LIMIT;
use zn_sql::query::TenantId;
use zn_sql::{Db, DbError};

use crate::admission::Holds;
use crate::error::code;
use crate::state::AppState;

/// Refresh intervals a view may age while its refreshes fail before it is stale and readiness
/// answers `503` (12: a minute at the default 5 s). Derived from the interval, so a slower refresh
/// tolerates a longer gap; long enough that a reader lane saturated for some seconds, which every
/// instance may see at once, does not take them all out of rotation together.
pub const STALE_INTERVALS: u32 = 12;

/// The message of a hold the listing found: the listing carries the tenant id only (never the
/// install error's code or text, which may name records), and the operator's commands show them.
pub const LISTED: &str =
    "listed by the server, which reads the tenant id only; zn tenant token shows the install error";

/// The ids of every held tenant, in tenant order, one statement per page of [`MAX_HELD_LIMIT`]: one
/// statement while fewer are held, two from exactly [`MAX_HELD_LIMIT`] (a full page asks again).
///
/// # Errors
/// The database error of a page (`ZN-S320`, `ZN-S321`, `ZN-S322`, a statement timeout).
pub async fn read(db: &Db) -> Result<Vec<TenantId>, DbError> {
    let mut held = Vec::new();
    let mut after = None;
    loop {
        let page = db.held_tenants(after, MAX_HELD_LIMIT).await?;
        let full = page.len() >= MAX_HELD_LIMIT as usize;
        after = page.last().copied();
        held.extend(page);
        if !full {
            return Ok(held);
        }
    }
}

/// The hold of a tenant the listing found: no code (the listing has none) and [`LISTED`].
#[must_use]
pub fn listed(tenant: TenantId) -> Hold {
    Hold {
        tenant,
        code: String::new(),
        message: LISTED.to_owned(),
    }
}

/// What a refresh changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    /// Tenants held now that were not.
    pub held: Vec<TenantId>,
    /// Tenants held before and no longer: admitted again.
    pub admitted: Vec<TenantId>,
}

impl Change {
    /// Whether nothing changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty() && self.admitted.is_empty()
    }
}

/// The view after `listed`, given the `previous` one: a tenant still held keeps its earlier hold
/// (with the code and message of an install run, when the start read them from one); the change
/// says what is new. Every listed tenant is kept, also a hold row whose tenant is no longer in the
/// control list (the start leaves those out, since it counts held tenants against the list; a
/// refresh reads no list): such a tenant has no host, so it is never asked for, and shows only in
/// `zn_tenants_held` and one "tenant held" line.
#[must_use]
pub fn merge(previous: &Holds, listed: Vec<TenantId>) -> (Holds, Change) {
    let mut change = Change::default();
    let mut now = Vec::with_capacity(listed.len());
    for tenant in listed {
        if let Some(before) = previous.get(tenant) {
            now.push(before.clone());
        } else {
            change.held.push(tenant);
            now.push(self::listed(tenant));
        }
    }
    let holds = Holds::listed(now);
    change.admitted = previous
        .iter()
        .filter(|h| holds.get(h.tenant).is_none())
        .map(|h| h.tenant)
        .collect();
    change.admitted.sort_unstable_by_key(|t| t.0);
    (holds, change)
}

/// Why a refresh kept the last view (`ZN-H505`).
#[derive(Debug)]
pub enum Failed {
    /// The listing failed.
    Db(DbError),
    /// It did not answer within the deadline.
    Timeout(Duration),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = code::HOLDS_UNREAD;
        match self {
            Self::Db(e) => write!(
                f,
                "{code}: the held tenants could not be read ({e}); the last view stays"
            ),
            Self::Timeout(d) => write!(
                f,
                "{code}: the held tenants were not read within {} ms; the last view stays",
                d.as_millis()
            ),
        }
    }
}

impl std::error::Error for Failed {}

/// One refresh: [`read`] within `deadline`, then the view swapped in whole and what changed logged
/// (a new hold as an error, an admitted tenant as info). A failure keeps the last view, is counted
/// and logged (`ZN-H505`); a view gone stale ([`Watch::stale`]) logs an error once.
///
/// # Errors
/// [`Failed`] when the read failed or ran past `deadline`; the view is unchanged.
pub async fn refresh(state: &AppState, deadline: Duration) -> Result<Change, Failed> {
    let read = match tokio::time::timeout(deadline, read(state.db())).await {
        Ok(Ok(held)) => Ok(held),
        Ok(Err(e)) => Err(Failed::Db(e)),
        Err(_) => Err(Failed::Timeout(deadline)),
    };
    let watch = state.hold_watch();
    match read {
        Ok(held) => {
            let was_stale = watch.stale();
            let (holds, change) = merge(&state.holds(), held);
            state.replace_holds(holds);
            let failed = watch.succeeded();
            if was_stale {
                tracing::info!(failed, "the held tenants were read again: ready");
            }
            note(&change);
            Ok(change)
        }
        Err(e) => {
            let was_stale = watch.stale();
            let failing = watch.failed();
            tracing::warn!(code = code::HOLDS_UNREAD, failing, error = %e, "hold refresh failed");
            if watch.stale() && !was_stale {
                tracing::error!(
                    code = code::HOLDS_UNREAD,
                    failing,
                    "the held tenants could not be read for {STALE_INTERVALS} refresh intervals: \
                     not ready until a refresh succeeds"
                );
            }
            Err(e)
        }
    }
}

fn note(change: &Change) {
    for t in &change.held {
        tracing::error!(
            tenant = t.0,
            "tenant held: refused on every channel until an install run moves it"
        );
    }
    for t in &change.admitted {
        tracing::info!(tenant = t.0, "tenant no longer held: admitted again");
    }
}

/// The pause before the next refresh: `every` jittered by a fifth either way.
#[must_use]
pub fn pause(every: Duration) -> Duration {
    every.saturating_sub(every / 5) + zn_sql::db::jitter(every * 2 / 5)
}

/// Refreshes the view of `state` every `every` (jittered, [`pause`]), each within `every`, until
/// aborted; the view turns stale after [`STALE_INTERVALS`] of them without a success.
#[must_use]
pub fn watch(state: AppState, every: Duration) -> JoinHandle<()> {
    state.hold_watch().set_interval(every);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(pause(every)).await;
            // Counted and logged inside; the loop goes on either way.
            let _ = refresh(&state, every).await;
        }
    })
}

/// The refresh counts of a process, read by the operator listener.
#[derive(Debug)]
pub struct Watch {
    /// When the view was first read (the start's read, just before the state was built).
    born: Instant,
    /// Milliseconds after `born` of the last successful read.
    read_at: AtomicU64,
    /// The refresh interval in milliseconds, 0 until [`watch`] runs (a view never refreshed is never
    /// stale: an in-process tool or a test).
    interval: AtomicU64,
    refreshes: AtomicU64,
    failures: AtomicU64,
    /// Failures since the last success.
    failing: AtomicU32,
}

/// [`AppState::hold_stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldStats {
    /// Tenants held in the view now.
    pub held: usize,
    /// Refreshes that read the view.
    pub refreshes: u64,
    /// Refreshes that failed and kept the last view.
    pub failures: u64,
    /// Failures since the last success.
    pub failing: u32,
    /// Time since the view was last read (by the start or a refresh).
    pub age: Duration,
}

impl Default for Watch {
    fn default() -> Self {
        Self::new()
    }
}

impl Watch {
    /// A view read now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            born: Instant::now(),
            read_at: AtomicU64::new(0),
            interval: AtomicU64::new(0),
            refreshes: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            failing: AtomicU32::new(0),
        }
    }

    /// The refresh interval the staleness is measured in ([`watch`] sets it).
    pub fn set_interval(&self, every: Duration) {
        let ms = u64::try_from(every.as_millis()).unwrap_or(u64::MAX);
        self.interval.store(ms, Ordering::Relaxed);
    }

    /// Counts a successful refresh; returns the failures in a row it ends.
    pub(crate) fn succeeded(&self) -> u32 {
        let ms = u64::try_from(self.born.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.read_at.store(ms, Ordering::Relaxed);
        self.refreshes.fetch_add(1, Ordering::Relaxed);
        self.failing.swap(0, Ordering::Relaxed)
    }

    /// Counts a failed refresh; returns the failures in a row now.
    pub(crate) fn failed(&self) -> u32 {
        self.failures.fetch_add(1, Ordering::Relaxed);
        self.failing
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1)
    }

    fn age(&self) -> Duration {
        let read_at = Duration::from_millis(self.read_at.load(Ordering::Relaxed));
        self.born.elapsed().saturating_sub(read_at)
    }

    /// Whether the view is stale: the last refresh failed and the view is older than
    /// [`STALE_INTERVALS`] refresh intervals. A success ends it at once.
    #[must_use]
    pub fn stale(&self) -> bool {
        let interval = self.interval.load(Ordering::Relaxed);
        self.failing.load(Ordering::Relaxed) > 0
            && interval > 0
            && self.age() > Duration::from_millis(interval).saturating_mul(STALE_INTERVALS)
    }

    /// The counts now, with `held` tenants in the view.
    #[must_use]
    pub(crate) fn counts(&self, held: usize) -> HoldStats {
        HoldStats {
            held,
            refreshes: self.refreshes.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            failing: self.failing.load(Ordering::Relaxed),
            age: self.age(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold(tenant: i64, code: &str, message: &str) -> Hold {
        Hold {
            tenant: TenantId(tenant),
            code: code.into(),
            message: message.into(),
        }
    }

    fn ids(ids: &[i64]) -> Vec<TenantId> {
        ids.iter().copied().map(TenantId).collect()
    }

    #[test]
    fn a_listed_hold_carries_no_code() {
        assert_eq!(listed(TenantId(4)), hold(4, "", LISTED));
    }

    #[test]
    fn a_merge_keeps_known_holds_and_says_what_changed() {
        let previous = Holds::new(
            vec![
                hold(1, "ZN-M090", "from the run"),
                hold(2, "ZN-M089", "from the run"),
            ],
            5,
        );
        let (now, change) = merge(&previous, ids(&[1, 4]));
        assert_eq!(
            now.get(TenantId(1)),
            Some(&hold(1, "ZN-M090", "from the run")),
            "a hold still listed keeps what the run said"
        );
        assert_eq!(now.get(TenantId(2)), None, "deleted by a run");
        assert_eq!(now.get(TenantId(4)), Some(&listed(TenantId(4))));
        assert_eq!(now.len(), 2);
        assert!(!now.every_tenant(), "a refresh counts no tenants");
        assert_eq!(
            change,
            Change {
                held: ids(&[4]),
                admitted: ids(&[2]),
            }
        );
        let (again, nothing) = merge(&now, ids(&[1, 4]));
        assert!(nothing.is_empty(), "{nothing:?}");
        assert_eq!(again, now);
        let (empty, all_gone) = merge(&now, vec![]);
        assert!(empty.is_empty());
        assert_eq!(all_gone.admitted, ids(&[1, 4]));
    }

    #[test]
    fn a_view_is_stale_only_after_failures_past_its_intervals_and_never_unwatched() {
        let w = Watch::new();
        assert_eq!(w.failed(), 1);
        assert!(!w.stale(), "never refreshed by a watch: never stale");
        w.set_interval(Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(5 * u64::from(STALE_INTERVALS)));
        assert!(w.stale(), "a failure and a view older than its intervals");
        assert_eq!(w.succeeded(), 1, "the run it ends");
        assert!(!w.stale(), "a success ends it, whatever the age");
        w.set_interval(Duration::from_secs(3600));
        assert_eq!(w.failed(), 1);
        assert!(!w.stale(), "a failure within its intervals");
        let s = w.counts(2);
        assert_eq!((s.held, s.refreshes, s.failures, s.failing), (2, 1, 2, 1));
    }

    #[test]
    fn a_pause_is_the_interval_give_or_take_a_fifth() {
        for every in [
            Duration::from_secs(1),
            Duration::from_secs(5),
            Duration::from_secs(600),
        ] {
            for _ in 0..100 {
                let p = pause(every);
                assert!(
                    p >= every * 4 / 5 && p <= every * 6 / 5,
                    "{p:?} of {every:?}"
                );
            }
        }
    }

    #[test]
    fn a_failure_names_its_code_and_keeps_the_view() {
        let late = Failed::Timeout(Duration::from_millis(5000)).to_string();
        assert_eq!(
            late,
            "ZN-H505: the held tenants were not read within 5000 ms; the last view stays"
        );
        let db = Failed::Db(DbError::Connect("refused".into())).to_string();
        assert!(
            db.starts_with("ZN-H505: the held tenants could not be read ("),
            "{db}"
        );
        assert!(db.ends_with("); the last view stays"), "{db}");
    }
}
