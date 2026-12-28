//! Jobs that commit page by page inside one lease (docs/decisions.md 2.3 "Bulk jobs", #833 step
//! 5a): a delete job's walk, and any job too big for one transaction that keeps one queue row for
//! its whole life. Each page runs in its own transaction on the job lane (its id taken in its first
//! statement, its statement timeout the lease left plus half the margin, as a plain job's) and
//! commits with one guard ahead of its `COMMIT`, in one round trip:
//!
//! - [`Step::More`]: the lease check ([`zn_sql::queue::lease_held`]); a lease no longer the
//!   worker's rolls the page back and stops the run ([`Outcome::LeaseLost`]). Then the run yields
//!   once its slice ([`Pace::run`], cut at the lease's deadline) would pass during the pause: the
//!   job is `ready` again after [`crate::MIN_LATER`], the attempt its lease took given back. Else
//!   it pauses ([`Pace::pause`]) holding no transaction and no connection, only its writer slot; a
//!   pause of [`crate::MIN_LATER`] or more gives the job back instead, so the slot is free.
//! - [`Step::Wait`]: the held release ([`zn_sql::queue::release_held`]): the page's work kept, the
//!   job `ready` again after the wait (at least [`crate::MIN_LATER`]; above [`crate::MAX_LATER`]
//!   the page rolls back and the job is buried, `ZN-J713`), the attempt given back.
//! - [`Step::Done`]: the job's completion ([`zn_sql::queue::complete_held`]) with its last page.
//! - A failure rolls the page back and releases the job as a plain job's failure would (a
//!   [`Failure::Later`] waits with the page rolled back). A cut at shutdown drops the page in
//!   flight only: every page before it committed.
//!
//! So a page costs the handler's statements and one guard statement, no round trip more than its
//! `COMMIT`; a run of any size keeps one queue row, and a slice never holds a connection while it
//! pauses.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;
use zn_sql::queue::{self, Leased, Release};
use zn_sql::{DbError, End, Item, Opening, Tx, Wave};

use crate::handler::Failure;
use crate::job::Job;
use crate::worker::{Outcome, Worker};
use crate::{MAX_LATER, MIN_LATER};

/// The future of [`BulkHandler::page`].
pub type Paging<'a> = Pin<Box<dyn Future<Output = Result<Step, Failure>> + Send + 'a>>;

/// What a page asks for once its statements ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Commit the page and go on with the next one.
    More,
    /// Commit the page and run again this long after now (the database clock), the attempt given
    /// back: a fence that has not passed, a phase another job holds.
    Wait(Duration),
    /// Commit the page and mark the job done.
    Done,
}

/// Runs a job one page at a time. Everything a page writes goes through `tx`, the page's own
/// transaction, which commits with the step it answers; the handler finds where it stopped in its
/// own rows (a delete job's cursor), so a page cut at any point is simply run again.
pub trait BulkHandler: Send + Sync + 'static {
    fn page<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Paging<'a>;
}

/// How long one run of a bulk job goes before it gives its slot back (`run`, cut at the lease's
/// deadline less its margin) and how long it pauses between pages (`pause`): the host's settings
/// (`ZN_BULK_RUN_S`, `ZN_BULK_PAUSE_MS`), checked there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    run: Duration,
    pause: Duration,
}

impl Pace {
    #[must_use]
    pub const fn new(run: Duration, pause: Duration) -> Self {
        Self { run, pause }
    }

    /// The slice.
    #[must_use]
    pub const fn run(&self) -> Duration {
        self.run
    }

    /// The pause between pages.
    #[must_use]
    pub const fn pause(&self) -> Duration {
        self.pause
    }
}

/// What the run does after a committed [`Step::More`] page at `now`, the slice ending at `stop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum After {
    /// The next page at once.
    Next,
    /// The next page after this pause, holding nothing but the writer slot.
    Sleep(Duration),
    /// Give the job back, `ready` again after this wait: the slice is spent, or the pause is
    /// long enough to free the slot.
    Release(Duration),
}

/// The run's next move after a page that went on (see the module text).
pub(crate) fn after(now: Instant, stop: Instant, pause: Duration) -> After {
    if now.checked_add(pause).is_none_or(|resume| resume >= stop) {
        After::Release(MIN_LATER)
    } else if pause >= MIN_LATER {
        After::Release(pause)
    } else if pause.is_zero() {
        After::Next
    } else {
        After::Sleep(pause)
    }
}

