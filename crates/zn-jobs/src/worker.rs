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
//! wait for a connection either. The continuous loop is [`Worker::serve`] (`serve.rs`), which runs a
//! tenant only as the host's admission lets it; `Worker::pass` is one visit that waits for its jobs,
//! for tests only (the `test-pass` feature, never in a server build).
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
use zn_sql::query::Verdict;
use zn_sql::queue::{self, Leased, Release};
use zn_sql::{Db, DbError, End, Item, Opening, Tx, TxId, Waits, Wave, WaveError};

use crate::error::{JobsError, code};
use crate::handler::{Entry, Failure, Handlers, Runs};
use crate::job::{FRAMEWORK_KINDS, Job, RunAs};
use crate::metrics::{Metrics, check_kinds};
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
    /// Effect jobs performing at once across tenants (`ZN_JOBS_EFFECTS`, 64, 1 to [`MAX_EFFECTS`],
    /// `ZN-J715`): a perform holds no connection, so this bounds the effects, not the pool.
    pub effects: u32,
    /// Effect jobs one tenant performs at once (`ZN_JOBS_EFFECTS_PER_TENANT`, 1 to `effects`,
    /// `ZN-J715`); `None`: a quarter of `effects`, at least one ([`effects_share`]).
    pub effects_per_tenant: Option<u32>,
    /// Job kinds labelled by name in the worker's metrics (`ZN_JOBS_METRIC_KINDS`,
    /// [`crate::DEFAULT_METRIC_KINDS`], 1 to [`crate::MAX_METRIC_KINDS`], `ZN-J721`); the rest are
    /// counted as `other` (`metrics.rs`).
    pub metric_kinds: u32,
    /// The most jobs whose lease ran out on their last attempt one lease buries (`ZN_JOBS_BURY_PAGE`,
    /// [`BURY_PAGE`] by default, 1 to `zn_sql::queue::BURY_MAX`, `ZN-J721`); later leases bury the rest.
    pub bury_page: u32,
    /// The framework sweep's keep periods and page (`ZN_JOBS_KEEP_DONE_H`, `ZN_JOBS_KEEP_DEAD_H`,
    /// `ZN_JOBS_SWEEP_PAGE`, `ZN-J721`); the host's sweep handler reads them.
    pub sweep: crate::SweepConfig,
    /// How long a job of a kind this worker has no handler for may stay due before a lease buries it
    /// (`ZN-J820`, `ZN_JOBS_UNHANDLED_GRACE_H`, [`UNHANDLED_GRACE`] by default, 1 to 720 hours,
    /// `ZN-J721`): longer than any time two releases with different kinds serve side by side.
    pub unhandled_grace: Duration,
    /// The longest skip of a listed tenant whose visits find nothing this worker runs
    /// (`ZN_JOBS_BARREN_MAX_MS`, [`BARREN_SKIP`] by default, 1 ms to [`MAX_BARREN_SKIP`], `ZN-J721`):
    /// one poll after the first such visit, doubled on each next one up to this (#718), or up to the
    /// first burial when every due job it saw is of a kind outside the worker's own and that comes
    /// later (#776); below the poll, one poll each time.
    pub barren_max: Duration,
    /// Extra due listings per poll after a page of skipped tenants (`ZN_JOBS_RELIST_MAX`,
    /// [`RELIST_MAX`] by default, 0 to [`MAX_RELIST`], `ZN-J721`; 0: none): a full page whose every
    /// tenant was skipped lists again at once, up to one wrap of the walk (#733).
    pub relist_max: u32,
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
            effects: DEFAULT_EFFECTS,
            effects_per_tenant: None,
            metric_kinds: crate::DEFAULT_METRIC_KINDS,
            bury_page: BURY_PAGE,
            sweep: crate::SweepConfig::default(),
            unhandled_grace: UNHANDLED_GRACE,
            barren_max: BARREN_SKIP,
            relist_max: RELIST_MAX,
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
    /// Its lease was no longer this worker's when it finished: its work rolled back (an effect
    /// job's recorded outcomes stay, guarded by their claim tokens).
    LeaseLost,
    /// The handler panicked, or the queue could not be written: the lease runs out and the job is
    /// leased again (or buried on its last attempt).
    Abandoned,
    /// An effect job recorded its outcomes and waits ([`crate::Finish::Later`]), or a handler asked
    /// to wait ([`Failure::Later`]): `ready` again later, the attempt not counted.
    Later,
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
    /// Jobs made `dead` because no worker ran their kind within the grace (`ZN-J820`).
    pub unhandled: u64,
    /// Jobs parked because the tenant is suspended ([`Admit::Suspended`], #753).
    pub parked: u64,
}

/// What a worker runs for a tenant (docs/decisions.md 2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admit {
    /// Every schedule and kind: an active tenant.
    All,
    /// Framework upkeep only: a suspended tenant keeps its sweep, and no tenant work runs for it.
    /// Upkeep is a `zn.*` kind registered plain and run as the framework, not marked tenant work
    /// ([`Handlers::with_tenant_work`]); no effect, caller-carrying or module kind.
    FrameworkOnly,
    /// Framework upkeep only, as [`Admit::FrameworkOnly`], for a tenant the host's fresh view says
    /// is suspended (#753): each lease also parks the tenant's other jobs ([`Admit::parks`]), so the
    /// due listing stops returning it until the host makes them due again. A stale view, a held
    /// tenant and any other refusal park nothing.
    Suspended,
    /// Framework upkeep only, as [`Admit::FrameworkOnly`], because the host's view of its tenants is
    /// too old to tell (#994): a firing it does not let run is put off by
    /// [`crate::schedule::VIEW_RETRY`], never marked missed, so a stale view costs a delay and no
    /// firing.
    Unknown,
    /// Framework upkeep only, as [`Admit::FrameworkOnly`], for a tenant the host's fresh view calls
    /// held (#994). The view can be older than a release, so the tick asks the database whether the
    /// hold is still there: with it a firing is missed until the release wakes it, without it the
    /// firing is put off as under [`Admit::Unknown`].
    Held,
}

impl Admit {
    /// Whether `kind` runs under this admission, by its registration in `handlers`: every kind for
    /// [`Admit::All`], framework upkeep only for every other admission (a kind with no handler is
    /// not upkeep).
    pub(crate) fn kind(self, kind: &str, handlers: &Handlers) -> bool {
        self == Self::All
            || (kind.starts_with(FRAMEWORK_KINDS)
                && handlers.entry(kind).is_some_and(Entry::upkeep))
    }

