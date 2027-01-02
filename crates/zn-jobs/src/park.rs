//! A suspended tenant's parked jobs made due again (#753; docs/decisions.md 2.3 "Parked jobs of a
//! suspended tenant").
//!
//! A lease under [`Admit::Suspended`](crate::Admit::Suspended) parks the tenant's jobs it does not
//! lease (`zn_sql::queue::LEASE`), so the due listing stops returning a suspended tenant. The host
//! drives an [`Unparker`] from its view of the suspended tenants, after each read of that view that
//! succeeded ([`Unparker::round`]), never on a stale one:
//!
//! - **Edge:** the tenants that left the view since the last fresh read go into a pending set, and
//!   each round drains it first, one page ([`crate::Config::bury_page`], `ZN_JOBS_BURY_PAGE`) per
//!   round trip ([`Worker::unpark_page`]); a tenant leaves the set on a page that makes fewer jobs
//!   ready than it may (#825). A page is also short when another transaction changed one of its jobs
//!   meanwhile; then the rest of its parked jobs wait for the next full pass, as does a job another
//!   transaction held. No listing is needed: their ids are known.
//! - **Full pass:** on the first round and then every [`UnparkConfig::pass`]
//!   (`ZN_JOBS_UNPARK_PASS_S`), the tenants holding parked jobs are listed
//!   (`zn_sql::Db::parked_tenants`, one statement per 10,000 of them, each within the visit bound
//!   `ZN_JOBS_VISIT_MS`) and those the view does not refuse as suspended join the pending set, page by
//!   page: a reactivation no round saw (a restart, or a worker whose view was still older parking a
//!   tenant again after another unparked it) is caught within one pass. A failed pass keeps the pages
//!   it listed, the round still drains the pending set, and the pass is tried again after the
//!   worker's retry window for its consecutive failures, half of it plus up to as much jitter, at
//!   most one [`UnparkConfig::pass`], so a failing listing is never sent every round.
//! - A failed pass and a failed page each count in `zn_jobs_failures_total{failure="unpark"}`, also
//!   when both fail in one round, which answers only the pass's error.
//! - Each round sends at most [`UnparkConfig::pages`] (`ZN_JOBS_UNPARK_PAGES`) unpark pages, so
//!   a reactivation never does unbounded work in one round (rule 18); the rest wait for the next one,
//!   starting after the tenant the last one served, so one large tenant never holds the others back.
//!
//! Round trips (rule 17): a round with nothing pending and no pass due sends nothing; an edge round
//! sends one round trip per unpark page and no listing; a pass adds one listing statement per 10,000
//! tenants holding parked jobs (1 when none are).

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;
use zn_sql::queue;
use zn_sql::{End, Item, Opening, Wave};

use crate::Worker;
use crate::error::JobsError;
use crate::metrics::Failure;

/// Unpark pages per round by default (`ZN_JOBS_UNPARK_PAGES`).
pub const UNPARK_PAGES: u32 = 100;
/// The most unpark pages per round (`ZN_JOBS_UNPARK_PAGES`).
pub const MAX_UNPARK_PAGES: u32 = 10_000;
/// The time between two full passes by default (`ZN_JOBS_UNPARK_PASS_S`).
pub const UNPARK_PASS: Duration = Duration::from_mins(1);
/// The longest time between two full passes (`ZN_JOBS_UNPARK_PASS_S`): a day.
pub const MAX_UNPARK_PASS: Duration = Duration::from_hours(24);

/// How an [`Unparker`] paces its rounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnparkConfig {
    /// The most unpark pages one round sends (`ZN_JOBS_UNPARK_PAGES`, 1 to
    /// [`MAX_UNPARK_PAGES`], else `ZN-J747`).
    pub pages: u32,
    /// The time between two full passes (`ZN_JOBS_UNPARK_PASS_S`, 1 s to [`MAX_UNPARK_PASS`], whole
    /// seconds, else `ZN-J748`).
    pub pass: Duration,
}

impl Default for UnparkConfig {
    fn default() -> Self {
        Self {
            pages: UNPARK_PAGES,
            pass: UNPARK_PASS,
        }
    }
}

/// `ZN-J747` unless `config.pages` is 1 to [`MAX_UNPARK_PAGES`]; `ZN-J748` unless `config.pass` is
/// whole seconds from 1 to [`MAX_UNPARK_PASS`].
///
/// # Errors
/// As above, naming the setting, its value and its range.
pub fn check_unpark(config: &UnparkConfig) -> Result<(), JobsError> {
    if !(1..=MAX_UNPARK_PAGES).contains(&config.pages) {
        return Err(JobsError::UnparkPages(config.pages));
    }
    let whole = config.pass.subsec_nanos() == 0;
    if !whole || config.pass < Duration::from_secs(1) || config.pass > MAX_UNPARK_PASS {
        return Err(JobsError::UnparkPass(config.pass));
    }
    Ok(())
}

