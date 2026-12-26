//! The suspended tenants while serving (docs/decisions.md 7.1 "Suspended tenants listed while
//! serving"): [`crate::admission::tenant_admission`], the check every channel calls, refuses a
//! suspended tenant from one in-memory view, read at start and then refreshed every
//! `ZN_SUSPENDED_REFRESH_MS` (2 s, jittered, the host change log's default), so a tenant suspended in
//! another process (`zn tenant ...`, an operator's edit) is refused on every channel, and one made
//! active again is admitted, within one refresh, without a restart and without a statement per
//! request (CLAUDE.md rules 9, 17 and 19).
//!
//! - [`read`]: the ids of every suspended tenant on the control connection, one statement per page of
//!   [`MAX_SUSPENDED_LIMIT`] through the partial index `zn_tenant__suspended__ix`
//!   (`zn_sql::control::suspended_index`), so a read costs the suspended tenants, never every
//!   tenant: one statement while fewer than 10,000 are suspended (a full page asks once more).
//! - [`start`]: the first read, before the listener and the job worker; a start that cannot read it
//!   is refused (`ZN-H512`), so nothing is ever served on an unknown view.
//! - [`refresh`]: one read within `ZN_SUSPENDED_READ_MS` (5 s, every page of it), swapped in whole with
//!   [`AppState::replace_suspended`]. A failed read (`ZN-H512`, logged) keeps the last view: it
//!   never admits a suspended tenant on an error. As for the holds, a view whose refreshes failed
//!   for [`crate::holds::STALE_INTERVALS`] intervals is stale, and readiness answers `503` until a
//!   read succeeds.
//! - [`watch`]: the background loop, started once nothing can fail before serving. A suspension
//!   reaches every channel within the pause (up to 1.2 intervals) plus the read deadline: 7.4 s at
//!   the defaults in the worst case, about 2 s as a rule.
//! - [`SuspendedStats`]: what the operator listener reads ([`crate::metrics::Tenants`]).

use std::collections::HashSet;
use std::time::Duration;

use tokio::task::JoinHandle;
use zn_sql::DbError;
use zn_sql::control::{Control, MAX_SUSPENDED_LIMIT};
use zn_sql::query::TenantId;

use crate::error::code;
use crate::state::AppState;

/// The suspended tenants, as the last read found them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Suspended {
    ids: HashSet<TenantId>,
}

impl Suspended {
    /// The view of `ids`.
    #[must_use]
    pub fn new(ids: impl IntoIterator<Item = TenantId>) -> Self {
        Self {
            ids: ids.into_iter().collect(),
        }
    }

    /// No tenant suspended (before the start's read, and in tests).
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Whether `tenant` is suspended.
    #[must_use]
    pub fn contains(&self, tenant: TenantId) -> bool {
        self.ids.contains(&tenant)
    }

    /// How many tenants are suspended.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// The tenants of this view that `now` no longer holds (admitted again since), in id order: one
    /// lookup per suspended tenant, in memory (#753).
    #[must_use]
    pub fn left(&self, now: &Self) -> Vec<TenantId> {
        let mut left: Vec<TenantId> = self
            .ids
            .iter()
            .copied()
            .filter(|t| !now.contains(*t))
            .collect();
        left.sort_unstable_by_key(|t| t.0);
        left
    }
}

/// The ids of every suspended tenant, in id order, one statement per page of
/// [`MAX_SUSPENDED_LIMIT`]: one while fewer are suspended, two from exactly that many.
///
/// # Errors
/// The database error of a page (`ZN-S320`, `ZN-S321`, `ZN-S322`, a statement timeout).
pub async fn read(control: &Control) -> Result<Vec<TenantId>, DbError> {
    let mut all = Vec::new();
    let mut after = None;
    loop {
        let page = control
            .suspended_tenants(after, MAX_SUSPENDED_LIMIT)
            .await?;
        let full = page.len() >= MAX_SUSPENDED_LIMIT as usize;
        after = page.last().copied();
        all.extend(page);
        if !full {
            return Ok(all);
        }
    }
}

