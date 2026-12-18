//! Host changes while serving (docs/decisions.md 7.1 "Host changes"): a tenant suspended or made
//! active again, a host removed, added or pointed at another tenant happen in another process, so
//! the host cache reads the control table `zn_tenant_change` (written by triggers on the control
//! tables, `zn_sql::control::changes`) every `ZN_TENANT_REFRESH_MS` (2 s, jittered) and expires the
//! hosts it names, instead of serving them until `ZN_TENANT_CACHE_SECONDS` runs out (CLAUDE.md rules
//! 8 and 19). The TTL stays the bound when the log cannot be read.
//!
//! - [`start`]: the first mark, read before the start warms the cache, so a change committed while
//!   it warms is read by the first refresh.
//! - [`refresh`]: one statement while at most [`PAGE`] hosts changed since the last read (a full page
//!   asks again, each later page reading exactly what the first page's snapshot saw), on the control
//!   connection, within a deadline (the interval). The hosts named are expired
//!   ([`TenantCache::expire_hosts`]): a known host is refreshed by its next request without a token,
//!   an unknown one looked up again. Nothing changed: one statement, nothing expired, never a read
//!   of every tenant. A failure (`ZN-H507`, logged) keeps the cache and the mark, so the next
//!   refresh reads the same changes again. With no mark yet (the start's read failed) a refresh
//!   reads one and expires every cached host once, since nothing cached before can be checked.
//! - [`watch`]: the background loop, started with serving; none when the cache is off (a zero TTL).
//! - [`Watch`]: the mark and the counts the operator listener reads through
//!   [`TenantCache::stats`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::task::JoinHandle;
use zn_sql::DbError;
use zn_sql::control::{ChangeMark, Control, HostChange, NextPage};

use super::TenantCache;
use crate::error::code;
use crate::state::AppState;

/// Hosts read per statement: one statement while fewer changed in one interval.
pub const PAGE: u32 = 1_000;

/// Where the change log was read up to, and what the reads did since start.
#[derive(Debug, Default)]
pub struct Watch {
    /// The mark of the last read; `None` before the first.
    mark: Mutex<Option<ChangeMark>>,
    reads: AtomicU64,
    failures: AtomicU64,
    failing: AtomicU64,
    changed: AtomicU64,
}

impl Watch {
    fn mark(&self) -> Option<ChangeMark> {
        self.mark
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_mark(&self, mark: ChangeMark) {
        *self.mark.lock().unwrap_or_else(PoisonError::into_inner) = Some(mark);
    }

    /// Whether a mark was read (by the start or a refresh).
    #[must_use]
    pub fn has_mark(&self) -> bool {
        self.mark
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Counts a successful read that expired `changed` cached hosts; returns the failures in a row
    /// it ends.
    fn succeeded(&self, changed: usize) -> u64 {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let changed = u64::try_from(changed).unwrap_or(u64::MAX);
        self.changed.fetch_add(changed, Ordering::Relaxed);
        self.failing.swap(0, Ordering::Relaxed)
    }

    /// Counts a failed read; returns the failures in a row now.
    fn failed(&self) -> u64 {
        self.failures.fetch_add(1, Ordering::Relaxed);
        self.failing
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1)
    }

    pub(super) fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    pub(super) fn failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }

    pub(super) fn failing(&self) -> u64 {
        self.failing.load(Ordering::Relaxed)
    }

    pub(super) fn changed(&self) -> u64 {
        self.changed.load(Ordering::Relaxed)
    }
}

/// Why a refresh kept the cache as it was (`ZN-H507`).
#[derive(Debug)]
pub enum Failed {
    /// The change log could not be read.
    Db(DbError),
    /// It did not answer within the deadline.
    Timeout(Duration),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = code::HOST_CHANGES_UNREAD;
        match self {
            Self::Db(e) => write!(
                f,
                "{code}: the host changes could not be read ({e}); the cached hosts stay until \
                 their TTL"
            ),
            Self::Timeout(d) => write!(
                f,
                "{code}: the host changes were not read within {} ms; the cached hosts stay until \
                 their TTL",
                d.as_millis()
            ),
        }
    }
}

impl std::error::Error for Failed {}

/// What one refresh did: the hosts the log named and how many of them were cached (and expired).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Refreshed {
    /// Hosts the change log named since the last read (or, after a read with no mark, 0).
    pub named: usize,
    /// Cached hosts expired.
    pub expired: usize,
}

/// Reads the first mark at start, before the cache is warmed: nothing when the cache is off. A
/// failure is logged and leaves the first refresh to read one (expiring what was cached by then).
pub async fn start(state: &AppState, deadline: Duration) {
    let cache = state.tenants();
    if cache.ttl().is_zero() {
        return;
    }
    let read = tokio::time::timeout(deadline, state.control().host_changes(None, None, PAGE)).await;
    match read {
        Ok(Ok(page)) => cache.changes().set_mark(page.mark),
        Ok(Err(e)) => tracing::warn!(
            code = code::HOST_CHANGES_UNREAD,
            error = %Failed::Db(e),
            "the host change log could not be read at start; the first refresh reads it"
        ),
        Err(_) => tracing::warn!(
            code = code::HOST_CHANGES_UNREAD,
            error = %Failed::Timeout(deadline),
            "the host change log could not be read at start; the first refresh reads it"
        ),
    }
}

