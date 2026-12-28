//! Jobs that commit page by page inside one lease (docs/decisions.md 2.3 "Bulk jobs", #833 step
//! 5a): a delete job's walk, and any job too big for one transaction that keeps one queue row for
//! its whole life. Each page runs in its own transaction on the job lane (its id taken in its first
//! statement, its statement timeout the lease left plus half the margin, as a plain job's) and
//! commits with one guard ahead of its `COMMIT`, in one round trip:
//!
//! - [`Step::More`]: the lease check ([`zn_sql::queue::lease_held`]); a lease no longer the
//!   worker's rolls the page back and stops the run ([`Outcome::LeaseLost`]). Then the run yields
//!   once its slice ([`Pace::run`], cut at the lease's deadline) would pass during the pause and a
//!   page as long as its longest so far, so no page starts with too little lease left: the job is
//!   `ready` again after the pause, at least [`crate::MIN_LATER`], the attempt its lease took
//!   given back. Else it pauses ([`Pace::pause`]) holding no transaction and no connection, only
//!   its writer slot; a pause of [`crate::MIN_LATER`] or more gives the job back instead, so the
//!   slot is free. A worker that is stopping, or a tenant the host's admission check
//!   ([`Admission`]) no longer admits for the kind, gives the job back with that commit too
//!   ([`Halt`]); both are also asked before every page, so a run halted in a pause or before its
//!   first page writes no page more.
//! - [`Step::Wait`]: the held release ([`zn_sql::queue::release_held`]): the page's work kept, the
//!   job `ready` again after the wait (at least [`crate::MIN_LATER`]; above [`crate::MAX_LATER`]
//!   the page rolls back and the job is buried, `ZN-J713`), the attempt given back.
//! - [`Step::Done`]: the job's completion ([`zn_sql::queue::complete_held`]) with its last page.
//! - A failure rolls the page back and releases the job as a plain job's failure would (a
//!   [`Failure::Later`] waits with the page rolled back), except that a run which committed a page
//!   before a retryable failure or the end of its lease gives its attempt back
//!   ([`zn_sql::queue::Release::Progressed`]): only runs that fail before any progress spend
//!   attempts. A cut at shutdown drops the page in flight only: every page before it committed.
//!
//! So a page costs the handler's statements and one guard statement, no round trip more than its
//! `COMMIT`; a run of any size keeps one queue row, and a slice never holds a connection while it
//! pauses.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;
use zn_sql::queue::{self, Leased, Release};
use zn_sql::{DbError, End, Item, Opening, Tx, Wave};

use crate::handler::Failure;
use crate::job::Job;
use crate::worker::{Admit, Outcome, Worker};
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
/// deadline less its margin; [`MIN_BULK_RUN`] to [`MAX_BULK_RUN`]) and how long it pauses between
/// pages (`pause`, at most [`MAX_BULK_PAUSE`]): the host's settings (`ZN_BULK_RUN_S`,
/// `ZN_BULK_PAUSE_MS`), checked there, and checked again by [`crate::Worker::new`] (`ZN-J713`).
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

/// What the run does after a committed [`Step::More`] page at `now`, the slice ending at `stop`,
/// its longest page so far `longest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum After {
    /// The next page at once.
    Next,
    /// The next page after this pause, holding nothing but the writer slot.
    Sleep(Duration),
    /// Give the job back, `ready` again after this wait: the slice is spent (or a page as long as
    /// the longest so far would pass it), or the pause is long enough to free the slot.
    Release(Duration),
}