/// What a refresh changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    /// Tenants suspended now that were not.
    pub suspended: Vec<TenantId>,
    /// Tenants suspended before and active now: admitted again.
    pub resumed: Vec<TenantId>,
}

impl Change {
    /// Whether nothing changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.suspended.is_empty() && self.resumed.is_empty()
    }
}

/// The view of `listed` and what changed since `previous`, each list in id order.
#[must_use]
pub fn merge(previous: &Suspended, listed: Vec<TenantId>) -> (Suspended, Change) {
    let now = Suspended::new(listed);
    let mut suspended: Vec<TenantId> = now
        .ids
        .iter()
        .copied()
        .filter(|t| !previous.contains(*t))
        .collect();
    let mut resumed: Vec<TenantId> = previous
        .ids
        .iter()
        .copied()
        .filter(|t| !now.contains(*t))
        .collect();
    suspended.sort_unstable_by_key(|t| t.0);
    resumed.sort_unstable_by_key(|t| t.0);
    (now, Change { suspended, resumed })
}

/// Why a read failed (`ZN-H512`): a refresh keeps the last view, a start or a CLI command is
/// refused.
#[derive(Debug)]
pub enum Failed {
    /// The listing failed.
    Db(DbError),
    /// It did not answer within the deadline.
    Timeout(Duration),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = code::SUSPENDED_UNREAD;
        match self {
            Self::Db(e) => write!(f, "{code}: the suspended tenants could not be read ({e})"),
            Self::Timeout(d) => write!(
                f,
                "{code}: the suspended tenants were not read within {} ms",
                d.as_millis()
            ),
        }
    }
}

impl std::error::Error for Failed {}

/// [`read`] within `deadline`.
async fn read_within(state: &AppState, deadline: Duration) -> Result<Vec<TenantId>, Failed> {
    match tokio::time::timeout(deadline, read(state.control())).await {
        Ok(Ok(ids)) => Ok(ids),
        Ok(Err(e)) => Err(Failed::Db(e)),
        Err(_) => Err(Failed::Timeout(deadline)),
    }
}

/// The start's read within `deadline`, before anything is served: the view swapped in and counted
/// as a successful refresh.
///
/// # Errors
/// [`Failed`] (`ZN-H512`): the start is refused rather than serve on a view it could not read.
pub async fn start(state: &AppState, deadline: Duration) -> Result<usize, Failed> {
    let ids = read_within(state, deadline).await?;
    let (view, _) = merge(&Suspended::none(), ids);
    let count = view.len();
    state.replace_suspended(view);
    state.suspended_watch().succeeded();
    state.suspended_read().notify_one();
    tracing::info!(suspended = count, "suspended tenants read");
    Ok(count)
}

/// One refresh: [`read`] within `deadline`, then the view swapped in whole and what changed logged
/// (a tenant suspended or made active again, as info). A failure keeps the last view, is counted
/// and logged (`ZN-H512`); a view gone stale logs an error once.
///
/// # Errors
/// [`Failed`] when the read failed or ran past `deadline`; the view is unchanged.
pub async fn refresh(state: &AppState, deadline: Duration) -> Result<Change, Failed> {
    let read = read_within(state, deadline).await;
    let watch = state.suspended_watch();
    match read {
        Ok(ids) => {
            let was_stale = watch.stale();
            let (view, change) = merge(&state.suspended(), ids);
            state.replace_suspended(view);
            let failed = watch.succeeded();
            state.suspended_read().notify_one();
            if was_stale {
                tracing::info!(failed, "the suspended tenants were read again: ready");
            }
            for t in &change.suspended {
                tracing::info!(tenant = t.0, "tenant suspended: refused on every channel");
            }
            for t in &change.resumed {
                tracing::info!(tenant = t.0, "tenant active again: admitted");
            }
            Ok(change)
        }
        Err(e) => {
            let was_stale = watch.stale();
            let failing = watch.failed();
            tracing::warn!(
                code = code::SUSPENDED_UNREAD,
                failing,
                error = %e,
                "suspended tenants refresh failed; the last view stays"
            );
            if watch.stale() && !was_stale {
                tracing::error!(
                    code = code::SUSPENDED_UNREAD,
                    failing,
                    "the suspended tenants could not be read for {} refresh intervals: not ready \
                     until a refresh succeeds",
                    crate::holds::STALE_INTERVALS
                );
            }
            Err(e)
        }
    }
}