    /// Whether a lease under this admission parks the jobs it does not lease ([`Admit::Suspended`]).
    #[must_use]
    pub fn parks(self) -> bool {
        self == Self::Suspended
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
    pub(crate) handlers: Handlers,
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
    /// One slot per effect performing at once ([`Config::effects`]), a share per tenant.
    pub(crate) effects: Fair<TenantId>,
    /// Effects one tenant performs at once.
    pub(crate) effects_per_tenant: u32,
    /// Set at shutdown once the grace has run out: effect performs stop and record what finished.
    pub(crate) cut: tokio::sync::watch::Sender<bool>,
    /// What the jobs did, per kind (rule 20).
    pub(crate) metrics: Metrics,
    /// Every kind with a handler, sorted: a lease buries jobs of other kinds once due for longer than
    /// [`Config::unhandled_grace`] (#598).
    pub(crate) known: Vec<String>,
    /// Tenants whose last visit leased, buried and ticked nothing although listed with due jobs (jobs
    /// of kinds this worker does not run, or rows other workers hold), and their skips: a poll after
    /// the first such visit, doubled on each next one up to [`Config::barren_max`] ([`crate::serve`],
    /// #718), or up to the first burial of their jobs (#776). An entry is dropped `barren_max` after
    /// its skip ends, so it holds at most the tenants marked within the last two `barren_max` and
    /// those still skipped to a burial.
    pub(crate) barren: std::sync::Mutex<crate::serve::Barren>,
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
            .field("effects", &self.inner.effects.stats())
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
    /// Effect jobs, each with its effect slot.
    pub(crate) effects: Vec<(Leased, Share<TenantId>)>,
    pub(crate) deadline: Instant,
    /// Jobs buried because no worker ran their kind within the grace.
    pub(crate) unhandled: u64,
    /// It got fewer effect slots than it wanted (the tenant at its effect share, or the pool full):
    /// an empty lease then says nothing about the tenant's jobs, so the loop never skips it. Also
    /// set when the lease did not finish in time.
    pub(crate) starved: bool,
    /// When every due job it saw is of a kind outside the worker's own: how long until the first
    /// of them is buried for having no handler (`zn_sql::queue::Leases::bury_in`, #776), so a skip
    /// may back off up to that time.
    pub(crate) bury_in: Option<Duration>,
    /// Jobs its lease parked ([`Admit::Suspended`], #753): work done, so never a reason to skip.
    pub(crate) parked: u64,
}

impl Worker {
    /// A worker on `db` (the application role: every statement is filtered by row-level security),
    /// with one slot per writer connection of `db`.
    ///
    /// # Errors
    /// `ZN-J713` when a caller-carrying kind is no framework kind or has no principal reader, or an
    /// effect kind has no key source;
    /// `ZN-J715` when the effects or their share per tenant is outside its range ([`check_effects`]);
    /// `ZN-J708` when `config.per_tenant` is 0 or above the pool's share per tenant; `ZN-J719` when
    /// `config.spread` is above [`MAX_SPREAD`]; `ZN-J720` when the due listing's window cannot cover
    /// the worst case ([`due_scan`]); `ZN-J721` when the due page or the visit bound is outside its
    /// range ([`check_poll`]), and when `config.metric_kinds` is outside 1 to
    /// [`crate::MAX_METRIC_KINDS`].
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
        check_kinds(config.metric_kinds)?;
        handlers.check()?;
        let effects_per_tenant = check_effects(&config)?;
        let effects =
            Fair::new(config.effects, effects_per_tenant).map_err(|_| JobsError::Effects {
                setting: "ZN_JOBS_EFFECTS_PER_TENANT",
                value: u64::from(effects_per_tenant),
                min: 1,
                max: u64::from(config.effects),
            })?;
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
        let metrics = Metrics::new(handlers.kinds(), config.metric_kinds);
        let known = handlers.kinds();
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
                effects,
                effects_per_tenant,
                cut: tokio::sync::watch::Sender::new(false),
                metrics,
                known,
                barren: std::sync::Mutex::new(crate::serve::Barren::default()),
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
    /// tenant's due jobs. It names its own admission and skips the host's admission check, so it
    /// exists only in test builds (the `test-pass` feature); a server runs [`Worker::serve`].
    ///
    /// # Errors
    /// `ZN-J701` when the queue cannot be read; jobs already leased are left to their leases.
    #[cfg(any(test, feature = "test-pass"))]
    pub async fn pass(&self, tenant: TenantId) -> Result<Pass, JobsError> {
        self.pass_admitted(tenant, Admit::All).await
    }

