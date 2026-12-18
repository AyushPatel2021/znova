//! The held tenants while serving (docs/decisions.md 7.1 "Held tenants listed across tenants",
//! section 5 "Shipped data"): the admission view ([`crate::admission`]) is read at start and then
//! refreshed every `ZN_HOLDS_REFRESH_MS` (5 s, jittered), so a hold an install run makes while this
//! process serves (`zn migrate`, the normal path since migrations left the start) refuses the tenant
//! on every channel, and a tenant whose hold a run removed is admitted again, without a restart
//! (CLAUDE.md rule 19). The HTTP layer and the job worker read the same view through
//! [`crate::admission::tenant_admission`], so both see a refresh at once.
//!
//! - [`read`]: every held tenant through the cross-tenant listing `zn_held_tenants` (tenant ids and
//!   code numbers only, decisions 7.1): one statement per page of
//!   [`zn_sql::across::MAX_HELD_LIMIT`] held tenants, so one statement whatever the number of
//!   tenants unless more than 10,000 are held. The start reads it too.
//! - [`refresh`]: one read under a deadline (the interval, so a refresh never overlaps the next),
//!   swapped in whole with [`AppState::replace_holds`]. A failed read (`ZN-H505`, logged) keeps the
//!   last view: it never admits everyone on an error. After [`STALE_AFTER`] failures in a row the
//!   view is stale and readiness answers `503` until a read succeeds, so the orchestrator takes the
//!   process out of rotation instead of serving on an old view; requests that still reach it are
//!   admitted against the last view read.
//! - [`watch`]: the background loop, started once nothing can fail before serving.
//! - [`Watch`]: the counts the operator listener reads ([`crate::metrics::Tenants`]): refreshes by
//!   result, the failures in a row, and the age of the view.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use zn_install::Hold;
use zn_sql::across::{HeldTenant, MAX_HELD_LIMIT};
use zn_sql::query::TenantId;
use zn_sql::{Db, DbError};

use crate::admission::Holds;
use crate::error::code;
use crate::state::AppState;

/// Failed refreshes in a row after which the view is stale: readiness answers `503` until a refresh
/// succeeds (3: about 15 s at the default interval).
pub const STALE_AFTER: u32 = 3;

/// The message of a hold the listing found: the listing carries the code only (never the install
/// error's text, which may name records), and the operator's commands show the text.
pub const LISTED: &str =
    "listed by the server, which reads the code only; zn tenant token shows the install error";

/// The code of a hold row whose code has another shape (the tenant is held all the same): the
/// install executor's "a row this crate did not write".
pub const ODD_CODE: &str = "ZN-M079";

/// Every held tenant, in tenant order, one statement per page of [`MAX_HELD_LIMIT`] (one statement
/// while fewer are held). Each hold carries its code and [`LISTED`] as its message.
///
/// # Errors
/// The database error of a page (`ZN-S320`, `ZN-S321`, `ZN-S322`, a statement timeout).
pub async fn read(db: &Db) -> Result<Vec<Hold>, DbError> {
    let mut held = Vec::new();
    let mut after = None;
    loop {
        let page = db.held_tenants(after, MAX_HELD_LIMIT).await?;
        let full = page.len() >= MAX_HELD_LIMIT as usize;
        after = page.last().map(|h| h.tenant);
        held.extend(page.iter().map(listed));
        if !full {
            return Ok(held);
        }
    }
}

fn listed(h: &HeldTenant) -> Hold {
    Hold {
        tenant: h.tenant,
        code: h.code_text().unwrap_or_else(|| ODD_CODE.to_owned()),
        message: LISTED.to_owned(),
    }
}

/// What a refresh changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    /// Tenants held now that were not, or held for another code.
    pub held: Vec<Hold>,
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

/// The view after `listed`, given the `previous` one: a tenant still held for the same code keeps
/// its earlier hold (and its message, when the start read it from the install run); the change
/// says what is new.
#[must_use]
pub fn merge(previous: &Holds, listed: Vec<Hold>) -> (Holds, Change) {
    let mut change = Change::default();
    let mut now = Vec::with_capacity(listed.len());
    for hold in listed {
        match previous.get(hold.tenant) {
            Some(before) if before.code == hold.code => now.push(before.clone()),
            _ => {
                change.held.push(hold.clone());
                now.push(hold);
            }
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
/// and logged (`ZN-H505`), and the [`STALE_AFTER`]th in a row says the process is not ready.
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
            let (holds, change) = merge(&state.holds(), held);
            state.replace_holds(holds);
            let failing = watch.succeeded();
            if failing >= STALE_AFTER {
                tracing::info!(failed = failing, "the held tenants were read again: ready");
            }
            note(&change);
            Ok(change)
        }
        Err(e) => {
            let failing = watch.failed();
            tracing::warn!(code = code::HOLDS_UNREAD, failing, error = %e, "hold refresh failed");
            if failing == STALE_AFTER {
                tracing::error!(
                    code = code::HOLDS_UNREAD,
                    failing,
                    "the held tenants could not be read {failing} times in a row: not ready until a \
                     refresh succeeds"
                );
            }
            Err(e)
        }
    }
}