/// The hosts changed since `since`, page after page, and the first page's mark: every page reads
/// what the first page's snapshot saw. The hosts of each page are expired as it arrives.
async fn read_after(
    control: &Control,
    cache: &TenantCache,
    since: &ChangeMark,
) -> Result<(ChangeMark, Refreshed), DbError> {
    let first = control.host_changes(Some(since), None, PAGE).await?;
    let upto = first.mark;
    let mut done = Refreshed::default();
    let mut page = first.hosts;
    loop {
        done.named += page.len();
        if !page.is_empty() {
            done.expired += cache.expire_hosts(page.iter().map(|c| c.host.as_str()));
        }
        let full = page.len() >= PAGE as usize;
        let Some(after): Option<HostChange> = page.pop() else {
            break;
        };
        if !full {
            break;
        }
        let next = NextPage {
            upto: &upto,
            after: &after,
        };
        page = control
            .host_changes(Some(since), Some(next), PAGE)
            .await?
            .hosts;
    }
    Ok((upto, done))
}

/// One refresh within `deadline`: the changes since the last mark read and their cached hosts
/// expired, then the mark moved; with no mark, a mark read and every cached host expired. Nothing
/// when the cache is off. A failure keeps the mark (the next refresh reads the same changes again,
/// and hosts already expired are only refreshed once more), is counted and logged (`ZN-H507`).
///
/// # Errors
/// [`Failed`] when the read failed or ran past `deadline`.
pub async fn refresh(state: &AppState, deadline: Duration) -> Result<Refreshed, Failed> {
    let cache = state.tenants();
    if cache.ttl().is_zero() {
        return Ok(Refreshed::default());
    }
    let watch = cache.changes();
    let control = state.control();
    let since = watch.mark();
    let read = tokio::time::timeout(deadline, async {
        match &since {
            Some(since) => read_after(control, cache, since).await,
            None => {
                let page = control.host_changes(None, None, PAGE).await?;
                let expired = cache.expire_all();
                Ok((page.mark, Refreshed { named: 0, expired }))
            }
        }
    })
    .await;
    let read = match read {
        Ok(Ok(read)) => Ok(read),
        Ok(Err(e)) => Err(Failed::Db(e)),
        Err(_) => Err(Failed::Timeout(deadline)),
    };
    match read {
        Ok((mark, done)) => {
            watch.set_mark(mark);
            let failed = watch.succeeded(done.expired);
            if failed > 0 {
                tracing::info!(failed, "the host change log was read again");
            }
            if done.named > 0 || since.is_none() {
                tracing::info!(
                    named = done.named,
                    expired = done.expired,
                    "host changes read: the cached hosts they name are looked up again"
                );
            }
            Ok(done)
        }
        Err(e) => {
            let failing = watch.failed();
            tracing::warn!(
                code = code::HOST_CHANGES_UNREAD,
                failing,
                error = %e,
                "host change refresh failed"
            );
            Err(e)
        }
    }
}

/// Refreshes the host cache of `state` every `every` (jittered by a fifth either way), each within
/// `every`, until aborted; `None` when the cache is off (a zero TTL), as nothing is cached.
#[must_use]
pub fn watch(state: AppState, every: Duration) -> Option<JoinHandle<()>> {
    if state.tenants().ttl().is_zero() {
        return None;
    }
    Some(tokio::spawn(async move {
        loop {
            tokio::time::sleep(crate::holds::pause(every)).await;
            // Counted and logged inside; the loop goes on either way.
            let _ = refresh(&state, every).await;
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_names_its_code_and_keeps_the_cache() {
        let late = Failed::Timeout(Duration::from_millis(2000)).to_string();
        assert_eq!(
            late,
            "ZN-H507: the host changes were not read within 2000 ms; the cached hosts stay until \
             their TTL"
        );
        let db = Failed::Db(DbError::Connect("refused".into())).to_string();
        assert!(
            db.starts_with("ZN-H507: the host changes could not be read ("),
            "{db}"
        );
        assert!(
            db.ends_with("); the cached hosts stay until their TTL"),
            "{db}"
        );
    }

    #[test]
    fn the_watch_counts_reads_failures_in_a_row_and_hosts_expired() {
        let w = Watch::default();
        assert!(!w.has_mark());
        assert_eq!((w.failed(), w.failed()), (1, 2));
        assert_eq!(w.succeeded(3), 2, "the run it ends");
        assert_eq!(w.succeeded(0), 0);
        assert_eq!(
            (w.reads(), w.failures(), w.failing(), w.changed()),
            (2, 2, 0, 3)
        );
    }
}