    /// [`Worker::pass`] limited to what `admit` lets run: with [`Admit::FrameworkOnly`] only the
    /// schedules and kinds of framework upkeep ([`Admit::kind`]). It leases at most the tenant's free
    /// slots, and nothing once the worker is stopping. Test builds only, as [`Worker::pass`].
    ///
    /// # Errors
    /// As [`Worker::pass`].
    #[cfg(any(test, feature = "test-pass"))]
    pub async fn pass_admitted(&self, tenant: TenantId, admit: Admit) -> Result<Pass, JobsError> {
        let slots = self.take_slots(tenant, self.inner.per_tenant);
        let visit = self
            .visit(tenant, admit, slots, self.inner.effects_per_tenant, true)
            .await?;
        let ids: Vec<i64> = visit
            .jobs
            .iter()
            .chain(&visit.effects)
            .map(|(row, _)| row.id)
            .collect();
        let jobs: Vec<PassJob> = visit
            .jobs
            .into_iter()
            .chain(visit.effects)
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
            unhandled: visit.unhandled,
            parked: visit.parked,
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

    /// One visit of `tenant` on `slots`: the tick (when `tick`), then up to `effects` effect slots
    /// (more by the jobs the tick enqueued, at most the tenant's share), then one transaction whose
    /// `BEGIN` carries its one lease statement (one round trip): the burial of expired last attempts,
    /// at most one plain job per slot and at most one effect job per effect slot (MR-5); its commit
    /// is the second round trip. Slots the lease did not use are given back.
    pub(crate) async fn visit(
        &self,
        tenant: TenantId,
        admit: Admit,
        mut slots: Vec<Share<TenantId>>,
        effects: u32,
        tick: bool,
    ) -> Result<Visit, JobsError> {
        let config = self.inner.config;
        let (ticked, tick_error) = if tick {
            self.visit_tick(tenant, admit).await
        } else {
            (Ticked::default(), None)
        };
        // Effect slots after the tick: only for the effect jobs that may be ready now.
        let fired = u32::try_from(ticked.enqueued.len()).unwrap_or(u32::MAX);
        let wanted = effects
            .saturating_add(fired)
            .min(self.inner.effects_per_tenant);
        let mut effect_slots = self.take_effects(tenant, admit, wanted);
        let short = effect_slots.len() < usize::try_from(wanted).unwrap_or(usize::MAX);
        // Before the transaction starts: the database counts the lease from that start.
        let started = Instant::now();
        let (kinds, effect_kinds) = self.leased_kinds(admit);
        let limit = u32::try_from(slots.len()).unwrap_or(u32::MAX);
        let effect_limit = if effect_kinds.is_empty() {
            0
        } else {
            u32::try_from(effect_slots.len()).unwrap_or(u32::MAX)
        };
        let stopping = self.inner.stopping.load(Ordering::Acquire);
        // Effect kinds limited by the effect slots (an effect job never takes a writer slot to
        // perform), in the same statement as the plain ones (decisions 2.3 "Effect jobs").
        let ask = queue::Ask {
            limit: if stopping { 0 } else { limit },
            kinds: &kinds,
            effect_limit: if stopping { 0 } else { effect_limit },
            effect_kinds: &effect_kinds,
            lease: config.lease,
            bury: config.bury_page,
            unhandled: Some(self.unhandled()),
            park: admit.parks(),
        };
        let mut wave = Wave::new();
        let at = wave.push(Item::Fixed(queue::lease_item(tenant, &ask)));
        // The `BEGIN` and the lease are bounded; the commit is not (it runs to its answer in its
        // own task, decisions 8), so a bound that fires never leaves leased rows unspawned: before
        // the commit is sent, dropping the transaction rolls the lease back.
        let lease = async {
            let (tx, answers) = self
                .inner
                .db
                .open(tenant, LEASE_OPENING, wave)
                .await
                .map_err(|e| e.error)?;
            let leases = queue::leases_of(answers.get(at))?;
            Ok::<_, DbError>((tx, leases))
        };
        let Ok(found) = tokio::time::timeout(config.visit, lease).await else {
            self.inner
                .metrics
                .failed(crate::metrics::Failure::VisitTimedOut);
            tracing::warn!(
                code = code::VISIT_TIMED_OUT,
                tenant = tenant.0,
                bound_ms = u64::try_from(config.visit.as_millis()).unwrap_or(u64::MAX),
                "a tenant's lease did not finish in time; moving on"
            );
            return Ok(Visit::timed_out(ticked, tick_error, started));
        };
        let (tx, leased) = found?;
        self.settle_lease(tenant, tx.commit().await, &leased)
            .await?;
        let queue::Leases {
            expired,
            unhandled,
            unhandled_kinds,
            jobs: leased,
            effects,
            bury_in,
            parked,
        } = leased;
        self.buried(tenant, expired, unhandled, &unhandled_kinds);
        self.inner.metrics.parked(parked);
        slots.truncate(leased.len());
        effect_slots.truncate(effects.len());
        Ok(Visit {
            ticked,
            tick_error,
            expired,
            jobs: leased.into_iter().zip(slots).collect(),
            effects: effects.into_iter().zip(effect_slots).collect(),
            deadline: started + config.lease.saturating_sub(config.margin()),
            unhandled,
            starved: short && !effect_kinds.is_empty(),
            bury_in,
            parked,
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
        let effect = self.is_effect(&row.kind);
        let metrics = &self.inner.metrics;
        let kind = metrics.kind(&row.kind);
        metrics.leased(kind, row.waited, row.attempts > 1);
        // The job is its own unit of work: its statements count under the `job` channel and its
        // module logic time is the job's (rule 20).
        let begin = zn_obs::Begin::new(zn_obs::Channel::Job).tenant(Some(tenant.0));
        let (outcome, done) = zn_obs::scope(begin, async {
            // Boxed: the run holds the job's whole transaction and handler (`large_futures`), one
            // allocation per job.
            let mut run = Box::pin(self.run(tenant, row, deadline));
            // A panicking handler is caught here, so the owed tick is settled and the slot given
            // back whatever the job did; its lease runs out and it is leased again.
            caught(run.as_mut()).await.unwrap_or_else(|| {
                tracing::error!(code = code::PANICKED, job = id, "a job handler panicked");
                (id, Outcome::Abandoned)
            })
        })
        .await;
        metrics.ended(kind, outcome.1, &done);
        // An effect job holds an effect slot, not a writer slot: each of its phases that holds one
        // settles the owed tick on it (`effect.rs`).
        if !effect {
            self.settle_tick(tenant).await;
        }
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
        let entry = self.inner.handlers.entry(&row.kind).cloned();
        if let Some(Entry {
            runs: Runs::Effect(effect),
            caller,
            ..
        }) = &entry
        {
            return crate::effect::run(self, tenant, row, deadline, effect.as_ref(), *caller).await;
        }
        let caller = entry.as_ref().is_some_and(|e| e.caller);
        let never = |why: String| Failure::Never(why);
        let Some(job) = Job::of(tenant, row, deadline) else {
            let why = format!("{}: the job names both a user and a role", code::NO_HANDLER);
            return self.release(tenant, row, &never(why)).await;
        };
        if let Err(why) = self.inner.handlers.fits(&job.kind, &job.run_as) {
            let why = format!("{}: {why}", code::PRINCIPAL);
            return self.release(tenant, row, &never(why)).await;
        }
        // A bulk kind runs its pages in transactions of their own (never caller-carrying).
        if let Some(Entry {
            runs: Runs::Bulk(bulk, pace),
            ..
        }) = &entry
        {
            return crate::bulk::run(self, tenant, row, &job, deadline, bulk.as_ref(), *pace).await;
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
        // A caller-carrying job's user, loaded again before its transaction opens.
        let job = match self.reload(job, caller).await {
            Ok(job) => job,
            Err(failure) => return self.release(tenant, row, &failure).await,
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
            ..Opening::default()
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

    /// Marks the job done in its own transaction and commits, both in one round trip (MR-5): the
    /// completion fails the transaction when the lease is no longer this worker's
    /// ([`queue::complete_held`]), so the `COMMIT` behind it rolls everything back.
    pub(crate) async fn finish(&self, tx: Tx, row: &Leased) -> Result<Outcome, DbError> {
        let mut wave = Wave::new();
        let at = wave.push(Item::Fixed(queue::complete_held(
            tx.tenant(),
            row.id,
            &row.token,
        )));
        match tx.finish(wave, End::Commit).await {
            Ok(_) => Ok(Outcome::Done),
            Err(e) if lost_lease(&e, at) => {
                tracing::warn!(
                    code = code::LEASE_LOST,
                    job = row.id,
                    "the lease ran out first; the work rolled back"
                );
                Ok(Outcome::LeaseLost)
            }
            Err(e) => Err(e.error),
        }
    }

    /// Releases a failed job in a new transaction: retried while attempts remain and the failure
    /// allows it, else buried; a handler that asked to wait ([`Failure::Later`]) is released by
    /// [`Worker::release_later`]. The log line carries the error's code and digest, never its text
    /// (module text may hold anything the logic wrote).
    pub(crate) async fn release(
        &self,
        tenant: TenantId,
        row: &Leased,
        failure: &Failure,
    ) -> Result<Outcome, DbError> {
        let cause = match failure {
            Failure::Retry(m) | Failure::Never(m) => m.as_str(),
            Failure::Later(wait) => return self.release_later(tenant, row, *wait).await,
        };
        let message = if cause.starts_with("ZN-J") {
            clipped(cause)
        } else {
            clipped(&format!("{}: {cause}", code::FAILED))
        };
        let retry = matches!(failure, Failure::Retry(_)) && row.attempts < row.max_attempts;
        let how = if retry {
            let wait = self.inner.config.backoff(row.attempts).as_secs();
            Release::Retry {
                delay_secs: u32::try_from(wait).unwrap_or(u32::MAX),
                error: &message,
            }
        } else {
            Release::Bury { error: &message }
        };
        let released = self.release_write(tenant, row, &how).await?;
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

    /// Gives back the jobs cut at shutdown, each `ready` again at once with the attempt its lease
    /// counted not counted, whatever attempt it was on (#663: a cut is no failure, so a job longer
    /// than the grace never dies of rolling deploys; a crash never comes here, so a job that crashes
    /// its worker still spends its attempts). One write per tenant over its jobs' ids and lease
    /// tokens, the tenants' writes side by side in this task under one visit bound, so the stop is
    /// bounded however slow the database is. The tokens make it safe even if a job's own transaction
    /// is still ending. A write that fails or does not answer in time is logged (`ZN-J710`), and its
    /// jobs run again once their leases end. Answers how many jobs were not given back, and why.
    pub(crate) async fn release_cuts(&self, cut: Vec<(TenantId, Leased)>) -> CutsLeft {
        let metrics = &self.inner.metrics;
        let mut by_tenant: HashMap<TenantId, Vec<Leased>> = HashMap::new();
        for (tenant, row) in cut {
            metrics.cut(metrics.kind(&row.kind));
            by_tenant.entry(tenant).or_default().push(row);
        }
        let message = format!(
            "{}: the job was stopped at shutdown and given back",
            code::TIMED_OUT
        );
        let total: usize = by_tenant.values().map(Vec::len).sum();
        let settled = std::sync::atomic::AtomicUsize::new(0);
        let given = std::sync::atomic::AtomicUsize::new(0);
        let writes: Vec<GiveBack<'_>> = by_tenant
            .iter()
            .map(|(&tenant, rows)| {
                let (message, settled, given) = (&message, &settled, &given);
                Box::pin(async move {
                    match self.give_back(tenant, rows, Some(message)).await {
                        Ok(_) => {
                            given.fetch_add(rows.len(), Ordering::Relaxed);
                        }
                        Err(e) => {
                            self.inner.metrics.failed(crate::metrics::Failure::ReleaseAtShutdown);
                            tracing::warn!(code = code::RELEASE_AT_SHUTDOWN, tenant = tenant.0, jobs = rows.len(), error = %e, "jobs cut at shutdown run again when their leases end");
                        }
                    }
                    settled.fetch_add(rows.len(), Ordering::Relaxed);
                }) as GiveBack<'_>
            })
            .collect();
        let bound = self.inner.config.visit;
        if tokio::time::timeout(bound, side_by_side(writes))
            .await
            .is_err()
        {
            self.inner
                .metrics
                .failed(crate::metrics::Failure::ReleaseAtShutdown);
            tracing::warn!(
                code = code::RELEASE_AT_SHUTDOWN,
                jobs = total.saturating_sub(settled.load(Ordering::Relaxed)),
                bound_ms = u64::try_from(bound.as_millis()).unwrap_or(u64::MAX),
                "giving back jobs cut at shutdown timed out; they run again when their leases end"
            );
        }
        let (settled, given) = (settled.into_inner(), given.into_inner());
        CutsLeft {
            failed: settled.saturating_sub(given),
            late: total.saturating_sub(settled),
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

    /// Ticks `tenant` if it is owed one, on the connection the job or effect phase that just ended
    /// freed (its writer slot is still held), bounded like a visit; a failure is logged and the next
    /// listing finds the tenant again.
    pub(crate) async fn settle_tick(&self, tenant: TenantId) {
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
            &self.inner.handlers,
        );
        match tokio::time::timeout(self.inner.config.visit, ticked).await {
            Ok(Ok(ticked)) => self.inner.metrics.deferred(admit, ticked.deferred),
            Ok(Err(e)) => {
                self.inner.metrics.failed(crate::metrics::Failure::Tick);
                tracing::warn!(code = code::DATABASE, tenant = tenant.0, error = %e, "the owed schedule tick failed");
            }
            Err(_) => {
                self.inner.metrics.failed(crate::metrics::Failure::Tick);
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

    // ── Effect jobs and caller-carrying kinds (mail M0-C1) ──

    /// The effect slots: in use, waiting, tenants holding some, refusals (rule 20).
    #[must_use]
    pub fn effects(&self) -> FairStats {
        self.inner.effects.stats()
    }

    /// Effect jobs one tenant performs at once.
    #[must_use]
    pub fn effects_per_tenant(&self) -> u32 {
        self.inner.effects_per_tenant
    }

    /// Up to `n` effect slots of `tenant` free now: none when the worker runs no effect kind or
    /// `admit` does not let effects run (a held or suspended tenant).
    pub(crate) fn take_effects(
        &self,
        tenant: TenantId,
        admit: Admit,
        n: u32,
    ) -> Vec<Share<TenantId>> {
        let mut slots = Vec::new();
        if admit != Admit::All || self.inner.handlers.effect_kinds().is_empty() {
            return slots;
        }
        while u32::try_from(slots.len()).unwrap_or(u32::MAX) < n {
            match self.inner.effects.try_acquire(&tenant, 1) {
                Ok(slot) => slots.push(slot),
                Err(_) => break,
            }
        }
        slots
    }

    /// What a visit leases under `admit`: the plain kinds and the effect kinds. A tenant admitted
    /// for framework work only (held or suspended) gets framework upkeep only ([`Admit::kind`]): no
    /// effect, caller-carrying, tenant-work or module kind (rule 19).
    pub(crate) fn leased_kinds(&self, admit: Admit) -> (Vec<String>, Vec<String>) {
        let handlers = &self.inner.handlers;
        let mut plain = Vec::new();
        let mut effects = Vec::new();
        for kind in handlers.kinds() {
            let Some(entry) = handlers.entry(&kind) else {
                continue;
            };
            let all = admit == Admit::All;
            match entry.runs {
                Runs::Effect(_) if all => effects.push(kind),
                // A bulk kind holds a writer slot like a plain one; it is tenant work.
                Runs::Plain(_) | Runs::Bulk(..) if admit.kind(&kind, handlers) => plain.push(kind),
                Runs::Effect(_) | Runs::Plain(_) | Runs::Bulk(..) => {}
            }
        }
        (plain, effects)
    }

    pub(crate) fn is_effect(&self, kind: &str) -> bool {
        self.inner
            .handlers
            .entry(kind)
            .is_some_and(|e| matches!(e.runs, Runs::Effect(_)))
    }

    /// `job` carrying its principal, loaded again through the host's reader when `caller`: one
    /// who can no longer act is `ZN-J717`, never retried; a reader that fails or passes the visit
    /// bound is retried.
    pub(crate) async fn reload(&self, job: Job, caller: bool) -> Result<Job, Failure> {
        if !caller {
            return Ok(job);
        }
        let RunAs::User(user) = job.run_as else {
            return Err(Failure::Never(format!(
                "{}: a caller-carrying job runs as a user",
                code::PRINCIPAL
            )));
        };
        let Some(callers) = self.inner.handlers.callers() else {
            return Err(Failure::Never(format!(
                "{}: no principal reader for caller-carrying kinds",
                code::EFFECT_MISUSE
            )));
        };
        let load = callers.load(&self.inner.db, job.tenant, user);
        match tokio::time::timeout(self.inner.config.visit, load).await {
            Ok(Ok(Some(acting))) => Ok(job.acting(acting)),
            Ok(Ok(None)) => Err(Failure::Never(format!(
                "{}: the user {user} the job runs as can no longer act",
                code::CALLER_GONE
            ))),
            Ok(Err(e)) => Err(Failure::Retry(format!(
                "{}: the job's user could not be loaded ({})",
                code::DATABASE,
                e.code()
            ))),
            Err(_) => Err(Failure::Retry(format!(
                "{}: loading the job's user did not finish within the visit bound",
                code::TIMED_OUT
            ))),
        }
    }

    /// [`Worker::release`] for a job that holds no writer slot (an effect job between its phases):
    /// it takes one first, waiting at most the visit bound, so the release's transaction never
    /// waits for a connection behind running jobs, and pays the owed tick on it before giving it
    /// back; without one it waits for the pool's own lane, logged (`ZN-J709`).
    pub(crate) async fn release_unslotted(
        &self,
        tenant: TenantId,
        row: &Leased,
        failure: &Failure,
    ) -> Result<Outcome, DbError> {
        let wait = self.inner.config.visit;
        let slot = self.inner.slots.acquire(&tenant, 1, wait).await.ok();
        if slot.is_none() {
            self.inner
                .metrics
                .failed(crate::metrics::Failure::VisitTimedOut);
            tracing::warn!(
                code = code::VISIT_TIMED_OUT,
                tenant = tenant.0,
                job = row.id,
                "no writer slot came free within the visit bound; releasing the effect job without one"
            );
        }
        let released = self.release(tenant, row, failure).await;
        if slot.is_some() {
            self.settle_tick(tenant).await;
        }
        drop(slot);
        released
    }

    /// At shutdown, once the grace ran out: every effect perform stops and records what finished.
    pub(crate) fn cut_effects(&self) {
        self.inner.cut.send_replace(true);
    }

    // ── One lease statement, finishes in the commit's round trip (MR-5) ──

    /// Releases `row` as `how` in a transaction of its own: `BEGIN`, the release and `COMMIT` in
    /// one round trip ([`Db::write`]); whether the lease was still its token's. A future dropped
    /// with the `COMMIT` in flight leaves the outcome to the server, which the lease token keeps
    /// safe either way (a second release of the same lease matches nothing).
    pub(crate) async fn release_write(
        &self,
        tenant: TenantId,
        row: &Leased,
        how: &Release<'_>,
    ) -> Result<bool, DbError> {
        let mut wave = Wave::new();
        let at = wave.push(Item::Fixed(queue::release_item(
            tenant, row.id, &row.token, how,
        )));
        let answers = self
            .inner
            .db
            .write(tenant, Opening::default(), wave, End::Commit)
            .await
            .map_err(|e| e.error)?;
        queue::released(answers.get(at))
    }

    // ── Job metrics (rule 20; `metrics.rs`) ──

    /// The registry of the worker's job families (by kind), rendered beside the process's by the
    /// metrics listener (`zn_obs::Source::registry`).
    #[must_use]
    pub fn registry(&self) -> &zn_obs::Registry {
        &self.inner.metrics.registry
    }

    /// Reads the queue depth across tenants (`zn_sql::Db::queue_depth`: ready and running jobs,
    /// tenants holding a ready job, each counted to `cap`) in one statement on a reader of the
    /// worker's pool within `deadline` (the wait for a connection included), and keeps it for the
    /// metrics; a failed or late read is counted and the last counts stay (rule 18). Never on a
    /// request path: the server reads it on a timer (`ZN_JOBS_DEPTH_MS`).
    ///
    /// # Errors
    /// `ZN-J701` when the read fails, or `cap` is outside 1 to `zn_sql::across::MAX_DEPTH_CAP`
    /// (`ZN-S390` inside it, nothing sent); `ZN-J711` when it ran past `deadline`.
    pub async fn refresh_depth(
        &self,
        cap: u32,
        deadline: Duration,
    ) -> Result<zn_sql::across::QueueDepth, JobsError> {
        let read = match tokio::time::timeout(deadline, self.inner.db.queue_depth(cap)).await {
            Ok(read) => read.map_err(JobsError::from),
            Err(_) => Err(JobsError::DepthTimedOut(deadline)),
        };
        self.inner.metrics.depth(read.as_ref().ok(), cap);
        read
    }

    // ── a handler's wait | #703 ──

    /// Releases a job whose handler asked to wait ([`Failure::Later`]; its transaction is rolled
    /// back) in a new transaction, one round trip as a retry's: `ready` again `wait` after the
    /// database's now, at least [`crate::MIN_LATER`], the attempt its lease took given back and its
    /// last error kept (`zn_sql::queue::later`). A wait above [`crate::MAX_LATER`] is a handler bug:
    /// `ZN-J713`, and the job is buried. A lease no longer the job's changes nothing.
    async fn release_later(
        &self,
        tenant: TenantId,
        row: &Leased,
        wait: Duration,
    ) -> Result<Outcome, DbError> {
        let delay = match crate::effect::later_delay(wait) {
            Ok(delay) => delay,
            Err(why) => {
                tracing::warn!(
                code = code::EFFECT_MISUSE,
                job = row.id,
                kind = %row.kind,
                "a job handler asked for too long a wait; the job is buried"
                );
                let released = self
                    .release_write(tenant, row, &Release::Bury { error: &why })
                    .await?;
                return Ok(if released {
                    Outcome::Buried
                } else {
                    Outcome::LeaseLost
                });
            }
        };
        let released = self
            .release_write(tenant, row, &Release::Later { delay })
            .await?;
        tracing::info!(
            job = row.id,
            kind = %row.kind,
            wait_s = delay.as_secs_f64(),
            "job waits"
        );
        Ok(if released {
            Outcome::Later
        } else {
            Outcome::LeaseLost
        })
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
pub(crate) async fn caught<F: Future>(mut fut: Pin<&mut F>) -> Option<F::Output> {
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
#[cfg(any(test, feature = "test-pass"))]
type PassJob = Pin<Box<dyn Future<Output = (i64, Outcome)> + Send>>;

/// Runs `jobs` concurrently in the calling task, so whatever measures the caller's statements (the
/// round-trip budget tests) counts theirs too; the outcomes of those that finish. A job that panics
/// is dropped (its transaction with it) and left to its lease, as a spawned one would be.
#[cfg(any(test, feature = "test-pass"))]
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

/// The jobs whose lease ran out on their last attempt one lease buries by default (`ZN_JOBS_BURY_PAGE`):
/// a few milliseconds of one lease statement; a larger backlog is buried over the next visits.
pub const BURY_PAGE: u32 = 1_000;

/// How long a job of a kind no handler of this worker runs may stay due by default before a lease
/// buries it (`ZN_JOBS_UNHANDLED_GRACE_H`, #598): far longer than a rolling deploy, in which a newer
/// release's kinds are unknown to the older workers for a few minutes.
pub const UNHANDLED_GRACE: Duration = Duration::from_hours(1);
/// The longest grace (`ZN_JOBS_UNHANDLED_GRACE_H`): 30 days, the dead letter list's default keep.
pub const MAX_UNHANDLED_GRACE: Duration = Duration::from_hours(720);

/// `ZN-J721` unless the due page is 1 to `zn_sql::across::MAX_DUE_LIMIT` tenants, the visit bound
/// 1 ms to [`MAX_VISIT`] (five minutes, the default lease: a bound above it no longer bounds a visit
/// in any useful sense), the burial page 1 to `zn_sql::queue::BURY_MAX` jobs, the unhandled grace 1
/// to 720 hours, the longest barren skip 1 ms to [`MAX_BARREN_SKIP`], the relist cap 0 to
/// [`MAX_RELIST`] and the sweep's settings in their ranges (`crate::sweep::check_sweep`).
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
    let (bury, max_bury) = (
        u64::from(config.bury_page),
        u64::from(zn_sql::queue::BURY_MAX),
    );
    if !(1..=max_bury).contains(&bury) {
        return Err(JobsError::Poll {
            setting: "ZN_JOBS_BURY_PAGE",
            value: bury,
            min: 1,
            max: max_bury,
        });
    }
    let hours = config.unhandled_grace.as_secs() / 3600;
    let max_hours = MAX_UNHANDLED_GRACE.as_secs() / 3600;
    if config.unhandled_grace < Duration::from_hours(1)
        || config.unhandled_grace > MAX_UNHANDLED_GRACE
    {
        return Err(JobsError::Poll {
            setting: "ZN_JOBS_UNHANDLED_GRACE_H",
            value: hours,
            min: 1,
            max: max_hours,
        });
    }
    let (barren, max_barren) = (millis(config.barren_max), millis(MAX_BARREN_SKIP));
    if !(1..=max_barren).contains(&barren) {
        return Err(JobsError::Poll {
            setting: "ZN_JOBS_BARREN_MAX_MS",
            value: barren,
            min: 1,
            max: max_barren,
        });
    }
    let (relist, max_relist) = (u64::from(config.relist_max), u64::from(MAX_RELIST));
    if relist > max_relist {
        return Err(JobsError::Poll {
            setting: "ZN_JOBS_RELIST_MAX",
            value: relist,
            min: 0,
            max: max_relist,
        });
    }
    crate::sweep::check_sweep(&config.sweep)
}

/// Effect jobs performing at once by default (`ZN_JOBS_EFFECTS`).
pub const DEFAULT_EFFECTS: u32 = 64;
/// The most effect jobs performing at once (`ZN_JOBS_EFFECTS`): each holds a task and its outcomes
/// in memory, never a connection.
pub const MAX_EFFECTS: u32 = 4096;

/// The default effects share per tenant: a quarter of `effects`, at least one, so one tenant's
/// campaign never takes every effect slot.
#[must_use]
pub fn effects_share(effects: u32) -> u32 {
    effects.div_ceil(4).max(1)
}

/// The effects share per tenant `config` asks for, or `ZN-J715` unless the effects are 1 to
/// [`MAX_EFFECTS`] and the share 1 to the effects.
///
/// # Errors
/// `ZN-J715` naming the setting, its value and its range.
pub(crate) fn check_effects(config: &Config) -> Result<u32, JobsError> {
    if !(1..=MAX_EFFECTS).contains(&config.effects) {
        return Err(JobsError::Effects {
            setting: "ZN_JOBS_EFFECTS",
            value: u64::from(config.effects),
            min: 1,
            max: u64::from(MAX_EFFECTS),
        });
    }
    let share = config
        .effects_per_tenant
        .unwrap_or_else(|| effects_share(config.effects));
    if !(1..=config.effects).contains(&share) {
        return Err(JobsError::Effects {
            setting: "ZN_JOBS_EFFECTS_PER_TENANT",
            value: u64::from(share),
            min: 1,
            max: u64::from(config.effects),
        });
    }
    Ok(share)
}

/// Whether a finish failed only because the job's completion at `at` found the lease gone: its
/// `ZNV01` verdict ([`queue::complete_held`]), so the transaction rolled back.
pub(crate) fn lost_lease(e: &WaveError, at: usize) -> bool {
    e.at == Some(at)
        && matches!(
            e.error,
            DbError::Verdict {
                verdict: Verdict::Missing,
                ..
            }
        )
}

// ── the burials of a lease | lease kinds (#598) ──

impl Worker {
    /// The burial of jobs of a kind this worker has no handler for, due for longer than the grace:
    /// every kind it knows, whatever a tenant's admission lets run now.
    fn unhandled(&self) -> queue::Unhandled<'_> {
        queue::Unhandled {
            known: &self.inner.known,
            grace: self.inner.config.unhandled_grace,
        }
    }

    /// Counts what a lease of `tenant` buried: `expired` last attempts whose lease ran out, and
    /// `unhandled` jobs of a kind no worker ran within the grace, logged with `ZN-J820` and the
    /// first [`queue::UNHANDLED_NAMES`] of their kinds (`kinds`, by name; module-declared names,
    /// never user data).
    fn buried(&self, tenant: TenantId, expired: u64, unhandled: u64, kinds: &[String]) {
        self.inner.metrics.expired(expired);
        self.inner.metrics.unhandled(unhandled);
        if unhandled > 0 {
            tracing::warn!(
                code = code::UNHANDLED,
                tenant = tenant.0,
                jobs = unhandled,
                kinds = %kinds.join(", "),
                "jobs of a kind no worker ran within the grace were buried"
            );
        }
    }
}

impl Visit {
    /// A visit whose lease did not finish in time: nothing leased or buried, and never a reason to
    /// skip the tenant ([`Visit::starved`]).
    fn timed_out(ticked: Ticked, tick_error: Option<JobsError>, started: Instant) -> Self {
        Self {
            ticked,
            tick_error,
            expired: 0,
            jobs: Vec::new(),
            effects: Vec::new(),
            deadline: started,
            unhandled: 0,
            starved: true,
            bury_in: None,
            parked: 0,
        }
    }
}

/// The opening of a visit's lease: the lease checks no record, so it takes its transaction id at
/// its first write and a visit that leases nothing uses no id (docs/decisions.md 2.2 "Deletes too
/// big for one request").
const LEASE_OPENING: Opening = Opening {
    statement: None,
    lock: None,
    id: TxId::OnWrite,
};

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
        let bury = |bury_page: u32| {
            check_poll(&Config {
                bury_page,
                ..Config::default()
            })
            .map_err(|e| e.to_string())
        };
        let top = zn_sql::queue::BURY_MAX;
        assert_eq!((bury(1), bury(top)), (Ok(()), Ok(())));
        for page in [0, top + 1] {
            assert!(
                bury(page).is_err_and(|e| e.starts_with("ZN-J721: ZN_JOBS_BURY_PAGE ")),
                "{page}"
            );
        }
    }

    #[test]
    fn the_effects_and_their_share_are_checked_at_their_limits() {
        let with = |effects: u32, per_tenant: Option<u32>| {
            check_effects(&Config {
                effects,
                effects_per_tenant: per_tenant,
                ..Config::default()
            })
            .map_err(|e| e.to_string())
        };
        assert_eq!(with(DEFAULT_EFFECTS, None), Ok(16), "a quarter by default");
        assert_eq!(with(1, None), Ok(1));
        assert_eq!(with(3, None), Ok(1));
        assert_eq!(with(MAX_EFFECTS, None), Ok(1024));
        assert_eq!(with(MAX_EFFECTS, Some(MAX_EFFECTS)), Ok(MAX_EFFECTS));
        assert_eq!(with(64, Some(1)), Ok(1));
        assert_eq!(with(64, Some(64)), Ok(64));
        for (effects, share, setting) in [
            (0, None, "ZN_JOBS_EFFECTS"),
            (MAX_EFFECTS + 1, None, "ZN_JOBS_EFFECTS"),
            (64, Some(0), "ZN_JOBS_EFFECTS_PER_TENANT"),
            (64, Some(65), "ZN_JOBS_EFFECTS_PER_TENANT"),
        ] {
            let refused = with(effects, share);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with(&format!("ZN-J715: {setting} "))),
                "{effects}, {share:?}: {refused:?}"
            );
        }
        assert_eq!(effects_share(0), 1);
        assert_eq!(effects_share(5), 2);
    }

    #[test]
    fn only_the_completions_own_missing_verdict_is_a_lost_lease() {
        let failed = |at, verdict| WaveError {
            at,
            error: DbError::Verdict {
                verdict,
                op: 0,
                ids: vec![7],
            },
            outcome: zn_sql::Outcome::RolledBack,
        };
        // The completion at position 2 found the lease gone.
        assert!(lost_lease(&failed(Some(2), Verdict::Missing), 2));
        // A `ZNV01` of another statement (a guarded wave of the handler's own) is the handler's
        // failure, not a lost lease; nor is a failure blamed on no statement.
        assert!(!lost_lease(&failed(Some(1), Verdict::Missing), 2));
        assert!(!lost_lease(&failed(None, Verdict::Missing), 2));
        // Another verdict at the completion's place is not a lost lease either.
        assert!(!lost_lease(&failed(Some(2), Verdict::Version), 2));
    }
}

// ── leased jobs given back by their tokens | shutdown and lost commits (#663) ──

/// The jobs cut at shutdown that [`Worker::release_cuts`] could not give back: they run again once
/// their leases end.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CutsLeft {
    /// Those whose tenant's write failed.
    pub(crate) failed: usize,
    /// Those whose tenant's write did not answer within the visit bound.
    pub(crate) late: usize,
}

/// One tenant's give-back write, polled in the caller's task ([`side_by_side`]).
type GiveBack<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Runs `writes` concurrently in the calling task, so whatever measures the caller's statements
/// counts theirs too, and a bound around this call drops every write still waiting.
async fn side_by_side(writes: Vec<GiveBack<'_>>) {
    let mut running: Vec<Option<GiveBack<'_>>> = writes.into_iter().map(Some).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for slot in &mut running {
            if let Some(write) = slot {
                if write.as_mut().poll(cx).is_ready() {
                    *slot = None;
                } else {
                    pending = true;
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
}

impl Worker {
    /// Gives `rows` of `tenant` back by their lease tokens in one transaction of its own (`BEGIN`,
    /// the statement and `COMMIT` in one round trip, [`Db::write`]): `ready` now, the attempt their
    /// lease counted not counted, `last_error` set to `error` or kept. How many were still held by
    /// their tokens (a lease that ran out and was taken again, or never committed, matches nothing).
    pub(crate) async fn give_back(
        &self,
        tenant: TenantId,
        rows: &[Leased],
        error: Option<&str>,
    ) -> Result<u64, DbError> {
        let jobs: Vec<(i64, &str)> = rows.iter().map(|r| (r.id, r.token.as_str())).collect();
        let mut wave = Wave::new();
        let at = wave.push(Item::Fixed(queue::give_back_item(tenant, &jobs, error)));
        let answers = self
            .inner
            .db
            .write(tenant, Opening::default(), wave, End::Commit)
            .await
            .map_err(|e| e.error)?;
        queue::given_back(answers.get(at))
    }

    /// After a lease's `COMMIT` answered `committed`: on an error, which leaves unknown whether the
    /// lease was kept (its answer lost after it landed, or rolled back), every job it took is given
    /// back by its token in a fresh write bounded by the visit bound, so a job it leased is never
    /// left unstarted until its lease runs out, spending an attempt (and buried with `ZN-J704` on its
    /// last) without running. A rolled-back lease's tokens match nothing. The commit's error is
    /// returned either way; a give-back that fails is logged.
    pub(crate) async fn settle_lease(
        &self,
        tenant: TenantId,
        committed: Result<(), DbError>,
        leased: &queue::Leases,
    ) -> Result<(), DbError> {
        let Err(e) = committed else {
            return Ok(());
        };
        let rows: Vec<Leased> = leased.jobs.iter().chain(&leased.effects).cloned().collect();
        if rows.is_empty() {
            return Err(e);
        }
        let given =
            tokio::time::timeout(self.inner.config.visit, self.give_back(tenant, &rows, None));
        match given.await {
            Ok(Ok(n)) => {
                tracing::warn!(code = e.code(), tenant = tenant.0, leased = rows.len(), given_back = n, error = %e, "a lease's commit failed; its jobs were given back");
            }
            Ok(Err(back)) => {
                tracing::warn!(code = code::DATABASE, tenant = tenant.0, leased = rows.len(), error = %back, "a lease whose commit failed could not be given back; its jobs run again when their leases end");
            }
            Err(_) => {
                tracing::warn!(
                    code = code::DATABASE,
                    tenant = tenant.0,
                    leased = rows.len(),
                    "giving back a lease whose commit failed timed out; its jobs run again when their leases end"
                );
            }
        }
        Err(e)
    }
}

#[cfg(test)]
mod give_back_tests;

// ── the longest skip of a barren tenant | back-off (#718) ──

/// The longest skip of a listed tenant whose visits find nothing this worker runs, by default
/// (`ZN_JOBS_BARREN_MAX_MS`): such a tenant costs about one lease a minute once backed off, and a
/// job enqueued for it that its due count cannot show waits at most this long. A tenant whose due
/// jobs are all of kinds no worker here runs is skipped past it to their first burial (#776): there
/// a listing with fewer due jobs cuts the skip back to this, so such a job waits longer only when
/// one of its jobs left and one came in between two listings and no drop is seen after, and then
/// at most until the burial (docs/decisions.md 2.3 "To the burial").
pub const BARREN_SKIP: Duration = Duration::from_mins(1);
/// The longest `ZN_JOBS_BARREN_MAX_MS`: one hour, the shortest unhandled grace, so the burial past
/// the grace is never later than one more grace.
pub const MAX_BARREN_SKIP: Duration = Duration::from_hours(1);

#[cfg(test)]
mod barren_tests {
    use std::time::Duration;

    use super::{BARREN_SKIP, Config, MAX_BARREN_SKIP, check_poll};

    #[test]
    fn the_longest_barren_skip_is_checked_at_its_limits() {
        let with = |ms: u64| {
            check_poll(&Config {
                barren_max: Duration::from_millis(ms),
                ..Config::default()
            })
            .map_err(|e| e.to_string())
        };
        assert_eq!(Config::default().barren_max, BARREN_SKIP);
        assert_eq!(BARREN_SKIP, Duration::from_mins(1));
        let top = u64::try_from(MAX_BARREN_SKIP.as_millis()).unwrap_or(u64::MAX);
        assert_eq!(top, 3_600_000);
        assert_eq!((with(1), with(top)), (Ok(()), Ok(())));
        for ms in [0, top + 1] {
            let refused = with(ms);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.starts_with("ZN-J721: ZN_JOBS_BARREN_MAX_MS ")
                        && e.contains("3600000")),
                "{ms}: {refused:?}"
            );
        }
    }
}

// ── a page of skipped tenants lists again at once | relist (#733) ──

/// Extra due listings per poll after a page of skipped tenants, by default (`ZN_JOBS_RELIST_MAX`):
/// with the default page of 100, the first listing and 10 more walk 1,100 skipped tenants a poll.
pub const RELIST_MAX: u32 = 10;
/// The most extra due listings per poll (`ZN_JOBS_RELIST_MAX`).
pub const MAX_RELIST: u32 = 1_000;

#[cfg(test)]
mod relist_tests {
    use super::{Config, MAX_RELIST, RELIST_MAX, check_poll};

    #[test]
    fn the_relist_cap_is_checked_at_its_limits() {
        let with = |n: u32| {
            check_poll(&Config {
                relist_max: n,
                ..Config::default()
            })
            .map_err(|e| e.to_string())
        };
        assert_eq!(Config::default().relist_max, RELIST_MAX);
        assert_eq!((RELIST_MAX, MAX_RELIST), (10, 1_000));
        assert_eq!((with(0), with(MAX_RELIST)), (Ok(()), Ok(())));
        let refused = with(MAX_RELIST + 1);
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with("ZN-J721: ZN_JOBS_RELIST_MAX ") && e.contains("1000")),
            "{refused:?}"
        );
    }
}

// ── failures logged and gone past | #665 ──

impl Worker {
    /// Counts `failure` in `zn_jobs_failures_total` (for the paths outside this module).
    pub(crate) fn failed(&self, failure: crate::metrics::Failure) {
        self.inner.metrics.failed(failure);
    }

    /// A visit's tick, bounded by the visit bound: what it did, or its failure, logged and counted
    /// (moved out of [`Worker::visit`] to keep it short).
    async fn visit_tick(&self, tenant: TenantId, admit: Admit) -> (Ticked, Option<JobsError>) {
        let config = self.inner.config;
        let ticked = tick_or_defer(
            &self.inner.db,
            tenant,
            &self.inner.schedules,
            config.spread,
            admit,
            &self.inner.handlers,
        );
        let ticked = match tokio::time::timeout(config.visit, ticked).await {
            Ok(ticked) => ticked,
            Err(_) => Err(JobsError::TimedOut(config.visit)),
        };
        match ticked {
            Ok(ticked) => {
                // A tick owed to this tenant is paid.
                self.owed().remove(&tenant);
                self.inner.metrics.deferred(admit, ticked.deferred);
                (ticked, None)
            }
            Err(e) => {
                self.inner.metrics.failed(crate::metrics::Failure::Tick);
                tracing::warn!(code = e.code(), tenant = tenant.0, error = %e, "the schedule tick failed; running due jobs anyway");
                (Ticked::default(), Some(e))
            }
        }
    }
}

// ── a bulk run that failed after committing pages | #898 ──

impl Worker {
    /// Releases a bulk job whose run committed at least one page before `cause` (a retryable
    /// failure, or the end of its lease) stopped it: `ready` again after the backoff of its attempt,
    /// with the error, and the attempt its lease took given back
    /// ([`zn_sql::queue::Release::Progressed`]), so only runs that fail before any progress spend
    /// attempts and a long job that keeps moving is never buried for the failures of its life
    /// (docs/decisions.md 2.3 "Bulk jobs"). Logged as [`Worker::release`] logs, with its code and
    /// digest only.
    pub(crate) async fn release_progressed(
        &self,
        tenant: TenantId,
        row: &Leased,
        cause: &str,
    ) -> Result<Outcome, DbError> {
        let message = if cause.starts_with("ZN-J") {
            clipped(cause)
        } else {
            clipped(&format!("{}: {cause}", code::FAILED))
        };
        let wait = self.inner.config.backoff(row.attempts).as_secs();
        let how = Release::Progressed {
            delay_secs: u32::try_from(wait).unwrap_or(u32::MAX),
            error: &message,
        };
        let released = self.release_write(tenant, row, &how).await?;
        tracing::info!(
            job = row.id,
            kind = %row.kind,
            retry = true,
            progressed = true,
            code = code_of(cause, code::FAILED),
            error = %digest(cause),
            "job failed"
        );
        Ok(if released {
            Outcome::Retried
        } else {
            Outcome::LeaseLost
        })
    }

    /// Tells the worker it is stopping, as the start of a shutdown does ([`Worker::serve`]): no new
    /// lease, and a bulk run gives its job back at its next page boundary. Test builds only (the
    /// `test-pass` feature), so a test can stop a run at a point it chooses without a timer.
    #[cfg(any(test, feature = "test-pass"))]
    pub fn stop_leasing(&self) {
        self.inner.stopping.store(true, Ordering::Release);
    }
}
