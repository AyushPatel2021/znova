//! The worker (docs/decisions.md 2.3): per tenant visited, tick the schedules, bury jobs whose lease
//! ran out on their last attempt, lease due jobs of the kinds it handles and run each in one
//! transaction with its completion. A failure releases the job in a new transaction: back to `ready`
//! after a backoff with full jitter, or `dead`. Polling is the correctness path; [`Worker::wake`]
//! only shortens the wait.
//!
//! Jobs run on slots (`zn_fair::Fair`): one per writer connection of the worker's pool, one tenant at
//! most [`Config::per_tenant`] of them, so a tenant at its share never holds up another and a leased
//! job never waits for a connection behind its own tenant (the share is at most the pool's share
//! per tenant). A visit holds its slots before its first statement, so the tick and the lease never
//! wait for a connection either. The continuous loop is [`Worker::serve`] (`serve.rs`);
//! [`Worker::pass`] is one visit that waits for its jobs, for tests and simple callers.
//!
//! A job never runs past its lease: its deadline is the lease length after an instant taken before
//! the leasing transaction starts (the database's lease end counts from that start), less a
//! [`Config::margin`]. At the deadline the handler is stopped and its transaction dropped (closing
//! the connection, so no rollback waits behind a running statement), and the transaction's
//! `statement_timeout`, set in its `BEGIN` (`zn_sql::Opening`), ends any statement still running in
//! the database. So a job whose lease another worker can take is no longer running here.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::future::Future;
use std::hash::BuildHasher;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::Poll;
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use zn_fair::{Fair, FairStats, Share};
use zn_sql::query::TenantId;
use zn_sql::queue::{self, Leased};
use zn_sql::{Db, DbError, Opening, Tx, Waits};

use crate::error::{JobsError, code};
use crate::handler::{Failure, Handlers};
use crate::job::{FRAMEWORK_KINDS, Job, mismatch};
use crate::schedule::{MAX_SPREAD, Schedule, Ticked, tick_or_defer};

/// Most characters of a job's `last_error` (the column allows 2,000).
const ERROR_CHARS: usize = 1900;

/// How the worker paces itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// The wait between rounds when nothing wakes the worker and no job ends.
    pub poll: Duration,
    /// Jobs one tenant runs at once; at most the pool's share of writer connections per tenant
    /// (`zn_sql::Waits::share`, one less than the writers), `ZN-J708` otherwise. `None`: that share.
    pub per_tenant: Option<u32>,
    /// How long a lease lasts; a job still running shortly before it ends is stopped and retried.
    pub lease: Duration,
    /// The upper end of the wait before the first retry, doubled after each failed attempt up to
    /// `max_retry`; the wait itself is drawn uniformly below it (full jitter).
    pub first_retry: Duration,
    pub max_retry: Duration,
    /// At shutdown, how long jobs already running may take to finish before they are cut and
    /// released.
    pub grace: Duration,
    /// How long one tenant's visit (tick, bury, lease) may take before the worker logs `ZN-J709` and
    /// moves on; also the bound of the due listing (`ZN-J718`).
    pub visit: Duration,
    /// The most a schedule's firing is moved past its cron time, per tenant (at most
    /// [`MAX_SPREAD`], `ZN-J719`); zero fires at the exact cron time.
    pub spread: Duration,
    /// The most due schedule rows one due listing may read (`scan`, at most
    /// `zn_sql::across::MAX_DUE_SCAN`); the worker sizes its window with [`due_scan`] and refuses to
    /// start (`ZN-J720`) when the worst case does not fit.
    pub due_scan_max: u32,
    /// Tenants one poll of the due listing asks for (`ZN_JOBS_DUE_PAGE`, [`crate::DUE_PAGE`] by
    /// default, 1 to `zn_sql::across::MAX_DUE_LIMIT`, `ZN-J721`).
    pub due_page: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(1),
            per_tenant: None,
            lease: Duration::from_secs(300),
            first_retry: Duration::from_secs(30),
            max_retry: Duration::from_secs(3600),
            grace: Duration::from_secs(10),
            visit: Duration::from_secs(10),
            spread: Duration::from_hours(1),
            due_scan_max: zn_sql::across::MAX_DUE_SCAN,
            due_page: crate::DUE_PAGE,
        }
    }
}

impl Config {
    /// How long before its lease ends a job is stopped: a tenth of the lease, at most 5 s.
    #[must_use]
    pub fn margin(&self) -> Duration {
        (self.lease / 10).min(Duration::from_secs(5))
    }

