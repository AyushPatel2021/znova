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
//!   connection, within a deadline (the interval). The first page also deletes up to
//!   `zn_sql::control::changes::PRUNE_PAGE` rows past their retention, skipping rows another session
//!   holds, so no write ever waits on retention. Where a read stands is kept after each page: a read
//!   longer than one deadline (or one that failed part way) goes on from its last page at the next
//!   refresh instead of starting again. The hosts named are expired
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

/// Where the change log was read up to.
#[derive(Debug, Clone, Default)]
struct Place {
    /// The mark of the last finished read; `None` before the first.
    mark: Option<ChangeMark>,
    /// A read after `mark` stopped part way (its deadline, a failure, or its pages for one refresh):
    /// its first page's mark and the last change read. The next refresh goes on from there instead
    /// of from the first page, so a read longer than one deadline still ends.
    resume: Option<(ChangeMark, HostChange)>,
}

/// Where the change log was read up to, and what the reads did since start.
#[derive(Debug, Default)]
pub struct Watch {
    place: Mutex<Place>,
    reads: AtomicU64,
    failures: AtomicU64,
    failing: AtomicU64,
    changed: AtomicU64,
    pruned: AtomicU64,
}

impl Watch {
    fn place(&self) -> Place {
        self.place
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// A read finished: the next one starts after `mark`.
    fn set_mark(&self, mark: ChangeMark) {
        *self.place.lock().unwrap_or_else(PoisonError::into_inner) = Place {
            mark: Some(mark),
            resume: None,
        };
    }

    /// A read reached `after` of the snapshot `upto`: a later refresh goes on from there.
    fn set_resume(&self, upto: &ChangeMark, after: &HostChange) {
        self.place
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .resume = Some((upto.clone(), after.clone()));
    }

    /// Whether a mark was read (by the start or a refresh).
    #[must_use]
    pub fn has_mark(&self) -> bool {
        self.place
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mark
            .is_some()
    }

    /// Whether a read stopped part way and the next refresh goes on from where it stopped.
    #[must_use]
    pub fn resuming(&self) -> bool {
        self.place
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .resume
            .is_some()
    }

    fn note_pruned(&self, pruned: u64) {
        self.pruned.fetch_add(pruned, Ordering::Relaxed);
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

    pub(super) fn pruned(&self) -> u64 {
        self.pruned.load(Ordering::Relaxed)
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
    /// Rows past their retention the first page deleted.
    pub pruned: u64,
    /// The read stopped at its pages for one refresh; the next refresh goes on from there.
    pub more: bool,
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
        Ok(Ok(page)) => {
            cache.changes().note_pruned(page.pruned);
            cache.changes().set_mark(page.mark);
        }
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

/// How a read after the mark ended.
enum Read {
    /// Every change up to this mark was read: the next read starts after it.
    Done(ChangeMark),
    /// It stopped at its pages for this refresh; [`Watch`] holds where it goes on.
    More,
}

/// The hosts changed since `since`, page after page (at most `pages`), going on from where an
/// earlier refresh stopped when the watch says so; every page reads what the first page's snapshot
/// saw. The hosts of each page are expired as it arrives, and where the read stands is kept after
/// each page, so a deadline or a failure part way loses no page already read.
async fn read_after(
    control: &Control,
    cache: &TenantCache,
    since: &ChangeMark,
    resume: Option<(ChangeMark, HostChange)>,
    pages: usize,
    done: &mut Refreshed,
) -> Result<Read, DbError> {
    let watch = cache.changes();
    let (upto, mut page) = if let Some((upto, after)) = resume {
        let next = NextPage {
            upto: &upto,
            after: &after,
        };
        let page = control.host_changes(Some(since), Some(next), PAGE).await?;
        (upto, page.hosts)
    } else {
        let first = control.host_changes(Some(since), None, PAGE).await?;
        done.pruned = first.pruned;
        watch.note_pruned(first.pruned);
        (first.mark, first.hosts)
    };
    let mut read = 1;
    loop {
        done.named += page.len();
        if !page.is_empty() {
            done.expired += cache.expire_hosts(page.iter().map(|c| c.host.as_str()));
        }
        let full = page.len() >= PAGE as usize;
        let Some(after): Option<HostChange> = page.pop() else {
            return Ok(Read::Done(upto));
        };
        if !full {
            return Ok(Read::Done(upto));
        }
        watch.set_resume(&upto, &after);
        if read >= pages {
            return Ok(Read::More);
        }
        let next = NextPage {
            upto: &upto,
            after: &after,
        };
        page = control
            .host_changes(Some(since), Some(next), PAGE)
            .await?
            .hosts;
        read += 1;
    }
}

/// One refresh within `deadline`: the changes since the last mark read and their cached hosts
/// expired, then the mark moved; with no mark, a mark read and every cached host expired. Nothing
/// when the cache is off. A read that stops part way (its deadline or a failure) keeps where it
/// stands, so the next refresh goes on from the last page read instead of the first. A failure is
/// counted and logged (`ZN-H507`).
///
/// # Errors
/// [`Failed`] when the read failed or ran past `deadline`.
pub async fn refresh(state: &AppState, deadline: Duration) -> Result<Refreshed, Failed> {
    refresh_pages(state, deadline, usize::MAX).await
}

/// [`refresh`] reading at most `pages` pages (at least one): a test shows a read going on across
/// refreshes with it.
///
/// # Errors
/// As [`refresh`].
#[doc(hidden)]
pub async fn refresh_pages(
    state: &AppState,
    deadline: Duration,
    pages: usize,
) -> Result<Refreshed, Failed> {
    let cache = state.tenants();
    if cache.ttl().is_zero() {
        return Ok(Refreshed::default());
    }
    let watch = cache.changes();
    let control = state.control();
    let place = watch.place();
    let first = place.mark.is_none();
    let mut done = Refreshed::default();
    let read = tokio::time::timeout(deadline, async {
        if let Some(since) = &place.mark {
            read_after(control, cache, since, place.resume, pages.max(1), &mut done).await
        } else {
            let page = control.host_changes(None, None, PAGE).await?;
            done.pruned = page.pruned;
            watch.note_pruned(page.pruned);
            done.expired = cache.expire_all();
            Ok(Read::Done(page.mark))
        }
    })
    .await;
    let read = match read {
        Ok(Ok(read)) => Ok(read),
        Ok(Err(e)) => Err(Failed::Db(e)),
        Err(_) => Err(Failed::Timeout(deadline)),
    };
    match read {
        Ok(read) => {
            match read {
                Read::Done(mark) => watch.set_mark(mark),
                Read::More => done.more = true,
            }
            let failed = watch.succeeded(done.expired);
            if failed > 0 {
                tracing::info!(failed, "the host change log was read again");
            }
            if done.named > 0 || first {
                tracing::info!(
                    named = done.named,
                    expired = done.expired,
                    more = done.more,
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
                resuming = watch.resuming(),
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
        w.note_pruned(4);
        w.note_pruned(1);
        assert_eq!(w.pruned(), 5);
    }
}