/// The run's next move after a page that went on (see the module text): a slice spent waits the
/// pause too, at least [`MIN_LATER`] (#898).
pub(crate) fn after(now: Instant, stop: Instant, pause: Duration, longest: Duration) -> After {
    let next_ends = now
        .checked_add(pause)
        .and_then(|resume| resume.checked_add(longest));
    if next_ends.is_none_or(|end| end >= stop) {
        After::Release(pause.max(MIN_LATER))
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
    // Whether this run committed a page (a failure then gives its attempt back), and its longest
    // page from asking for a connection to the page's answer (no page starts that would not fit).
    let mut progressed = false;
    let mut longest = Duration::ZERO;
    loop {
        if let Some(halt) = halted(worker, tenant, &row.kind) {
            return give_back(worker, tenant, row, halt).await;
        }
        let started = Instant::now();
        let left = deadline.saturating_duration_since(started);
        if left.is_zero() {
            return fail(worker, tenant, row, &timed_out(), progressed).await;
        }
        let opening = Opening {
            statement: Some(left + config.margin() / 2),
            lock: None,
            ..Opening::default()
        };
        let opened = worker.inner.db.begin_with(tenant, opening);
        let Ok(begun) = tokio::time::timeout_at(until, opened).await else {
            return fail(worker, tenant, row, &timed_out(), progressed).await;
        };
        let tx = begun?;
        // As a plain job: a connection that came at the deadline runs nothing.
        if Instant::now() >= deadline {
            drop(tx);
            return fail(worker, tenant, row, &timed_out(), progressed).await;
        }
        let step = match tokio::time::timeout_at(until, handler.page(job, &tx)).await {
            Ok(Ok(step)) => step,
            Ok(Err(failure)) => {
                drop(tx.rollback().await);
                return fail(worker, tenant, row, &failure, progressed).await;
            }
            Err(_) => {
                // As a plain job: closing the connection cannot wait behind the statement.
                drop(tx);
                return fail(worker, tenant, row, &timed_out(), progressed).await;
            }
        };
        longest = longest.max(started.elapsed());
        // The commit's guard: a page that waits, or that goes on past its slice or into a pause
        // long enough to free the slot, or while the run is halted, gives the job back with its
        // `COMMIT`.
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
            Step::More => goes_on(worker, tenant, row, slice_end, pace.pause, longest),
        };
        if !commit(tx, item, row).await? {
            return Ok(Outcome::LeaseLost);
        }
        progressed = true;
        metrics.bulk_page(kind);
        match then {
            Then::Goes(After::Sleep(pause)) => tokio::time::sleep(pause).await,
            Then::Goes(_) => {}
            given_back => return Ok(gave_back(worker, row, given_back)),
        }
    }
}

/// The guard of a page that went on, and what follows its commit: the job given back when the run
/// is halted ([`halted`]) or [`after`] says so, else the lease check.
fn goes_on(
    worker: &Worker,
    tenant: TenantId,
    row: &Leased,
    slice_end: Instant,
    pause: Duration,
    longest: Duration,
) -> (zn_sql::Fixed, Then) {
    if let Some(halt) = halted(worker, tenant, &row.kind) {
        return (later(tenant, row, halt.wait()), Then::Halts(halt));
    }
    match after(Instant::now(), slice_end, pause, longest) {
        After::Release(wait) => {
            let wait = wait.min(MAX_LATER);
            (later(tenant, row, wait), Then::Yields(wait))
        }
        goes => (
            queue::lease_held(tenant, row.id, &row.token),
            Then::Goes(goes),
        ),
    }
}

/// Counts and logs a run that gave its job back with its last page's commit.
fn gave_back(worker: &Worker, row: &Leased, then: Then) -> Outcome {
    let metrics = &worker.inner.metrics;
    let kind = metrics.kind(&row.kind);
    match then {
        Then::Halts(halt) => {
            metrics.bulk_yield(kind);
            halt.log(row);
        }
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
        }
        Then::Goes(_) => {}
    }
    Outcome::Later
}

/// What follows a page's commit.
#[derive(Debug, Clone, Copy)]
enum Then {
    /// The handler asked to wait: the job was given back.
    Waits(Duration),
    /// The slice is spent or the pause frees the slot: the job was given back.
    Yields(Duration),
    /// The worker is stopping or the tenant is no longer admitted: the job was given back.
    Halts(Halt),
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

// ── the pace's range, halts and a failure after progress | #898 ──

/// The shortest slice (`ZN_BULK_RUN_S`).
pub const MIN_BULK_RUN: Duration = Duration::from_secs(1);
/// The longest slice: below the default lease of 300 s less its margin of 5 s, so a slice ends
/// before the lease's deadline cuts it.
pub const MAX_BULK_RUN: Duration = Duration::from_secs(290);
/// The slice when `ZN_BULK_RUN_S` is unset.
pub const BULK_RUN: Duration = Duration::from_secs(30);
/// The longest pause between pages (`ZN_BULK_PAUSE_MS`); from zero.
pub const MAX_BULK_PAUSE: Duration = Duration::from_mins(1);
/// The pause when `ZN_BULK_PAUSE_MS` is unset.
pub const BULK_PAUSE: Duration = Duration::from_millis(50);

impl Pace {
    /// Why this pace is outside its range: the slice outside [`MIN_BULK_RUN`] to
    /// [`MAX_BULK_RUN`], or the pause above [`MAX_BULK_PAUSE`].
    ///
    /// # Errors
    /// The reason, naming the setting and its range.
    pub(crate) fn check(&self) -> Result<(), String> {
        if !(MIN_BULK_RUN..=MAX_BULK_RUN).contains(&self.run) {
            return Err(format!(
                "its slice of {:.3} s is outside {} to {} s (ZN_BULK_RUN_S)",
                self.run.as_secs_f64(),
                MIN_BULK_RUN.as_secs(),
                MAX_BULK_RUN.as_secs()
            ));
        }
        if self.pause > MAX_BULK_PAUSE {
            return Err(format!(
                "its pause of {:.3} s is above {} ms (ZN_BULK_PAUSE_MS)",
                self.pause.as_secs_f64(),
                MAX_BULK_PAUSE.as_millis()
            ));
        }
        Ok(())
    }
}

impl Default for Pace {
    fn default() -> Self {
        Self::new(BULK_RUN, BULK_PAUSE)
    }
}

/// The host's admission check for a tenant, asked again before every page of a bulk job as an
/// import's is between pages (docs/decisions.md 2.3 "Bulk jobs", 3.1): the server's is the check
/// that also feeds its due listing. A tenant it no longer admits for the job's kind (held,
/// suspended, a stale view) writes no page more; the job is given back.
pub trait Admission: Send + Sync + 'static {
    fn admit(&self, tenant: TenantId) -> Admit;
}