    /// The upper end of the wait before retrying after failed attempt `attempt` (from 1): the first
    /// retry's, doubled per attempt, at most `max_retry`.
    #[must_use]
    pub fn retry_window(&self, attempt: i64) -> Duration {
        let doublings = u32::try_from(attempt.saturating_sub(1).clamp(0, 31)).unwrap_or(31);
        self.first_retry
            .saturating_mul(2u32.saturating_pow(doublings))
            .min(self.max_retry)
    }

    /// The wait before retrying after failed attempt `attempt`: uniform from zero to
    /// [`Config::retry_window`] (full jitter, audit2 F7), so jobs that failed together (a database
    /// restart) do not come back together.
    #[must_use]
    pub fn backoff(&self, attempt: i64) -> Duration {
        zn_sql::db::jitter(self.retry_window(attempt))
    }
}

/// What became of one leased job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Failed with attempts left: `ready` again after the backoff.
    Retried,
    /// Failed for good, or could not run at all: `dead`.
    Buried,
    /// Its lease was no longer this worker's when it finished: its work rolled back.
    LeaseLost,
    /// The handler panicked, or the queue could not be written: the lease runs out and the job is
    /// leased again (or buried on its last attempt).
    Abandoned,
}

/// What one pass did for a tenant.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pass {
    pub ticked: Ticked,
    /// Why the tick failed, when it did; the pass ran the due jobs anyway.
    pub tick_error: Option<JobsError>,
    /// Running jobs made `dead` because their lease ran out on their last attempt.
    pub expired: u64,
    /// Every leased job and what became of it, in lease order.
    pub outcomes: Vec<(i64, Outcome)>,
}

/// What a worker runs for a tenant (docs/decisions.md 2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admit {
    /// Every schedule and kind: an active tenant.
    All,
    /// Framework schedules and kinds (`zn.*`) only: a suspended tenant keeps its sweep, and no
    /// module work runs for it.
    FrameworkOnly,
}

impl Admit {
    pub(crate) fn kind(self, kind: &str) -> bool {
        self == Self::All || kind.starts_with(FRAMEWORK_KINDS)
    }
}

/// Lists the tenants a worker may serve and what it runs for each: the control connection in
/// production. [`Worker::serve`] never reads it: due work comes from a [`crate::Due`] listing.
pub trait Tenants: Send + Sync {
    fn tenants(&self) -> impl Future<Output = Result<Vec<(TenantId, Admit)>, DbError>> + Send;
}

impl Tenants for zn_sql::control::Control {
    /// Every tenant: active ones in full, suspended ones framework work only.
    async fn tenants(&self) -> Result<Vec<(TenantId, Admit)>, DbError> {
        let admit = |active| {
            if active {
                Admit::All
            } else {
                Admit::FrameworkOnly
            }
        };
        Ok(self
            .tenant_activity()
            .await?
            .into_iter()
            .map(|(t, active)| (t, admit(active)))
            .collect())
    }
}

pub(crate) struct Inner {
    pub(crate) db: Db,
    handlers: Handlers,
    schedules: Vec<Schedule>,
    pub(crate) config: Config,
    /// Jobs one tenant runs at once.
    pub(crate) per_tenant: u32,
    /// One slot per writer connection; a running job or a visit holds one.
    pub(crate) slots: Fair<TenantId>,
    pub(crate) wake: Notify,
    /// Set at shutdown: no new lease is taken.
    pub(crate) stopping: AtomicBool,
    /// The due listing's window of due schedule rows ([`due_scan`]).
    pub(crate) due_scan: u32,
    /// Tenants listed with a due schedule while at their share: the first of their jobs to end ticks
    /// them on the connection it frees, before its slot goes to anyone else (at most one entry per
    /// tenant holding slots, so bounded by the slots).
    pub(crate) owed: std::sync::Mutex<HashMap<TenantId, Admit>>,
}

/// Runs jobs of every tenant it is given. Cheap to clone; clones share one wake signal and the slots.
#[derive(Clone)]
pub struct Worker {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("handlers", &self.inner.handlers)
            .field("schedules", &self.inner.schedules.len())
            .field("config", &self.inner.config)
            .field("per_tenant", &self.inner.per_tenant)
            .field("slots", &self.inner.slots.stats())
            .field("stopping", &self.inner.stopping)
            .finish_non_exhaustive()
    }
}

fn clipped(message: &str) -> String {
    message.chars().take(ERROR_CHARS).collect()
}

