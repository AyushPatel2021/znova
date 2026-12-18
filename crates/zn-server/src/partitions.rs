//! The partition headroom while serving (docs/decisions.md 7.7 "Headroom", section 8 "Partition
//! maintenance"): every `ZN_PARTITION_CHECK_MS` (60 s, jittered by a fifth) the server reads the
//! newest partition of each partitioned framework table in one catalog statement on a reader of
//! the tenant database ([`zn_sql::Db::partition_heads`]; no tenant data).
//!
//! - [`refresh`]: one read within a deadline (the interval); the view is swapped in whole. A failed
//!   read keeps the last view and is counted and logged (`ZN-M155`).
//! - [`watch`]: the background loop, started only when some table is partitioned.
//! - [`Headroom`]: the view. A table missing the partition of the current month or of the month
//!   after it is short; readiness then answers `200` with `"status": "degraded"` (a shortage hits every
//!   instance at once, so a `503` would take them all out of rotation together), and the gauge
//!   `zn_partition_headroom_seconds{table}` (the fixed set of declared tables) alerts. `zn
//!   maintain`, or the next install run, makes the missing months.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};
use std::time::Duration;

use tokio::task::JoinHandle;
use zn_sql::partition::{Head, Month, Table, unix_now};

use crate::state::AppState;

/// One table's headroom in the last view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableHeadroom {
    pub table: &'static str,
    /// Seconds from the read to the end of the newest partition (negative behind it).
    pub seconds: i64,
    /// The partition of the current month or of the month after it is missing.
    pub short: bool,
}

/// [`AppState::partition_stats`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartitionStats {
    pub tables: Vec<TableHeadroom>,
    /// Reads that replaced the view, and reads that failed and kept it.
    pub reads: u64,
    pub failures: u64,
}

/// The headroom view of a process, read by readiness and the operator listener.
#[derive(Debug, Default)]
pub struct Headroom {
    view: RwLock<Vec<TableHeadroom>>,
    reads: AtomicU64,
    failures: AtomicU64,
}

impl Headroom {
    /// Whether some table is short of a partition for the next month.
    #[must_use]
    pub fn degraded(&self) -> bool {
        self.view
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|t| t.short)
    }

    pub(crate) fn stats(&self) -> PartitionStats {
        PartitionStats {
            tables: self
                .view
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            reads: self.reads.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
        }
    }

    fn replace(&self, view: Vec<TableHeadroom>) {
        *self.view.write().unwrap_or_else(PoisonError::into_inner) = view;
        self.reads.fetch_add(1, Ordering::Relaxed);
    }

    fn failed(&self) {
        self.failures.fetch_add(1, Ordering::Relaxed);
    }
}

/// The view of `heads` read at `now` (seconds after the Unix epoch), in the order of `tables`; a
/// table the read did not return has no partition.
#[must_use]
pub fn view(tables: &[Table], heads: &[Head], now: i64) -> Vec<TableHeadroom> {
    tables
        .iter()
        .map(|t| {
            let head = heads
                .iter()
                .find(|h| h.table == t.name)
                .cloned()
                .unwrap_or(Head {
                    table: t.name.to_owned(),
                    newest: None,
                    current: false,
                    next: false,
                });
            TableHeadroom {
                table: t.name,
                seconds: head.headroom(now),
                short: head.short(),
            }
        })
        .collect()
}

/// Why a read kept the last view.
#[derive(Debug)]
pub enum Failed {
    Db(zn_sql::DbError),
    Timeout(Duration),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(e) => write!(
                f,
                "ZN-M155: the partition headroom could not be read ({e}); the last view stays"
            ),
            Self::Timeout(d) => write!(
                f,
                "ZN-M155: the partition headroom was not read within {} ms; the last view stays",
                d.as_millis()
            ),
        }
    }
}

impl std::error::Error for Failed {}