/// Refreshes the view of `state` every `every` (jittered by a fifth either way), each read within
/// `read` (`ZN_SUSPENDED_READ_MS`), until aborted; the view turns stale after
/// [`crate::holds::STALE_INTERVALS`] intervals without a success.
#[must_use]
pub fn watch(state: AppState, every: Duration, read: Duration) -> JoinHandle<()> {
    state.suspended_watch().set_interval(every);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(crate::holds::pause(every)).await;
            // Counted and logged inside; the loop goes on either way.
            let _ = refresh(&state, read).await;
        }
    })
}

/// [`AppState::suspended_stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SuspendedStats {
    /// Tenants suspended in the view now.
    pub suspended: usize,
    /// Reads that replaced the view (the start's and the refreshes').
    pub refreshes: u64,
    /// Refreshes that failed and kept the last view.
    pub failures: u64,
    /// Failures since the last success.
    pub failing: u32,
    /// Time since the view was last read.
    pub age: Duration,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(ids: &[i64]) -> Vec<TenantId> {
        ids.iter().copied().map(TenantId).collect()
    }

    #[test]
    fn a_view_answers_for_its_tenants_only() {
        let none = Suspended::none();
        assert!(none.is_empty() && !none.contains(TenantId(1)));
        let view = Suspended::new(ids(&[3, 1, 3]));
        assert_eq!(view.len(), 2);
        assert!(view.contains(TenantId(1)) && view.contains(TenantId(3)));
        assert!(!view.contains(TenantId(2)));
    }

    #[test]
    fn a_merge_says_who_was_suspended_and_who_came_back() {
        let previous = Suspended::new(ids(&[1, 2, 5]));
        let (now, change) = merge(&previous, ids(&[7, 2, 4]));
        assert_eq!(now, Suspended::new(ids(&[2, 4, 7])));
        assert_eq!(
            change,
            Change {
                suspended: ids(&[4, 7]),
                resumed: ids(&[1, 5]),
            }
        );
        assert!(!change.is_empty());
        let (again, nothing) = merge(&now, ids(&[2, 4, 7]));
        assert!(nothing.is_empty(), "{nothing:?}");
        assert_eq!(again, now);
        let (empty, all_back) = merge(&now, vec![]);
        assert!(empty.is_empty());
        assert_eq!(all_back.resumed, ids(&[2, 4, 7]));
    }

    #[test]
    fn a_view_says_which_of_its_tenants_another_left_out() {
        let before = Suspended::new(ids(&[5, 1, 3]));
        assert_eq!(before.left(&Suspended::new(ids(&[3, 9]))), ids(&[1, 5]));
        assert_eq!(before.left(&before), ids(&[]));
        assert_eq!(Suspended::none().left(&before), ids(&[]));
    }

    #[test]
    fn a_failure_names_its_code_and_its_cause() {
        let late = Failed::Timeout(Duration::from_millis(2000)).to_string();
        assert_eq!(
            late,
            "ZN-H512: the suspended tenants were not read within 2000 ms"
        );
        let db = Failed::Db(DbError::Connect("refused".into())).to_string();
        assert!(
            db.starts_with("ZN-H512: the suspended tenants could not be read ("),
            "{db}"
        );
        assert!(db.ends_with("refused)"), "{db}");
    }
}