/// The `ZN-` code a message starts with, or `fallback`.
#[must_use]
pub fn code_of<'a>(message: &'a str, fallback: &'a str) -> &'a str {
    let head = message.get(..7).unwrap_or("");
    let b = head.as_bytes();
    let well_formed = b.len() == 7
        && head.starts_with("ZN-")
        && b[3].is_ascii_uppercase()
        && b[4..].iter().all(u8::is_ascii_digit);
    if well_formed { head } else { fallback }
}

/// A digest of a text for logs: equal texts give equal digests within one process, and nothing of
/// the text can be recovered from it (keyed with the process's random hash keys). Logs carry this
/// and the code, never a module's own text (audit2 F5): an operator correlates a log line with the
/// job's `last_error`, which the tenant's administrators read, through the job id.
#[must_use]
pub fn digest(text: &str) -> String {
    static KEYS: OnceLock<RandomState> = OnceLock::new();
    format!("{:016x}", KEYS.get_or_init(RandomState::new).hash_one(text))
}

/// What one visit leased: each job with the slot it runs on, and their common deadline.
pub(crate) struct Visit {
    pub(crate) ticked: Ticked,
    pub(crate) tick_error: Option<JobsError>,
    pub(crate) expired: u64,
    pub(crate) jobs: Vec<(Leased, Share<TenantId>)>,
    pub(crate) deadline: Instant,
}

impl Worker {
    /// A worker on `db` (the application role: every statement is filtered by row-level security),
    /// with one slot per writer connection of `db`.
    ///
    /// # Errors
    /// `ZN-J708` when `config.per_tenant` is 0 or above the pool's share per tenant; `ZN-J719` when
    /// `config.spread` is above [`MAX_SPREAD`]; `ZN-J720` when the due listing's window cannot cover
    /// the worst case ([`due_scan`]); `ZN-J721` when the due page or the visit bound is outside its
    /// range ([`check_poll`]).
    pub fn new(
        db: Db,
        handlers: Handlers,
        schedules: Vec<Schedule>,
        config: Config,
    ) -> Result<Self, JobsError> {
        if config.spread > MAX_SPREAD {
            return Err(JobsError::Spread(config.spread));
        }
        check_poll(&config)?;
        let writers = u32::try_from(db.writers()).unwrap_or(u32::MAX);
        let pool = u32::try_from(Waits::share(db.writers())).unwrap_or(u32::MAX);
        let per_tenant = config.per_tenant.unwrap_or(pool);
        let share = JobsError::Share { per_tenant, pool };
        if per_tenant == 0 || per_tenant > pool {
            return Err(share);
        }
        let slots = Fair::new(writers, per_tenant).map_err(|_| share)?;
        let count = u32::try_from(schedules.len()).unwrap_or(u32::MAX);
        let due_scan = due_scan(writers, count, config.due_scan_max)?;
        Ok(Self {
            inner: Arc::new(Inner {
                db,
                handlers,
                schedules,
                config,
                per_tenant,
                slots,
                due_scan,
                wake: Notify::new(),
                stopping: AtomicBool::new(false),
                owed: std::sync::Mutex::new(HashMap::new()),
            }),
        })
    }

    /// Ends the current wait early, so jobs enqueued just now run without waiting for the poll.
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// The slots: in use, waiting, tenants holding some, refusals (rule 20).
    #[must_use]
    pub fn slots(&self) -> FairStats {
        self.inner.slots.stats()
    }

    /// One pass for `tenant`: tick, bury expired last attempts, lease, run, and wait for the jobs.
    /// A failed tick is logged and reported in [`Pass::tick_error`]; it never holds back the
    /// tenant's due jobs.
    ///
    /// # Errors
    /// `ZN-J701` when the queue cannot be read; jobs already leased are left to their leases.
    pub async fn pass(&self, tenant: TenantId) -> Result<Pass, JobsError> {
        self.pass_admitted(tenant, Admit::All).await
    }

    /// [`Worker::pass`] limited to what `admit` lets run: with [`Admit::FrameworkOnly`] only the
    /// framework's schedules tick and only its kinds are leased. It leases at most the tenant's free
    /// slots, and nothing once the worker is stopping.
    ///
    /// # Errors
    /// As [`Worker::pass`].
    pub async fn pass_admitted(&self, tenant: TenantId, admit: Admit) -> Result<Pass, JobsError> {
        let slots = self.take_slots(tenant, self.inner.per_tenant);
        let visit = self.visit(tenant, admit, slots, true).await?;
        let ids: Vec<i64> = visit.jobs.iter().map(|(row, _)| row.id).collect();
        let jobs: Vec<PassJob> = visit
            .jobs
            .into_iter()
            .map(|(row, slot)| -> PassJob {
                Box::pin(self.clone().job(tenant, row, slot, visit.deadline))
            })
            .collect();
        let done = inline(jobs).await;
        // In lease order; a panicked job is abandoned to its lease.
        let outcomes = ids
            .iter()
            .map(|id| {
                let found = done.iter().find(|(d, _)| d == id);
                (*id, found.map_or(Outcome::Abandoned, |(_, o)| *o))
            })
            .collect();
        Ok(Pass {
            ticked: visit.ticked,
            tick_error: visit.tick_error,
            expired: visit.expired,
            outcomes,
        })
    }