impl<F: Fn(TenantId) -> Admit + Send + Sync + 'static> Admission for F {
    fn admit(&self, tenant: TenantId) -> Admit {
        self(tenant)
    }
}

/// Why a run gives its job back at a page boundary, whatever its slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Halt {
    /// The worker is stopping: the job is `ready` again at once, for the next worker.
    Stopping,
    /// The host's admission check no longer admits the tenant for the kind: `ready` again after
    /// [`MIN_LATER`]; a held tenant's due listing leases it again once released, a suspended one's
    /// parks it.
    Refused,
}

impl Halt {
    fn wait(self) -> Duration {
        match self {
            Self::Stopping => Duration::ZERO,
            Self::Refused => MIN_LATER,
        }
    }

    fn log(self, row: &Leased) {
        tracing::info!(
            job = row.id,
            kind = %row.kind,
            stopping = self == Self::Stopping,
            "job given back at a page boundary"
        );
    }
}

/// Whether the run must give its job back now: the worker is stopping, or the host's admission
/// check does not admit `tenant` for `kind` (no check at all admits nothing; `Handlers::check`
/// refuses a bulk kind without one).
fn halted(worker: &Worker, tenant: TenantId, kind: &str) -> Option<Halt> {
    if worker.inner.stopping.load(Ordering::Acquire) {
        return Some(Halt::Stopping);
    }
    let handlers = &worker.inner.handlers;
    let admitted = handlers
        .admission()
        .is_some_and(|a| a.admit(tenant).kind(kind, handlers));
    (!admitted).then_some(Halt::Refused)
}

/// Gives the job back between pages (no page in flight), in its own write: `ready` again after the
/// halt's wait, the attempt its lease took given back.
async fn give_back(
    worker: &Worker,
    tenant: TenantId,
    row: &Leased,
    halt: Halt,
) -> Result<Outcome, DbError> {
    let how = Release::Later { delay: halt.wait() };
    if !worker.release_write(tenant, row, &how).await? {
        return Ok(Outcome::LeaseLost);
    }
    let metrics = &worker.inner.metrics;
    metrics.bulk_yield(metrics.kind(&row.kind));
    halt.log(row);
    Ok(Outcome::Later)
}