/// One read of `tables` within `deadline`, at `now` (seconds after the Unix epoch), swapped in
/// whole; a short table is logged as an error. One statement; none for a zero `deadline`, which
/// leaves no time to ask (a timer of zero can still lose the race to a fast read).
///
/// # Errors
/// [`Failed`] when the read failed or ran past `deadline`; the view is unchanged.
pub async fn refresh(
    state: &AppState,
    tables: &[Table],
    deadline: Duration,
    now: i64,
) -> Result<Vec<TableHeadroom>, Failed> {
    if deadline.is_zero() {
        return Err(failed(state, Failed::Timeout(deadline)));
    }
    let names: Vec<&str> = tables.iter().map(|t| t.name).collect();
    let read = state.db().partition_heads(&names, Month::of_unix(now));
    let heads = match tokio::time::timeout(deadline, read).await {
        Ok(Ok(heads)) => heads,
        Ok(Err(e)) => return Err(failed(state, Failed::Db(e))),
        Err(_) => return Err(failed(state, Failed::Timeout(deadline))),
    };
    let view = view(tables, &heads, now);
    for t in view.iter().filter(|t| t.short) {
        tracing::error!(
            table = t.table,
            headroom_s = t.seconds,
            "partition headroom under one month: readiness degraded until zn maintain (or an \
             install run) makes the next months"
        );
    }
    state.headroom().replace(view.clone());
    Ok(view)
}

/// Reads the headroom of `tables` now and then every `every` (jittered by a fifth), each within
/// `every`, until aborted.
#[must_use]
pub fn watch(state: AppState, tables: &'static [Table], every: Duration) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            // Counted and logged inside; the loop goes on either way.
            let _ = refresh(&state, tables, every, unix_now()).await;
            tokio::time::sleep(crate::holds::pause(every)).await;
        }
    })
}

/// Counts a failed or late read and logs it; the last view stays.
fn failed(state: &AppState, why: Failed) -> Failed {
    state.headroom().failed();
    match &why {
        Failed::Db(e) => {
            tracing::warn!(code = "ZN-M155", error = %e, "partition headroom read failed");
        }
        Failed::Timeout(_) => {
            tracing::warn!(code = "ZN-M155", "partition headroom read timed out");
        }
    }
    why
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Table = Table {
        name: "zn_t_log",
        key: "at",
        primary_key: "zn_t_log__pk",
        key_columns: &["tenant_id", "at"],
        indexes: &[],
        keep: None,
    };
    const U: Table = Table {
        name: "zn_t_other",
        ..T
    };

    #[test]
    fn a_table_without_next_month_is_short_and_degrades() {
        let dec = Month::new(2026, 12).map_or(0, Month::start);
        let now = dec + 3_600;
        let heads = [Head {
            table: "zn_t_log".to_owned(),
            newest: Month::new(2027, 2),
            current: true,
            next: true,
        }];
        let v = view(&[T, U], &heads, now);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].table, "zn_t_log");
        assert!(!v[0].short);
        assert_eq!(
            v[0].seconds,
            Month::new(2027, 3).map_or(0, Month::start) - now
        );
        assert_eq!(v[1].table, "zn_t_other");
        assert!(v[1].short, "not returned: no partition");
        let h = Headroom::default();
        assert!(!h.degraded(), "an empty view");
        h.replace(vec![v[0]]);
        assert!(!h.degraded());
        h.replace(v.clone());
        assert!(h.degraded());
        h.failed();
        let s = h.stats();
        assert_eq!((s.reads, s.failures, s.tables), (2, 1, v));
    }

    #[test]
    fn a_failure_names_its_code() {
        let t = Failed::Timeout(Duration::from_millis(60_000)).to_string();
        assert!(t.starts_with("ZN-M155: the partition headroom was not read within 60000 ms"));
        let d = Failed::Db(zn_sql::DbError::Connect("x".into())).to_string();
        assert!(d.starts_with("ZN-M155: the partition headroom could not be read ("));
    }
}