    /// Up to `n` slots of `tenant` free now (none when it holds its share or every slot is taken).
    pub(crate) fn take_slots(&self, tenant: TenantId, n: u32) -> Vec<Share<TenantId>> {
        let mut slots = Vec::new();
        while u32::try_from(slots.len()).unwrap_or(u32::MAX) < n {
            match self.inner.slots.try_acquire(&tenant, 1) {
                Ok(slot) => slots.push(slot),
                Err(_) => break,
            }
        }
        slots
    }

    /// One visit of `tenant` on `slots`: the tick (when `tick`), then in one transaction the burial
    /// of expired last attempts and a lease of at most one job per slot. Slots the lease did not
    /// use are given back.
    pub(crate) async fn visit(
        &self,
        tenant: TenantId,
        admit: Admit,
        mut slots: Vec<Share<TenantId>>,
        tick: bool,
    ) -> Result<Visit, JobsError> {
        let config = self.inner.config;
        let (ticked, tick_error) = if tick {
            let ticked = tick_or_defer(
                &self.inner.db,
                tenant,
                &self.inner.schedules,
                config.spread,
                admit,
            );
            let ticked = match tokio::time::timeout(config.visit, ticked).await {
                Ok(ticked) => ticked,
                Err(_) => Err(JobsError::TimedOut(config.visit)),
            };
            match ticked {
                Ok(ticked) => {
                    // A tick owed to this tenant is paid.
                    self.owed().remove(&tenant);
                    (ticked, None)
                }
                Err(e) => {
                    tracing::warn!(code = e.code(), tenant = tenant.0, error = %e, "the schedule tick failed; running due jobs anyway");
                    (Ticked::default(), Some(e))
                }
            }
        } else {
            (Ticked::default(), None)
        };
        // Before the transaction starts: the database counts the lease from that start.
        let started = Instant::now();
        let kinds: Vec<String> = self
            .inner
            .handlers
            .kinds()
            .into_iter()
            .filter(|k| admit.kind(k))
            .collect();
        let limit = u32::try_from(slots.len()).unwrap_or(u32::MAX);
        // The burial and the lease are bounded; the commit is not (it runs to its answer in its
        // own task, decisions 8), so a bound that fires never leaves leased rows unspawned.
        let lease = async {
            let tx = self.inner.db.begin(tenant).await?;
            let expired = queue::bury_expired(&tx).await?;
            let leased = if self.inner.stopping.load(Ordering::Acquire) || limit == 0 {
                Vec::new()
            } else {
                queue::lease(&tx, limit, config.lease, &kinds).await?
            };
            Ok::<_, DbError>((tx, expired, leased))
        };
        let Ok(found) = tokio::time::timeout(config.visit, lease).await else {
            tracing::warn!(
                code = code::VISIT_TIMED_OUT,
                tenant = tenant.0,
                bound_ms = u64::try_from(config.visit.as_millis()).unwrap_or(u64::MAX),
                "a tenant's lease did not finish in time; moving on"
            );
            return Ok(Visit {
                ticked,
                tick_error,
                expired: 0,
                jobs: Vec::new(),
                deadline: started,
            });
        };
        let (tx, expired, leased) = found?;
        tx.commit().await?;
        slots.truncate(leased.len());
        Ok(Visit {
            ticked,
            tick_error,
            expired,
            jobs: leased.into_iter().zip(slots).collect(),
            deadline: started + config.lease.saturating_sub(config.margin()),
        })
    }

    /// Runs one leased job on its slot, which is given back when it ends.
    pub(crate) async fn job(
        self,
        tenant: TenantId,
        row: Leased,
        slot: Share<TenantId>,
        deadline: Instant,
    ) -> (i64, Outcome) {
        let id = row.id;
        let run = std::pin::pin!(self.run(tenant, row, deadline));
        // A panicking handler is caught here, so the owed tick is settled and the slot given back
        // whatever the job did; its lease runs out and it is leased again.
        let outcome = caught(run).await.unwrap_or_else(|| {
            tracing::error!(code = code::PANICKED, job = id, "a job handler panicked");
            (id, Outcome::Abandoned)
        });
        self.settle_tick(tenant).await;
        drop(slot);
        outcome
    }