/// Runs leased bulk job `row` (`job` its principal and payload) page by page until it is done,
/// waits, yields, fails or loses its lease, or `deadline` (the lease's end less its margin) comes.
pub(crate) async fn run(
    worker: &Worker,
    tenant: TenantId,
    row: &Leased,
    job: &Job,
    deadline: Instant,
    handler: &dyn BulkHandler,
    pace: Pace,
) -> Result<Outcome, DbError> {
    let config = worker.inner.config;
    let metrics = &worker.inner.metrics;
    let kind = metrics.kind(&row.kind);
    let timed_out = || {
        Failure::Retry(format!(
            "{}: the job reached the end of its lease of {:.1} s and was stopped",
            crate::code::TIMED_OUT,
            config.lease.as_secs_f64()
        ))
    };
    let slice_end = Instant::now()
        .checked_add(pace.run)
        .map_or(deadline, |end| end.min(deadline));
    let until = tokio::time::Instant::from_std(deadline);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return worker.release(tenant, row, &timed_out()).await;
        }
        let opening = Opening {
            statement: Some(left + config.margin() / 2),
            lock: None,
            ..Opening::default()
        };
        let opened = worker.inner.db.begin_with(tenant, opening);
        let Ok(begun) = tokio::time::timeout_at(until, opened).await else {
            return worker.release(tenant, row, &timed_out()).await;
        };
        let tx = begun?;
        // As a plain job: a connection that came at the deadline runs nothing.
        if Instant::now() >= deadline {
            drop(tx);
            return worker.release(tenant, row, &timed_out()).await;
        }
        let step = match tokio::time::timeout_at(until, handler.page(job, &tx)).await {
            Ok(Ok(step)) => step,
            Ok(Err(failure)) => {
                drop(tx.rollback().await);
                return worker.release(tenant, row, &failure).await;
            }
            Err(_) => {
                // As a plain job: closing the connection cannot wait behind the statement.
                drop(tx);
                return worker.release(tenant, row, &timed_out()).await;
            }
        };
        // The commit's guard: a page that waits, or that goes on past its slice or into a pause
        // long enough to free the slot, gives the job back with its `COMMIT`.
        let (item, then) = match step {
            Step::Done => {
                let outcome = worker.finish(tx, row).await?;
                if outcome == Outcome::Done {
                    metrics.bulk_page(kind);
                }
                return Ok(outcome);
            }
            Step::Wait(wait) => {
                let Ok(delay) = crate::effect::later_delay(wait) else {
                    drop(tx.rollback().await);
                    return worker.release(tenant, row, &Failure::Later(wait)).await;
                };
                (later(tenant, row, delay), Then::Waits(delay))
            }
            Step::More => match after(Instant::now(), slice_end, pace.pause) {
                After::Release(wait) => {
                    let wait = wait.min(MAX_LATER);
                    (later(tenant, row, wait), Then::Yields(wait))
                }
                goes => (
                    queue::lease_held(tenant, row.id, &row.token),
                    Then::Goes(goes),
                ),
            },
        };
        if !commit(tx, item, row).await? {
            return Ok(Outcome::LeaseLost);
        }
        metrics.bulk_page(kind);
        match then {
            Then::Waits(wait) | Then::Yields(wait) => {
                if matches!(then, Then::Yields(_)) {
                    metrics.bulk_yield(kind);
                }
                tracing::info!(
                    job = row.id,
                    kind = %row.kind,
                    wait_s = wait.as_secs_f64(),
                    "job waits"
                );
                return Ok(Outcome::Later);
            }
            Then::Goes(After::Sleep(pause)) => tokio::time::sleep(pause).await,
            Then::Goes(_) => {}
        }
    }
}

/// What follows a page's commit.
#[derive(Debug, Clone, Copy)]
enum Then {
    /// The handler asked to wait: the job was given back.
    Waits(Duration),
    /// The slice is spent or the pause frees the slot: the job was given back.
    Yields(Duration),
    /// The run goes on.
    Goes(After),
}

/// The held release that gives the job back `wait` after now, the attempt not counted.
fn later(tenant: TenantId, row: &Leased, wait: Duration) -> zn_sql::Fixed {
    queue::release_held(tenant, row.id, &row.token, &Release::Later { delay: wait })
}

/// Commits a page with its guard `item` in one round trip: whether the lease was still the
/// worker's (else the page rolled back).
async fn commit(tx: Tx, item: zn_sql::Fixed, row: &Leased) -> Result<bool, DbError> {
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(item));
    match tx.finish(wave, End::Commit).await {
        Ok(_) => Ok(true),
        Err(e) if crate::worker::lost_lease(&e, at) => {
            tracing::warn!(
                code = crate::code::LEASE_LOST,
                job = row.id,
                "the lease ran out first; the page rolled back"
            );
            Ok(false)
        }
        Err(e) => Err(e.error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_that_goes_on_pauses_or_gives_the_job_back() {
        let now = Instant::now();
        let stop = now + Duration::from_secs(30);
        let ms = Duration::from_millis;
        assert_eq!(after(now, stop, Duration::ZERO), After::Next);
        assert_eq!(after(now, stop, ms(50)), After::Sleep(ms(50)));
        assert_eq!(
            after(now, stop, MIN_LATER.saturating_sub(ms(1))),
            After::Sleep(MIN_LATER.saturating_sub(ms(1)))
        );
        assert_eq!(after(now, stop, MIN_LATER), After::Release(MIN_LATER));
        assert_eq!(after(now, stop, ms(5_000)), After::Release(ms(5_000)));
    }

    #[test]
    fn a_slice_spent_before_the_pause_ends_yields() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let stop = now + ms(40);
        assert_eq!(
            after(now, stop, ms(50)),
            After::Release(MIN_LATER),
            "the pause passes it"
        );
        assert_eq!(
            after(now, stop, ms(40)),
            After::Release(MIN_LATER),
            "at the end"
        );
        assert_eq!(after(now, stop, ms(39)), After::Sleep(ms(39)));
        assert_eq!(
            after(stop, stop, Duration::ZERO),
            After::Release(MIN_LATER),
            "spent"
        );
        assert_eq!(
            after(now, stop, Duration::MAX),
            After::Release(MIN_LATER),
            "no overflow"
        );
    }

    #[test]
    fn a_pace_keeps_its_slice_and_pause() {
        let pace = Pace::new(Duration::from_secs(30), Duration::from_millis(50));
        assert_eq!(pace.run(), Duration::from_secs(30));
        assert_eq!(pace.pause(), Duration::from_millis(50));
    }
}
