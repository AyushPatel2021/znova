//! The worker (docs/decisions.md 2.3): per tenant, tick the schedules, bury jobs whose lease ran out on
//! their last attempt, lease a batch of due jobs of the kinds it handles and run them concurrently,
//! each in one transaction with its completion. A failure releases the job in a new transaction: back
//! to `ready` after a backoff, or `dead`. Polling is the correctness path; [`Worker::wake`] only
//! shortens the wait.
//!
//! A job never runs past its lease: its deadline is the lease length after an instant taken before
//! the leasing transaction starts (the database's lease end counts from that start), less a
//! [`Config::margin`]. At the deadline the handler is stopped and its transaction dropped (closing
//! the connection, so no rollback waits behind a running statement), and the transaction's
//! `statement_timeout` ends any statement still running in the database. So a job whose lease
//! another worker can take is no longer running here.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio::task::JoinSet;
use zn_sql::query::TenantId;
use zn_sql::queue::{self, Leased};
use zn_sql::{Db, DbError, Tx};

use crate::error::{JobsError, code};
use crate::handler::{Failure, Handlers};
use crate::job::{FRAMEWORK_KINDS, Job, mismatch};
use crate::schedule::{Schedule, Ticked, tick};

/// Most characters of a job's `last_error` (the column allows 2,000).
const ERROR_CHARS: usize = 1900;

/// How the worker paces itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// The wait between passes when nothing wakes the worker.
    pub poll: Duration,
    /// Jobs leased per tenant per pass, run concurrently; at most the pool's writer connections
    /// (each job holds one for its transaction), so a leased job does not queue for one behind its own batch.
    pub batch: u32,
    /// How long a lease lasts; a job still running shortly before it ends is stopped and retried.
    pub lease: Duration,
    /// The wait before the first retry, doubled after each failed attempt up to `max_retry`.
    pub first_retry: Duration,
    pub max_retry: Duration,
    /// At shutdown, how long jobs already running may take to finish before they are dropped.
    pub grace: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(1),
            batch: 16,
            lease: Duration::from_secs(300),
            first_retry: Duration::from_secs(30),
            max_retry: Duration::from_secs(3600),
            grace: Duration::from_secs(10),
        }
    }
}

impl Config {
    /// How long before its lease ends a job is stopped: a tenth of the lease, at most 5 s.
    #[must_use]
    pub fn margin(&self) -> Duration {
        (self.lease / 10).min(Duration::from_secs(5))
    }

    /// The wait before retrying after failed attempt `attempt` (from 1).
    #[must_use]
    pub fn backoff(&self, attempt: i64) -> Duration {
        let doublings = u32::try_from(attempt.saturating_sub(1).clamp(0, 31)).unwrap_or(31);
        self.first_retry
            .saturating_mul(2u32.saturating_pow(doublings))
            .min(self.max_retry)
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
    fn kind(self, kind: &str) -> bool {
        self == Self::All || kind.starts_with(FRAMEWORK_KINDS)
    }
}

/// Lists the tenants a worker serves and what it runs for each: the control connection in
/// production. A tenant left out gets nothing.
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

struct Inner {
    db: Db,
    handlers: Handlers,
    schedules: Vec<Schedule>,
    config: Config,
    wake: Notify,
    /// Set at shutdown: no new lease is taken.
    stopping: AtomicBool,
}

/// Runs jobs of every tenant it is given. Cheap to clone; clones share one wake signal.
#[derive(Clone)]
pub struct Worker {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("handlers", &self.inner.handlers)
            .field("schedules", &self.inner.schedules.len())
            .field("config", &self.inner.config)
            .field("stopping", &self.inner.stopping)
            .finish_non_exhaustive()
    }
}

fn clipped(message: &str) -> String {
    message.chars().take(ERROR_CHARS).collect()
}

impl Worker {
    /// A worker on `db` (the application role: every statement is filtered by row-level security).
    #[must_use]
    pub fn new(db: Db, handlers: Handlers, schedules: Vec<Schedule>, mut config: Config) -> Self {
        let writers = u32::try_from(db.writers()).unwrap_or(u32::MAX);
        if config.batch > writers {
            tracing::warn!(
                batch = config.batch,
                writers,
                "the job batch is capped at the pool's writer connections"
            );
            config.batch = writers;
        }
        Self {
            inner: Arc::new(Inner {
                db,
                handlers,
                schedules,
                config,
                wake: Notify::new(),
                stopping: AtomicBool::new(false),
            }),
        }
    }

    /// Ends the current wait early, so jobs enqueued just now run without waiting for the poll.
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// One pass for `tenant`: tick, bury expired last attempts, lease, run. A failed tick is logged
    /// and reported in [`Pass::tick_error`]; it never holds back the tenant's due jobs.
    ///
    /// # Errors
    /// `ZN-J701` when the queue cannot be read; jobs already leased are left to their leases.
    pub async fn pass(&self, tenant: TenantId) -> Result<Pass, JobsError> {
        self.pass_admitted(tenant, Admit::All).await
    }