    /// Runs one leased job to its outcome.
    async fn run(&self, tenant: TenantId, row: Leased, deadline: Instant) -> (i64, Outcome) {
        let outcome = match self.attempt(tenant, &row, deadline).await {
            Ok(outcome) => outcome,
            Err(e) => {
                tracing::warn!(code = code::DATABASE, job = row.id, error = %e, "job left to its lease");
                Outcome::Abandoned
            }
        };
        (row.id, outcome)
    }

    async fn attempt(
        &self,
        tenant: TenantId,
        row: &Leased,
        deadline: Instant,
    ) -> Result<Outcome, DbError> {
        let never = |why: String| Failure::Never(why);
        let Some(job) = Job::of(tenant, row) else {
            let why = format!("{}: the job names both a user and a role", code::NO_HANDLER);
            return self.release(tenant, row, &never(why)).await;
        };
        if let Some(why) = mismatch(&job.kind, &job.run_as) {
            let why = format!("{}: {why}", code::PRINCIPAL);
            return self.release(tenant, row, &never(why)).await;
        }
        // Leased only for kinds with a handler; a missing one is a worker bug, not the job's.
        let Some(handler) = self.inner.handlers.get(&row.kind) else {
            let why = format!(
                "{}: no handler runs jobs of kind {:?}",
                code::NO_HANDLER,
                row.kind
            );
            return self.release(tenant, row, &never(why)).await;
        };
        let timed_out = || {
            Failure::Retry(format!(
                "{}: the job reached the end of its lease of {:.1} s and was stopped",
                code::TIMED_OUT,
                self.inner.config.lease.as_secs_f64()
            ))
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return self.release(tenant, row, &timed_out()).await;
        }
        // The database's own limit falls a little after the deadline (still inside the margin), so
        // the worker stops the job first and the statement timeout only catches what it could not.
        // It is set in the `BEGIN` (no statement more), so it is fixed before any wait for a
        // connection; that wait is bounded by the deadline, and the job lane's transaction bound
        // (shorter than the lease) backs both.
        let opening = Opening {
            statement: Some(left + self.inner.config.margin() / 2),
            lock: None,
        };
        // Waiting for a connection counts against the lease too.
        let until = tokio::time::Instant::from_std(deadline);
        let opened = self.inner.db.begin_with(tenant, opening);
        let Ok(begun) = tokio::time::timeout_at(until, opened).await else {
            return self.release(tenant, row, &timed_out()).await;
        };
        let tx = begun?;
        if Instant::now() >= deadline {
            drop(tx);
            return self.release(tenant, row, &timed_out()).await;
        }
        let ran = tokio::time::timeout_at(until, handler.run(&job, &tx)).await;
        let failure = match ran {
            Ok(Ok(())) => return self.finish(tx, row).await,
            Ok(Err(failure)) => {
                drop(tx.rollback().await);
                failure
            }
            Err(_) => {
                // A rollback could wait behind the statement still running; closing the connection
                // cannot, and the statement timeout ends the statement in the database.
                drop(tx);
                timed_out()
            }
        };
        self.release(tenant, row, &failure).await
    }

    /// Marks the job done in its own transaction and commits; a lost lease rolls everything back.
    async fn finish(&self, tx: Tx, row: &Leased) -> Result<Outcome, DbError> {
        if queue::complete(&tx, row.id, &row.token).await? {
            tx.commit().await?;
            Ok(Outcome::Done)
        } else {
            tx.rollback().await?;
            tracing::warn!(
                code = code::LEASE_LOST,
                job = row.id,
                "the lease ran out first; the work rolled back"
            );
            Ok(Outcome::LeaseLost)
        }
    }