/// What one [`Unparker::round`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unparked {
    /// Unpark pages it sent (at most [`UnparkConfig::pages`]).
    pub pages: u32,
    /// Jobs they made ready again.
    pub jobs: u64,
    /// When it ran a full pass: how many tenants hold parked jobs (suspended ones included).
    pub listed: Option<usize>,
    /// Tenants still pending after it.
    pub pending: usize,
}

/// The unpark side of parked jobs, one per worker process (the module's docs).
#[derive(Debug)]
pub struct Unparker {
    worker: Worker,
    config: UnparkConfig,
    /// Tenants left out of the suspended view whose parked jobs are not all made ready yet.
    pending: BTreeSet<i64>,
    /// The tenant the last round served last: the next starts after it.
    cursor: Option<i64>,
    /// When the next full pass is due; `None` before the first.
    next_pass: Option<Instant>,
    /// Full passes failed in a row since the last that succeeded: the retry's backoff.
    pass_failures: i64,
}

impl Unparker {
    /// An unparker sending its statements through `worker` (its pool, its burial page as the
    /// unpark page, its visit bound on each round trip, its metrics).
    ///
    /// # Errors
    /// `ZN-J747` or `ZN-J748` ([`check_unpark`]).
    pub fn new(worker: Worker, config: UnparkConfig) -> Result<Self, JobsError> {
        check_unpark(&config)?;
        Ok(Self {
            worker,
            config,
            pending: BTreeSet::new(),
            cursor: None,
            next_pass: None,
            pass_failures: 0,
        })
    }

    /// One round after a read of the host's suspended view that succeeded, at `now`: `resumed` the
    /// tenants that left the view since the last such read, `suspended` the view itself. Pending
    /// tenants suspended again are dropped; a full pass runs when due; then at most
    /// [`UnparkConfig::pages`] unpark pages, each three statements in a transaction of one round trip
    /// ([`Worker::unpark_page`]), drain the pending set. Call it only on a fresh view:
    /// on a stale one nothing may be unparked, since a tenant suspended meanwhile would be unparked.
    ///
    /// # Errors
    /// `ZN-J701` when a statement failed, `ZN-J709` when one ran past the visit bound
    /// (`ZN_JOBS_VISIT_MS`): the pending set keeps what was not done. A failed pass keeps the pages
    /// it listed, the pending set is still drained, and the pass's error is answered after it (the
    /// drain's when the pass succeeded); the pass is tried again after its backoff (the module's
    /// docs).
    pub async fn round(
        &mut self,
        resumed: &[TenantId],
        suspended: impl Fn(TenantId) -> bool,
        now: Instant,
    ) -> Result<Unparked, JobsError> {
        self.pending.extend(resumed.iter().map(|t| t.0));
        self.pending.retain(|t| !suspended(TenantId(*t)));
        let mut done = Unparked::default();
        let mut failed = None;
        if self.next_pass.is_none_or(|at| now >= at) {
            match self.pass(&suspended).await {
                Ok(listed) => {
                    done.listed = Some(listed);
                    self.pass_failures = 0;
                    self.next_pass = now.checked_add(self.config.pass);
                }
                Err(e) => {
                    self.pass_failures = self.pass_failures.saturating_add(1);
                    self.next_pass = now.checked_add(self.pass_retry());
                    self.worker.failed(Failure::Unpark);
                    failed = Some(e);
                }
            }
        }
        let drained = self.drain(&mut done).await;
        if drained.is_err() {
            self.worker.failed(Failure::Unpark);
        }
        done.pending = self.pending.len();
        match (failed, drained) {
            (Some(e), _) | (None, Err(e)) => Err(e),
            (None, Ok(())) => Ok(done),
        }
    }

    /// Tenants pending now.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// The full pass: every tenant holding parked jobs is counted (`zn_jobs_parked_tenants`) and
    /// those `suspended` does not refuse join the pending set, a keyset page of
    /// [`zn_sql::across::MAX_PARKED_LIMIT`] at a time, each page within the visit bound, so a pass
    /// never runs past its bound however many tenants hold parked jobs (rule 18). A failed page
    /// keeps the pages before it in the pending set.
    async fn pass(&mut self, suspended: &impl Fn(TenantId) -> bool) -> Result<usize, JobsError> {
        let bound = self.worker.inner.config.visit;
        let limit = zn_sql::across::MAX_PARKED_LIMIT;
        let full = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut listed = 0_usize;
        let mut after = None;
        loop {
            let page = self.worker.inner.db.parked_tenants(after, limit);
            let page = tokio::time::timeout(bound, page)
                .await
                .map_err(|_| JobsError::TimedOut(bound))??;
            listed = listed.saturating_add(page.len());
            self.pending
                .extend(page.iter().filter(|t| !suspended(**t)).map(|t| t.0));
            if page.len() < full {
                break;
            }
            after = page.last().copied();
        }
        self.worker.inner.metrics.parked_tenants(listed);
        Ok(listed)
    }