    /// [`Worker::pass`] limited to what `admit` lets run: with [`Admit::FrameworkOnly`] only the
    /// framework's schedules tick and only its kinds are leased. Once the worker is stopping it
    /// leases nothing.
    ///
    /// # Errors
    /// As [`Worker::pass`].
    pub async fn pass_admitted(&self, tenant: TenantId, admit: Admit) -> Result<Pass, JobsError> {
        let schedules: Vec<Schedule> = self
            .inner
            .schedules
            .iter()
            .filter(|s| admit.kind(&s.job.kind))
            .cloned()
            .collect();
        let (ticked, tick_error) = match tick(&self.inner.db, tenant, &schedules).await {
            Ok(ticked) => (ticked, None),
            Err(e) => {
                tracing::warn!(code = code::DATABASE, tenant = tenant.0, error = %e, "the schedule tick failed; running due jobs anyway");
                (Ticked::default(), Some(e))
            }
        };
        let config = self.inner.config;
        // Before the transaction starts: the database counts the lease from that start.
        let started = Instant::now();
        let tx = self.inner.db.begin(tenant).await?;
        let expired = queue::bury_expired(&tx).await?;
        let kinds: Vec<String> = self
            .inner
            .handlers
            .kinds()
            .into_iter()
            .filter(|k| admit.kind(k))
            .collect();
        let leased = if self.inner.stopping.load(Ordering::Acquire) {
            Vec::new()
        } else {
            queue::lease(&tx, config.batch, config.lease, &kinds).await?
        };
        tx.commit().await?;
        let deadline = started + config.lease.saturating_sub(config.margin());
        let mut running = JoinSet::new();
        for row in leased.iter().cloned() {
            let worker = self.clone();
            running.spawn(async move { worker.run(tenant, row, deadline).await });
        }
        let mut done = Vec::with_capacity(leased.len());
        while let Some(joined) = running.join_next().await {
            match joined {
                Ok(outcome) => done.push(outcome),
                Err(e) => {
                    tracing::error!(code = code::PANICKED, error = %e, "a job handler panicked");
                }
            }
        }
        // In lease order; a panicked job is abandoned to its lease.
        let outcomes = leased
            .iter()
            .map(|row| {
                let found = done.iter().find(|(id, _)| *id == row.id);
                (row.id, found.map_or(Outcome::Abandoned, |(_, o)| *o))
            })
            .collect();
        Ok(Pass {
            ticked,
            tick_error,
            expired,
            outcomes,
        })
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
        // Waiting for a connection counts against the lease too.
        let until = tokio::time::Instant::from_std(deadline);
        let Ok(begun) = tokio::time::timeout_at(until, self.inner.db.begin(tenant)).await else {
            return self.release(tenant, row, &timed_out()).await;
        };
        let tx = begun?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            drop(tx);
            return self.release(tenant, row, &timed_out()).await;
        }
        // The database's own limit falls a little after the deadline (still inside the margin), so
        // the worker stops the job first and the statement timeout only catches what it could not.
        let slack = self.inner.config.margin() / 2;
        let work = async {
            queue::limit_statements(&tx, left + slack).await?;
            handler.run(&job, &tx).await
        };
        let ran = tokio::time::timeout_at(until, work).await;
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
    /// allows it, else buried.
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
        tracing::info!(job = row.id, kind = %row.kind, retry, error = %message, "job failed");
        Ok(match (released, retry) {
            (false, _) => Outcome::LeaseLost,
            (true, true) => Outcome::Retried,
            (true, false) => Outcome::Buried,
        })
    }

    /// Passes over every tenant `tenants` lists, again and again, until `shutdown` completes. Then it
    /// leases nothing more and gives the jobs already running [`Config::grace`] to finish; those
    /// still running after it are dropped with their transactions, their leases run out and they
    /// run again.
    pub async fn serve<T: Tenants>(&self, tenants: &T, shutdown: impl Future<Output = ()>) {
        let mut shutdown = std::pin::pin!(shutdown);
        loop {
            let pass = self.pass_all(tenants);
            let mut pass = std::pin::pin!(pass);
            tokio::select! {
                () = &mut shutdown => {
                    self.inner.stopping.store(true, Ordering::Release);
                    if tokio::time::timeout(self.inner.config.grace, &mut pass).await.is_err() {
                        tracing::warn!("jobs still running after the shutdown grace are dropped");
                    }
                    return;
                }
                () = &mut pass => {}
            }
            tokio::select! {
                () = &mut shutdown => return,
                () = tokio::time::sleep(self.inner.config.poll) => {}
                () = self.inner.wake.notified() => {}
            }
        }
    }

    async fn pass_all<T: Tenants>(&self, tenants: &T) {
        let listed = match tenants.tenants().await {
            Ok(listed) => listed,
            Err(e) => {
                tracing::warn!(code = code::DATABASE, error = %e, "cannot list tenants");
                return;
            }
        };
        for (tenant, admit) in listed {
            if self.inner.stopping.load(Ordering::Acquire) {
                return;
            }
            if let Err(e) = self.pass_admitted(tenant, admit).await {
                tracing::warn!(tenant = tenant.0, error = %e, "job pass failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_doubling_up_to_the_cap() {
        let c = Config::default();
        let waits: Vec<u64> = [1, 2, 3, 8, 9, 400]
            .into_iter()
            .map(|a| c.backoff(a).as_secs())
            .collect();
        assert_eq!(waits, [30, 60, 120, 3600, 3600, 3600]);
        assert_eq!(
            c.backoff(0),
            c.first_retry,
            "never less than the first wait"
        );
        assert_eq!(c.backoff(i64::MAX), c.max_retry);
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
}