    /// Releases a failed job in a new transaction: retried while attempts remain and the failure
    /// allows it, else buried. The log line carries the error's code and digest, never its text
    /// (module text may hold anything the logic wrote).
    async fn release(
        &self,
        tenant: TenantId,
        row: &Leased,
        failure: &Failure,
    ) -> Result<Outcome, DbError> {
        let message = match failure {
            Failure::Retry(m) | Failure::Never(m) if m.starts_with("ZN-J") => clipped(m),
            Failure::Retry(m) | Failure::Never(m) => clipped(&format!("{}: {m}", code::FAILED)),
        };
        let retry = matches!(failure, Failure::Retry(_)) && row.attempts < row.max_attempts;
        let tx = self.inner.db.begin(tenant).await?;
        let released = if retry {
            let wait = self.inner.config.backoff(row.attempts).as_secs();
            let wait = u32::try_from(wait).unwrap_or(u32::MAX);
            queue::retry(&tx, row.id, &row.token, wait, &message).await?
        } else {
            queue::bury(&tx, row.id, &row.token, &message).await?
        };
        tx.commit().await?;
        let cause = match failure {
            Failure::Retry(m) | Failure::Never(m) => m.as_str(),
        };
        tracing::info!(
            job = row.id,
            kind = %row.kind,
            retry,
            code = code_of(cause, code::FAILED),
            error = %digest(cause),
            "job failed"
        );
        Ok(match (released, retry) {
            (false, _) => Outcome::LeaseLost,
            (true, true) => Outcome::Retried,
            (true, false) => Outcome::Buried,
        })
    }

    /// Releases a job cut at shutdown, in a fresh transaction with no wait: `ready` again at once
    /// while attempts remain, else `dead` (as if its lease had run out). Its lease token makes this
    /// safe even if the job's own transaction is still ending. A failure is logged (`ZN-J710`) and
    /// the job runs again once its lease ends.
    pub(crate) async fn release_cut(&self, tenant: TenantId, row: &Leased) {
        let message = format!(
            "{}: the job was stopped at shutdown and released",
            code::TIMED_OUT
        );
        let released = async {
            let tx = self.inner.db.begin(tenant).await?;
            let done = if row.attempts < row.max_attempts {
                queue::retry(&tx, row.id, &row.token, 0, &message).await?
            } else {
                queue::bury(&tx, row.id, &row.token, &message).await?
            };
            tx.commit().await?;
            Ok::<bool, DbError>(done)
        };
        match tokio::time::timeout(self.inner.config.visit, released).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                tracing::warn!(code = code::RELEASE_AT_SHUTDOWN, job = row.id, error = %e, "a job cut at shutdown runs again when its lease ends");
            }
            Err(_) => {
                tracing::warn!(
                    code = code::RELEASE_AT_SHUTDOWN,
                    job = row.id,
                    "releasing a job cut at shutdown timed out; it runs again when its lease ends"
                );
            }
        }
    }

    /// Owes `tenant` a tick: it was listed with a due schedule while holding its share, so no
    /// connection of its own was free (docs/decisions.md 2.3 "Overdue rows are bounded").
    pub(crate) fn owe_tick(&self, tenant: TenantId, admit: Admit) {
        self.owed().insert(tenant, admit);
    }

    /// The ticks owed, locked (a plain map: a panic while holding it leaves it valid).
    fn owed(&self) -> std::sync::MutexGuard<'_, HashMap<TenantId, Admit>> {
        self.inner
            .owed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Ticks `tenant` if it is owed one, on the connection the job that just ended freed (its slot
    /// is still held), bounded like a visit; a failure is logged and the next listing finds the
    /// tenant again.
    async fn settle_tick(&self, tenant: TenantId) {
        let owed = self.owed().remove(&tenant);
        let Some(admit) = owed else {
            return;
        };
        let ticked = tick_or_defer(
            &self.inner.db,
            tenant,
            &self.inner.schedules,
            self.inner.config.spread,
            admit,
        );
        match tokio::time::timeout(self.inner.config.visit, ticked).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                tracing::warn!(code = code::DATABASE, tenant = tenant.0, error = %e, "the owed schedule tick failed");
            }
            Err(_) => {
                tracing::warn!(
                    code = code::VISIT_TIMED_OUT,
                    tenant = tenant.0,
                    "the owed schedule tick did not finish in time"
                );
            }
        }
    }

    /// How many due schedule rows its due listing reads (`scan`).
    #[must_use]
    pub fn due_scan(&self) -> u32 {
        self.inner.due_scan
    }

    /// The worker's own pool (the application role): its due listing runs on it too.
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.inner.db
    }

    /// How many tenants are owed a tick now ([`Worker::owe_tick`]): listed with a due schedule
    /// while at their share, waiting for the first of their jobs to end. A gauge for monitoring.
    #[must_use]
    pub fn owed_ticks(&self) -> usize {
        self.owed().len()
    }
}

/// The fewest rows the due listing reads (its window of the oldest due schedule rows).
const MIN_DUE_SCAN: u32 = 1_000;