fn note(change: &Change) {
    for h in &change.held {
        tracing::error!(
            tenant = h.tenant.0,
            code = %h.code,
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
/// aborted.
#[must_use]
pub fn watch(state: AppState, every: Duration) -> JoinHandle<()> {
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
    /// Failures since the last success ([`STALE_AFTER`] or more: not ready).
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
            refreshes: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            failing: AtomicU32::new(0),
        }
    }

    /// Counts a successful refresh; returns the failures in a row it ends.
    fn succeeded(&self) -> u32 {
        let ms = u64::try_from(self.born.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.read_at.store(ms, Ordering::Relaxed);
        self.refreshes.fetch_add(1, Ordering::Relaxed);
        self.failing.swap(0, Ordering::Relaxed)
    }

    /// Counts a failed refresh; returns the failures in a row now.
    fn failed(&self) -> u32 {
        self.failures.fetch_add(1, Ordering::Relaxed);
        self.failing
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1)
    }

    /// Whether the view is stale: [`STALE_AFTER`] or more failed refreshes in a row.
    #[must_use]
    pub fn stale(&self) -> bool {
        self.failing.load(Ordering::Relaxed) >= STALE_AFTER
    }

    /// The counts now, with `held` tenants in the view.
    #[must_use]
    pub(crate) fn counts(&self, held: usize) -> HoldStats {
        let read_at = Duration::from_millis(self.read_at.load(Ordering::Relaxed));
        HoldStats {
            held,
            refreshes: self.refreshes.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            failing: self.failing.load(Ordering::Relaxed),
            age: self.born.elapsed().saturating_sub(read_at),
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

    #[test]
    fn a_listed_hold_carries_its_code_or_the_odd_code() {
        let h = listed(&HeldTenant {
            tenant: TenantId(4),
            code: Some(90),
        });
        assert_eq!(h, hold(4, "ZN-M090", LISTED));
        let odd = listed(&HeldTenant {
            tenant: TenantId(5),
            code: None,
        });
        assert_eq!(odd, hold(5, ODD_CODE, LISTED));
    }

    #[test]
    fn a_merge_keeps_known_holds_and_says_what_changed() {
        let previous = Holds::new(
            vec![
                hold(1, "ZN-M090", "from the run"),
                hold(2, "ZN-M089", "from the run"),
                hold(3, "ZN-M130", "from the run"),
            ],
            5,
        );
        let (now, change) = merge(
            &previous,
            vec![
                hold(1, "ZN-M090", LISTED),
                hold(3, "ZN-M160", LISTED),
                hold(4, "ZN-M089", LISTED),
            ],
        );
        assert_eq!(
            now.get(TenantId(1)),
            Some(&hold(1, "ZN-M090", "from the run")),
            "the same hold keeps the run's message"
        );
        assert_eq!(now.get(TenantId(2)), None, "released by a run");
        assert_eq!(now.get(TenantId(3)), Some(&hold(3, "ZN-M160", LISTED)));
        assert_eq!(now.get(TenantId(4)), Some(&hold(4, "ZN-M089", LISTED)));
        assert_eq!(now.len(), 3);
        assert!(!now.every_tenant(), "a refresh counts no tenants");
        assert_eq!(
            change,
            Change {
                held: vec![hold(3, "ZN-M160", LISTED), hold(4, "ZN-M089", LISTED)],
                admitted: vec![TenantId(2)],
            }
        );
        let (again, nothing) = merge(
            &now,
            vec![
                hold(1, "ZN-M090", LISTED),
                hold(3, "ZN-M160", LISTED),
                hold(4, "ZN-M089", LISTED),
            ],
        );
        assert!(nothing.is_empty(), "{nothing:?}");
        assert_eq!(again, now);
        let (empty, all_gone) = merge(&now, vec![]);
        assert!(empty.is_empty());
        assert_eq!(all_gone.admitted, [TenantId(1), TenantId(3), TenantId(4)]);
    }

    #[test]
    fn the_watch_turns_stale_after_failures_in_a_row_and_back_on_a_success() {
        let w = Watch::new();
        assert!(!w.stale());
        for n in 1..STALE_AFTER {
            assert_eq!(w.failed(), n);
            assert!(!w.stale(), "{n} failures");
        }
        assert_eq!(w.failed(), STALE_AFTER);
        assert!(w.stale());
        assert_eq!(w.succeeded(), STALE_AFTER, "the run it ends");
        assert!(!w.stale());
        assert_eq!(w.failed(), 1, "counted again from one");
        let s = w.counts(2);
        assert_eq!(
            (s.held, s.refreshes, s.failures, s.failing),
            (2, 1, u64::from(STALE_AFTER) + 1, 1)
        );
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