/// Releases the job after `failure`: as a plain job's failure, except that a retryable failure (or
/// the end of the lease) after a committed page gives the attempt back
/// ([`Worker::release_progressed`]).
async fn fail(
    worker: &Worker,
    tenant: TenantId,
    row: &Leased,
    failure: &Failure,
    progressed: bool,
) -> Result<Outcome, DbError> {
    match failure {
        Failure::Retry(cause) if progressed => worker.release_progressed(tenant, row, cause).await,
        _ => worker.release(tenant, row, failure).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Duration = Duration::ZERO;

    #[test]
    fn a_page_that_goes_on_pauses_or_gives_the_job_back() {
        let now = Instant::now();
        let stop = now + Duration::from_secs(30);
        let ms = Duration::from_millis;
        assert_eq!(after(now, stop, Duration::ZERO, NONE), After::Next);
        assert_eq!(after(now, stop, ms(50), NONE), After::Sleep(ms(50)));
        assert_eq!(
            after(now, stop, MIN_LATER.saturating_sub(ms(1)), NONE),
            After::Sleep(MIN_LATER.saturating_sub(ms(1)))
        );
        assert_eq!(after(now, stop, MIN_LATER, NONE), After::Release(MIN_LATER));
        assert_eq!(after(now, stop, ms(5_000), NONE), After::Release(ms(5_000)));
    }

    #[test]
    fn a_slice_spent_before_the_pause_ends_yields() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let stop = now + ms(40);
        assert_eq!(
            after(now, stop, ms(50), NONE),
            After::Release(MIN_LATER),
            "the pause passes it"
        );
        assert_eq!(
            after(now, stop, ms(40), NONE),
            After::Release(MIN_LATER),
            "at the end"
        );
        assert_eq!(after(now, stop, ms(39), NONE), After::Sleep(ms(39)));
        assert_eq!(
            after(stop, stop, Duration::ZERO, NONE),
            After::Release(MIN_LATER),
            "spent"
        );
        assert_eq!(
            after(now, stop, Duration::MAX, NONE),
            After::Release(Duration::MAX),
            "no overflow"
        );
    }

    #[test]
    fn a_slice_spent_keeps_a_pause_longer_than_the_shortest_wait() {
        let now = Instant::now();
        let stop = now + Duration::from_millis(40);
        let long = MIN_LATER + Duration::from_secs(4);
        assert_eq!(after(now, stop, long, NONE), After::Release(long));
        assert_eq!(after(stop, stop, long, NONE), After::Release(long), "spent");
        assert_eq!(
            after(now, stop, MIN_LATER, NONE),
            After::Release(MIN_LATER),
            "at the shortest wait"
        );
    }

    #[test]
    fn no_page_starts_that_would_pass_the_slice() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let stop = now + ms(1_000);
        // The longest page so far, after the pause, must end before the slice does.
        assert_eq!(after(now, stop, ms(50), ms(949)), After::Sleep(ms(50)));
        assert_eq!(
            after(now, stop, ms(50), ms(950)),
            After::Release(MIN_LATER),
            "it would end at the slice's end"
        );
        assert_eq!(after(now, stop, NONE, ms(999)), After::Next);
        assert_eq!(after(now, stop, NONE, ms(1_000)), After::Release(MIN_LATER));
        assert_eq!(
            after(now, stop, NONE, Duration::MAX),
            After::Release(MIN_LATER),
            "no overflow"
        );
    }

    #[test]
    fn a_pace_keeps_its_slice_and_pause() {
        let pace = Pace::new(Duration::from_secs(30), Duration::from_millis(50));
        assert_eq!(pace.run(), Duration::from_secs(30));
        assert_eq!(pace.pause(), Duration::from_millis(50));
        assert_eq!(Pace::default(), Pace::new(BULK_RUN, BULK_PAUSE));
        assert_eq!(Pace::default().check(), Ok(()));
    }

    #[test]
    fn a_pace_is_checked_at_its_edges() {
        let ok = |run, pause| Pace::new(run, pause).check();
        let ms = Duration::from_millis;
        assert_eq!(ok(MIN_BULK_RUN, NONE), Ok(()));
        assert_eq!(ok(MAX_BULK_RUN, MAX_BULK_PAUSE), Ok(()));
        let short = ok(MIN_BULK_RUN.saturating_sub(ms(1)), NONE);
        assert!(
            short
                .as_ref()
                .is_err_and(|e| e.contains("0.999 s is outside 1 to 290 s (ZN_BULK_RUN_S)")),
            "{short:?}"
        );
        assert!(ok(NONE, NONE).is_err(), "no slice");
        assert!(ok(MAX_BULK_RUN + ms(1), NONE).is_err());
        let long = ok(BULK_RUN, MAX_BULK_PAUSE + ms(1));
        assert!(
            long.as_ref()
                .is_err_and(|e| e.contains("60.001 s is above 60000 ms (ZN_BULK_PAUSE_MS)")),
            "{long:?}"
        );
    }

    #[test]
    fn the_longest_slice_ends_before_the_default_lease_does() {
        let config = crate::Config::default();
        let deadline = config.lease.saturating_sub(config.margin());
        assert_eq!(deadline, Duration::from_secs(295));
        assert!(MAX_BULK_RUN < deadline, "{MAX_BULK_RUN:?} < {deadline:?}");
        assert!(BULK_RUN <= MAX_BULK_RUN && MIN_BULK_RUN <= BULK_RUN);
        assert!(BULK_PAUSE <= MAX_BULK_PAUSE && MAX_BULK_PAUSE <= MAX_LATER);
    }

    #[test]
    fn a_halt_waits_by_its_cause() {
        assert_eq!(Halt::Stopping.wait(), Duration::ZERO);
        assert_eq!(Halt::Refused.wait(), MIN_LATER);
        let admit = |_: TenantId| Admit::FrameworkOnly;
        assert_eq!(admit.admit(TenantId(1)), Admit::FrameworkOnly);
    }
}