/// The window of due schedule rows a due listing reads (`scan`) for `writers` job writers and
/// `schedules` schedules per tenant (the framework's and every installed module's), at most `max`.
///
/// Why it is enough (docs/decisions.md 2.3 "Overdue rows are bounded", 7.1's invariant): every
/// visit moves its tenant's due rows past now, so a row stays overdue only while its tenant holds
/// its share (no connection of its own is free) until its first job ends, which ticks it. At most
/// `writers` tenants hold slots at once, each with at most `schedules` due rows, so at most
/// `writers x schedules` rows are overdue at any moment; twice `writers x (schedules + 1)` leaves the
/// window at least as many rows again for every other tenant, so none is hidden.
///
/// # Errors
/// `ZN-J720` when that is above `max`: the worker must not start with a window that could starve a
/// tenant.
pub fn due_scan(writers: u32, schedules: u32, max: u32) -> Result<u32, JobsError> {
    let needed = 2 * u64::from(writers) * (u64::from(schedules) + 1);
    let max = max.min(zn_sql::across::MAX_DUE_SCAN);
    if needed > u64::from(max) {
        return Err(JobsError::Scan {
            needed,
            max,
            writers,
            schedules,
        });
    }
    let needed = u32::try_from(needed).unwrap_or(u32::MAX);
    Ok(needed.clamp(MIN_DUE_SCAN, max.max(MIN_DUE_SCAN)))
}

/// Polls `fut` to its output, or `None` when a poll panicked (the future is not polled again).
async fn caught<F: Future>(mut fut: Pin<&mut F>) -> Option<F::Output> {
    std::future::poll_fn(move |cx| {
        match std::panic::catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
            Ok(Poll::Ready(output)) => Poll::Ready(Some(output)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(_) => Poll::Ready(None),
        }
    })
    .await
}

/// A job of a pass, run in the pass's own task.
type PassJob = Pin<Box<dyn Future<Output = (i64, Outcome)> + Send>>;