    /// The wait before a failed pass is tried again: half the worker's retry window for the
    /// failures in a row ([`crate::Config::retry_window`]) plus up to as much jitter, at most
    /// [`UnparkConfig::pass`].
    fn pass_retry(&self) -> Duration {
        let window = self.worker.inner.config.retry_window(self.pass_failures);
        let half = window / 2;
        half.saturating_add(zn_sql::db::jitter(half))
            .min(self.config.pass)
    }

    /// Unpark pages for the pending tenants after the cursor, round to it, until the budget is
    /// spent; a tenant leaves the set on a page that made fewer jobs ready than it may.
    async fn drain(&mut self, done: &mut Unparked) -> Result<(), JobsError> {
        let page = u64::from(self.worker.inner.config.bury_page);
        let after = self.cursor.unwrap_or(i64::MIN);
        let order: Vec<i64> = self
            .pending
            .range(after.saturating_add(1)..)
            .chain(self.pending.range(..=after))
            .copied()
            .collect();
        for tenant in order {
            loop {
                if done.pages >= self.config.pages {
                    return Ok(());
                }
                done.pages += 1;
                self.cursor = Some(tenant);
                let n = self.worker.unpark_page(TenantId(tenant)).await?;
                done.jobs += n;
                if n < page {
                    self.pending.remove(&tenant);
                    break;
                }
            }
        }
        Ok(())
    }
}

impl Worker {
    /// Makes up to one burial page (`ZN_JOBS_BURY_PAGE`) of `tenant`'s parked jobs ready again in a
    /// transaction of its own, and its schedules that missed a firing while it was not admitted due
    /// now ([`queue::wake_missed_item`], #994; a second page finds none): `BEGIN`, the wait for the
    /// tenant's running tick, the page, the wake and `COMMIT` in one round trip, within the visit
    /// bound; how many jobs it made ready (`zn_jobs_unparked_total`). The wait
    /// ([`queue::tick_wait_item`], bounded by the lane's lock timeout) comes first: a tick that read
    /// the states before the page commits its marks before the wake reads them, none starts until the
    /// page ends, and no job row is held meanwhile.
    ///
    /// # Errors
    /// `ZN-J701` when it failed (a tick lock not had in time too), `ZN-J709` past the visit bound (the page rolled back or committed
    /// whole; a second page changes only what is still parked).
    pub async fn unpark_page(&self, tenant: TenantId) -> Result<u64, JobsError> {
        let config = &self.inner.config;
        let mut wave = Wave::new();
        wave.push(Item::Fixed(queue::tick_wait_item(tenant)));
        let at = wave.push(Item::Fixed(queue::unpark_item(tenant, config.bury_page)));
        wave.push(Item::Fixed(queue::wake_missed_item(tenant)));
        let write = self
            .inner
            .db
            .write(tenant, Opening::default(), wave, End::Commit);
        let answers = tokio::time::timeout(config.visit, write)
            .await
            .map_err(|_| JobsError::TimedOut(config.visit))?
            .map_err(|e| e.error)?;
        let n = queue::unparked_of(answers.get(at))?;
        self.inner.metrics.unparked(n);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_are_refused_outside_their_ranges_with_their_codes() {
        let check = |pages: u32, pass: Duration| {
            check_unpark(&UnparkConfig { pages, pass }).map_err(|e| e.to_string())
        };
        let secs = Duration::from_secs;
        assert_eq!(check(UNPARK_PAGES, UNPARK_PASS), Ok(()));
        assert_eq!(check(1, secs(1)), Ok(()), "both at their floor");
        assert_eq!(
            check(MAX_UNPARK_PAGES, MAX_UNPARK_PASS),
            Ok(()),
            "both at their top"
        );
        assert!(
            check(0, UNPARK_PASS).is_err_and(|e| e.starts_with("ZN-J747: ZN_JOBS_UNPARK_PAGES ")
                && e.contains("1 and 10000")
                && e.ends_with("not 0")),
            "{:?}",
            check(0, UNPARK_PASS)
        );
        assert!(
            check(MAX_UNPARK_PAGES + 1, UNPARK_PASS)
                .is_err_and(|e| e.starts_with("ZN-J747:") && e.ends_with("not 10001"))
        );
        assert!(
            check(UNPARK_PAGES, Duration::ZERO)
                .is_err_and(|e| e.starts_with("ZN-J748: ZN_JOBS_UNPARK_PASS_S ")
                    && e.contains("1 and 86400")),
            "{:?}",
            check(UNPARK_PAGES, Duration::ZERO)
        );
        assert!(
            check(UNPARK_PAGES, MAX_UNPARK_PASS + secs(1))
                .is_err_and(|e| e.starts_with("ZN-J748:") && e.ends_with("not 86401 s"))
        );
        assert!(
            check(UNPARK_PAGES, Duration::from_millis(1500))
                .is_err_and(|e| e.starts_with("ZN-J748:")),
            "whole seconds only"
        );
        assert_eq!(UnparkConfig::default().pages, UNPARK_PAGES);
        assert_eq!(UnparkConfig::default().pass, UNPARK_PASS);
    }
}