/// Runs `jobs` concurrently in the calling task, so whatever measures the caller's statements (the
/// round-trip budget tests) counts theirs too; the outcomes of those that finish. A job that panics
/// is dropped (its transaction with it) and left to its lease, as a spawned one would be.
async fn inline(jobs: Vec<PassJob>) -> Vec<(i64, Outcome)> {
    let mut running: Vec<Option<PassJob>> = jobs.into_iter().map(Some).collect();
    let mut done = Vec::with_capacity(running.len());
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for slot in &mut running {
            let Some(job) = slot else {
                continue;
            };
            match std::panic::catch_unwind(AssertUnwindSafe(|| job.as_mut().poll(cx))) {
                Ok(Poll::Ready(outcome)) => {
                    done.push(outcome);
                    *slot = None;
                }
                Ok(Poll::Pending) => pending = true,
                Err(_) => {
                    tracing::error!(code = code::PANICKED, "a job handler panicked");
                    *slot = None;
                }
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    done
}

/// The largest visit bound (`ZN_JOBS_VISIT_MS`).
pub const MAX_VISIT: Duration = Duration::from_mins(5);

/// `ZN-J721` unless the due page is 1 to `zn_sql::across::MAX_DUE_LIMIT` tenants and the visit
/// bound 1 ms to [`MAX_VISIT`] (five minutes, the default lease: a bound above it no longer bounds a
/// visit in any useful sense).
///
/// # Errors
/// `ZN-J721` naming the setting, its value and its range.
pub(crate) fn check_poll(config: &Config) -> Result<(), JobsError> {
    let page = u64::from(config.due_page);
    let max_page = u64::from(zn_sql::across::MAX_DUE_LIMIT);
    if !(1..=max_page).contains(&page) {
        return Err(JobsError::Poll {
            setting: "ZN_JOBS_DUE_PAGE",
            value: page,
            min: 1,
            max: max_page,
        });
    }
    let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let (visit, max_visit) = (millis(config.visit), millis(MAX_VISIT));
    if !(1..=max_visit).contains(&visit) {
        return Err(JobsError::Poll {
            setting: "ZN_JOBS_VISIT_MS",
            value: visit,
            min: 1,
            max: max_visit,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_retry_window_doubles_up_to_the_cap() {
        let c = Config::default();
        let windows: Vec<u64> = [1, 2, 3, 8, 9, 400]
            .into_iter()
            .map(|a| c.retry_window(a).as_secs())
            .collect();
        assert_eq!(windows, [30, 60, 120, 3600, 3600, 3600]);
        assert_eq!(
            c.retry_window(0),
            c.first_retry,
            "never more than the first window"
        );
        assert_eq!(c.retry_window(i64::MAX), c.max_retry);
    }

    #[test]
    fn retries_wait_a_random_part_of_their_window() {
        let c = Config::default();
        for attempt in [1, 2, 5, 9] {
            let window = c.retry_window(attempt);
            let waits: Vec<Duration> = (0..64).map(|_| c.backoff(attempt)).collect();
            assert!(waits.iter().all(|w| *w <= window), "{attempt}: {waits:?}");
            let first = waits[0];
            assert!(
                waits.iter().any(|w| *w != first),
                "jittered, not one fixed wait: {waits:?}"
            );
        }
        let none = Config {
            first_retry: Duration::ZERO,
            max_retry: Duration::ZERO,
            ..Config::default()
        };
        assert_eq!(none.backoff(3), Duration::ZERO);
    }

    #[test]
    fn a_job_stops_a_tenth_of_its_lease_early_at_most_five_seconds() {
        let at = |ms| {
            Config {
                lease: Duration::from_millis(ms),
                ..Config::default()
            }
            .margin()
        };
        assert_eq!(at(1000), Duration::from_millis(100));
        assert_eq!(at(20_000), Duration::from_secs(2));
        assert_eq!(at(300_000), Duration::from_secs(5));
        assert_eq!(at(0), Duration::ZERO);
    }

    #[test]
    fn errors_are_clipped_to_the_column() {
        assert_eq!(clipped("short"), "short");
        assert_eq!(clipped(&"é".repeat(3000)).chars().count(), ERROR_CHARS);
    }

    #[test]
    fn logs_get_the_code_and_a_digest_never_the_text() {
        assert_eq!(code_of("ZN-H406: changed", "ZN-J703"), "ZN-H406");
        assert_eq!(code_of("ZN-L601 logic.throw: x", "ZN-J703"), "ZN-L601");
        for odd in ["", "ZN-", "ZN-h406: x", "ZN-H40x: x", "boom", "é-ZN-H406"] {
            assert_eq!(code_of(odd, "ZN-J703"), "ZN-J703", "{odd:?}");
        }
        let canary = "the logic said: canary-7f3a secret text";
        let d = digest(canary);
        assert_eq!(d.len(), 16);
        assert_eq!(d, digest(canary), "equal texts, equal digests");
        assert_ne!(d, digest("another text"));
        assert!(!d.contains("canary"));
    }

    #[test]
    fn the_due_window_covers_the_worst_case_or_the_worker_refuses() {
        // Small installs read the floor of 1,000 rows.
        assert_eq!(due_scan(2, 3, 10_000).ok(), Some(1_000));
        // At the maximum: 2 x 50 x (99 + 1) = 10,000.
        assert_eq!(due_scan(50, 99, 10_000).ok(), Some(10_000));
        // One above: refused, naming what to change.
        let above = due_scan(50, 100, 10_000).map_err(|e| e.to_string());
        assert!(
            above.as_ref().is_err_and(|e| e.starts_with("ZN-J720: ")
                && e.contains("10100")
                && e.contains("ZN_JOBS_WRITERS")
                && e.contains("ZN_JOBS_DUE_SCAN_MAX")),
            "{above:?}"
        );
        // A lower operator maximum refuses sooner; it never goes past the listing's own.
        assert!(due_scan(10, 99, 1_500).is_err());
        assert_eq!(due_scan(5, 99, 20_000).ok(), Some(1_000));
        assert!(due_scan(51, 99, 20_000).is_err(), "capped at MAX_DUE_SCAN");
    }

    #[test]
    fn the_due_page_and_the_visit_bound_are_checked_at_their_limits() {
        let max = zn_sql::across::MAX_DUE_LIMIT;
        let with = |due_page: u32, visit_ms: u64| {
            check_poll(&Config {
                due_page,
                visit: Duration::from_millis(visit_ms),
                ..Config::default()
            })
            .map_err(|e| e.to_string())
        };
        assert_eq!(with(1, 1), Ok(()));
        assert_eq!(with(max, 300_000), Ok(()));
        for (page, visit, setting) in [
            (0, 10_000, "ZN_JOBS_DUE_PAGE"),
            (max + 1, 10_000, "ZN_JOBS_DUE_PAGE"),
            (100, 0, "ZN_JOBS_VISIT_MS"),
            (100, 300_001, "ZN_JOBS_VISIT_MS"),
        ] {
            let refused = with(page, visit);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-J721: {setting} "))),
                "{page}, {visit}: {refused:?}"
            );
        }
        assert_eq!(check_poll(&Config::default()), Ok(()));
    }
}
