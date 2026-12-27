//! Server-side bounds of every connection (`docs/decisions.md` section 8, "Limits per lane").
//!
//! Each lane of a [`super::Db`] (the shared point readers, the leased range scanners, the leased
//! writers) and the control and owner connections carry [`Limits`]: `statement_timeout`,
//! `lock_timeout`, `idle_in_transaction_session_timeout`, `transaction_timeout` and
//! `client_connection_check_interval`, sent as startup options so they cost no round trip. Every new
//! connection reads them back once, before its first use, and is refused (`ZN-S326`) when the
//! server applies something else: a pooler that drops startup options would otherwise leave the lane
//! unbounded. Every connection also sends `jit=off` and reads it back in the same statement (see
//! [`JIT`]). A transaction may raise its own statement and lock bounds with an [`Opening`], which
//! rides in the `BEGIN` text and adds no statement.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio_postgres::Client;

use super::memory::{
    self, ANSWER_BYTES_LIMIT, ANSWER_MEMORY, ANSWER_MEMORY_LIMIT, MAX_ANSWER_BYTES,
    MIN_ANSWER_BYTES,
};
use super::{AggregateSetting, AggregateShare, DbConfig, Endpoint, Owned, open_owned};
use crate::error::DbError;
use crate::query::{MAX_ANSWER_CELLS, TenantId};
use crate::render;

/// Server-side bounds of one connection lane, sent as startup options
/// (`-c statement_timeout=5000 -c lock_timeout=2000 ...`, milliseconds), so they cost no round trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// `statement_timeout`: one statement (`57014`).
    pub statement: Duration,
    /// `lock_timeout`: one lock wait, row or table (`55P03`).
    pub lock: Duration,
    /// `idle_in_transaction_session_timeout` (`25P03`, the connection is closed). Matters on writers
    /// only: readers and scanners never hold a transaction open.
    pub idle_in_transaction: Duration,
    /// `transaction_timeout` (`25P04`, the connection is closed). Writers only; `None` = off, which
    /// readers and scanners must be (it would end a shared connection under its pipelined reads).
    pub transaction: Option<Duration>,
    /// `client_connection_check_interval`: a backend whose client went away stops its statement
    /// within this time instead of running to the end.
    pub client_check: Duration,
}

/// How long and how fairly `Db::begin` and a range read wait for a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waits {
    /// Most time `begin` (or a range read) waits for a free connection; then `ZN-S327`.
    pub connection: Duration,
    /// Most connections of a leased lane (writers, scanners) one tenant may hold at once (at least
    /// 1, and below the lane size when the lane has two or more connections).
    pub per_tenant: usize,
}

/// Per-transaction bounds above the lane's, sent in the `BEGIN` text (`set_config(.., true)`, the
/// function form of `SET LOCAL`), so they add no statement. A bound below 1 ms is sent as 1 ms (0
/// would switch it off).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Opening {
    /// `statement_timeout` for this transaction only.
    pub statement: Option<Duration>,
    /// `lock_timeout` for this transaction only.
    pub lock: Option<Duration>,
    /// When the transaction takes its id: in its opening statement unless it checks no record.
    pub id: TxId,
}

/// When a write transaction takes its id (docs/decisions.md 2.2 "Deletes too big for one request").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TxId {
    /// In the statement that opens it ([`render::begin`]), so every check it makes sits in a later
    /// statement, whose snapshot is taken after the id exists, and a delete job's fence waits for it.
    #[default]
    First,
    /// At its first write, as Postgres does by itself ([`render::begin_read`]'s opening): only for a
    /// transaction that checks no record before writing (the job lease visit, the schedule tick), so
    /// a visit that finds nothing to do uses no id.
    OnWrite,
}

/// The longest bound Postgres accepts: `INT_MAX` milliseconds (about 24.8 days).
pub const MAX_BOUND: Duration = Duration::from_millis(i32::MAX as u64);

/// Most connections of one lane.
pub const MAX_LANE: usize = 256;

/// Point readers' statement bound: every statement there is a primary-key probe.
pub const POINT_STATEMENT: Duration = Duration::from_secs(2);
/// Range scanners' statement bound: searches, lists, counts and groups end at or before the request
/// deadline (10 s).
pub const RANGE_STATEMENT: Duration = Duration::from_secs(8);
/// Request writers' statement bound.
pub const WRITE_STATEMENT: Duration = Duration::from_secs(5);
/// Request writers' lock wait: a row held longer by another writer is a `409` to retry.
pub const WRITE_LOCK: Duration = Duration::from_secs(2);
/// Readers' and scanners' lock wait: reads take `AccessShareLock` only, so this bites exactly when
/// DDL holds the table, and the read fails fast instead of queueing behind the migration.
pub const READ_LOCK: Duration = Duration::from_secs(1);
/// Request writers' idle-in-transaction bound.
pub const WRITE_IDLE: Duration = Duration::from_secs(15);
/// Request writers' transaction backstop for a leaked `Tx`: above the request deadline, so a live
/// request is never ended by it.
pub const WRITE_TRANSACTION: Duration = Duration::from_secs(12);
/// Most rows one wave `Lock` locks by default ([`DbConfig::lock_cap`], the server's
/// `ZN_LOCK_CAP`): the synchronous fan-out bound of docs/decisions.md 4; more goes to a job.
pub const LOCK_CAP: u32 = 10_000;
/// The largest [`DbConfig::lock_cap`]: a hundred times the default. Each locked row is marked in its
/// tuple, not held in memory, but one statement locking more holds other writers back for longer
/// than a request lasts.
pub const MAX_LOCK_CAP: u32 = 1_000_000;
/// How often a backend checks that its client is still there, on request lanes.
pub const CLIENT_CHECK: Duration = Duration::from_secs(1);
/// The request lanes' connection wait.
pub const CONNECTION_WAIT: Duration = Duration::from_secs(1);
/// Job writers' statement bound; a job kind needing more says so with an [`Opening`].
pub const JOB_STATEMENT: Duration = Duration::from_secs(30);
/// Job writers' lock wait.
pub const JOB_LOCK: Duration = Duration::from_secs(5);
/// Job writers' idle-in-transaction bound.
pub const JOB_IDLE: Duration = Duration::from_secs(60);
/// Job writers' transaction bound: the 300 s lease less 5 s.
pub const JOB_TRANSACTION: Duration = Duration::from_secs(295);
/// Job writers' connection wait: the worker caps its batch at the writers, so this bounds only a
/// release or a pass waiting behind running jobs.
pub const JOB_CONNECTION_WAIT: Duration = Duration::from_secs(30);
/// The install executor's statement bound (one backfill page, a recompute page).
pub const INSTALL_STATEMENT: Duration = Duration::from_secs(600);
/// The install executor's lock wait.
pub const INSTALL_LOCK: Duration = Duration::from_secs(5);
/// Idle-in-transaction bound of the install, job and owner connections.
pub const LONG_IDLE: Duration = Duration::from_secs(60);
/// `client_connection_check_interval` of the install and owner connections.
pub const SLOW_CLIENT_CHECK: Duration = Duration::from_secs(5);
/// The install executor's connection wait.
pub const INSTALL_CONNECTION_WAIT: Duration = Duration::from_secs(60);
/// The control connection's statement bound.
pub const CONTROL_STATEMENT: Duration = Duration::from_secs(5);
/// The control connection's lock wait.
pub const CONTROL_LOCK: Duration = Duration::from_secs(2);
/// The control connection's idle-in-transaction bound.
pub const CONTROL_IDLE: Duration = Duration::from_secs(30);
/// The control connection's transaction bound.
pub const CONTROL_TRANSACTION: Duration = Duration::from_secs(10);
/// The owner (DDL) connection's statement bound.
pub const ADMIN_STATEMENT: Duration = Duration::from_secs(600);
/// The owner (DDL) connection's lock wait: an `ACCESS EXCLUSIVE` request waiting in the lock queue
/// blocks every reader behind it, so a short wait and a retry beat a long wait.
pub const ADMIN_LOCK: Duration = Duration::from_secs(3);

impl Limits {
    /// The shared point readers.
    pub const POINT: Self = Self {
        statement: POINT_STATEMENT,
        lock: READ_LOCK,
        idle_in_transaction: WRITE_IDLE,
        transaction: None,
        client_check: CLIENT_CHECK,
    };
    /// The leased range scanners.
    pub const RANGE: Self = Self {
        statement: RANGE_STATEMENT,
        ..Self::POINT
    };
    /// The request writers.
    pub const WRITE: Self = Self {
        statement: WRITE_STATEMENT,
        lock: WRITE_LOCK,
        idle_in_transaction: WRITE_IDLE,
        transaction: Some(WRITE_TRANSACTION),
        client_check: CLIENT_CHECK,
    };
    /// The job writers.
    pub const JOB: Self = Self {
        statement: JOB_STATEMENT,
        lock: JOB_LOCK,
        idle_in_transaction: JOB_IDLE,
        transaction: Some(JOB_TRANSACTION),
        client_check: CLIENT_CHECK,
    };
    /// Every lane of the install executor's data pool.
    pub const INSTALL: Self = Self {
        statement: INSTALL_STATEMENT,
        lock: INSTALL_LOCK,
        idle_in_transaction: LONG_IDLE,
        transaction: None,
        client_check: SLOW_CLIENT_CHECK,
    };
    /// The control connection.
    pub const CONTROL: Self = Self {
        statement: CONTROL_STATEMENT,
        lock: CONTROL_LOCK,
        idle_in_transaction: CONTROL_IDLE,
        transaction: Some(CONTROL_TRANSACTION),
        client_check: CLIENT_CHECK,
    };
    /// The owner connection (DDL, setup scripts).
    pub const ADMIN: Self = Self {
        statement: ADMIN_STATEMENT,
        lock: ADMIN_LOCK,
        idle_in_transaction: LONG_IDLE,
        transaction: None,
        client_check: SLOW_CLIENT_CHECK,
    };

    /// The five settings as Postgres reports them in `pg_settings.setting` (milliseconds), in the
    /// order of [`SETTINGS`]; `client_check` as 0 when the server's platform cannot check.
    fn settings(&self, client_check: bool) -> [u64; 5] {
        [
            millis(self.statement),
            millis(self.lock),
            millis(self.idle_in_transaction),
            self.transaction.map_or(0, millis),
            if client_check {
                millis(self.client_check)
            } else {
                0
            },
        ]
    }

    /// The startup options that set the five, e.g. `-c statement_timeout=5000 -c lock_timeout=2000
    /// ...`; `transaction_timeout=0` when it is off, never left to a role or database default.
    #[must_use]
    pub fn options(&self) -> String {
        self.options_with(true)
    }

    fn options_with(&self, client_check: bool) -> String {
        let values = self.settings(client_check);
        let mut options = SETTINGS
            .iter()
            .zip(values)
            .map(|(name, v)| format!("-c {name}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
        let _ = write!(options, " -c jit={JIT}");
        options
    }

    /// `ZN-S326` when a bound is below 1 ms or above [`MAX_BOUND`].
    ///
    /// # Errors
    /// `ZN-S326`.
    pub fn check(&self, lane: &str) -> Result<(), DbError> {
        let named = [
            ("statement_timeout", Some(self.statement)),
            ("lock_timeout", Some(self.lock)),
            (
                "idle_in_transaction_session_timeout",
                Some(self.idle_in_transaction),
            ),
            ("transaction_timeout", self.transaction),
            ("client_connection_check_interval", Some(self.client_check)),
        ];
        for (name, value) in named {
            if let Some(d) = value {
                bound(lane, name, d)?;
            }
        }
        Ok(())
    }
}

/// The settings every connection sets and reads back, in the order [`VERIFY`] reads them.
const SETTINGS: [&str; 5] = [
    "statement_timeout",
    "lock_timeout",
    "idle_in_transaction_session_timeout",
    "transaction_timeout",
    "client_connection_check_interval",
];

/// `jit` on every connection: off. The framework's statements are keyset pages, point probes and
/// bounded writes; on a large table the planner's cost estimate can pass `jit_above_cost` and compile
/// the plan, which took 0.7 to 0.9 s of a 3 s list read in the measured review (docs/decisions.md
/// section 8, "Limits per lane"), more than the read itself once it is indexed. Read back like the
/// bounds, so a pooler that drops startup options is refused instead of compiling silently.
pub const JIT: &str = "off";

/// The oldest Postgres the framework runs on (`server_version_num`): 18.0.
pub const MIN_SERVER_VERSION: u32 = 180_000;

/// Reads the five settings back, in the order of [`SETTINGS`], then the server version, then `jit`.
const VERIFY: &str = "SELECT \
     (SELECT setting FROM pg_settings WHERE name = 'statement_timeout'), \
     (SELECT setting FROM pg_settings WHERE name = 'lock_timeout'), \
     (SELECT setting FROM pg_settings WHERE name = 'idle_in_transaction_session_timeout'), \
     (SELECT setting FROM pg_settings WHERE name = 'transaction_timeout'), \
     (SELECT setting FROM pg_settings WHERE name = 'client_connection_check_interval'), \
     current_setting('server_version_num'), \
     current_setting('jit')";

/// Whole milliseconds, rounded up, so a bound of 1 µs is 1 ms and never 0 (off).
fn millis(d: Duration) -> u64 {
    let ms = d.as_millis();
    let up = if d.subsec_nanos().is_multiple_of(1_000_000) {
        ms
    } else {
        ms + 1
    };
    u64::try_from(up).unwrap_or(u64::MAX)
}

fn bound(lane: &str, name: &str, d: Duration) -> Result<(), DbError> {
    if d < Duration::from_millis(1) {
        return Err(DbError::Limits(format!(
            "the {lane} lane's {name} is below 1 ms; every bound is at least 1 ms (0 would switch \
             it off)"
        )));
    }
    if d > MAX_BOUND {
        return Err(DbError::Limits(format!(
            "the {lane} lane's {name} is above {} ms, the most Postgres accepts",
            MAX_BOUND.as_millis()
        )));
    }
    Ok(())
}

impl Waits {
    /// The per-tenant share of a lane of `size` connections: all but one, so one tenant never holds
    /// the last; the whole lane when it has a single connection.
    #[must_use]
    pub const fn share(size: usize) -> usize {
        if size >= 2 { size - 1 } else { 1 }
    }
}

impl Opening {
    /// The `BEGIN` text for `tenant` with these bounds: the tenant setting and each bound in the one
    /// `SELECT` that follows `BEGIN`, so the opening adds no statement.
    ///
    /// # Errors
    /// `ZN-S326` for a bound above [`MAX_BOUND`].
    pub(crate) fn begin(&self, tenant: TenantId) -> Result<String, DbError> {
        self.bounds(match self.id {
            TxId::First => render::begin(tenant),
            TxId::OnWrite => render::begin_read(tenant),
        })
    }

    /// [`Opening::begin`] for a read-only transaction: the opening without the transaction id
    /// ([`render::begin_read`]).
    ///
    /// # Errors
    /// As [`Opening::begin`].
    pub(crate) fn begin_read(&self, tenant: TenantId) -> Result<String, DbError> {
        self.bounds(render::begin_read(tenant))
    }

    /// `text` with each bound appended to its `SELECT`.
    fn bounds(&self, mut text: String) -> Result<String, DbError> {
        for (name, value) in [
            ("statement_timeout", self.statement),
            ("lock_timeout", self.lock),
        ] {
            if let Some(d) = value {
                let d = d.max(Duration::from_millis(1));
                bound("opening", name, d)?;
                let _ = write!(text, ", set_config('{name}', '{}', true)", millis(d));
            }
        }
        Ok(text)
    }
}

impl DbConfig {
    /// The request pool: 2 point readers, 4 range scanners, 4 writers (`docs/decisions.md` section
    /// 8, 13 connections per process with the job pool).
    #[must_use]
    pub fn requests(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            readers: 2,
            writers: 4,
            scanners: 4,
            point: Limits::POINT,
            range: Limits::RANGE,
            write: Limits::WRITE,
            waits: Waits {
                connection: CONNECTION_WAIT,
                per_tenant: Waits::share(4),
            },
            answer_cells: MAX_ANSWER_CELLS,
            lock_cap: LOCK_CAP,
            answer_bytes: MAX_ANSWER_BYTES,
            answer_memory: ANSWER_MEMORY,
            application_name: None,
            aggregates: AggregateSetting::Lane,
        }
    }

    /// The job pool: one reader and `writers` job writers (`ZN_JOBS_WRITERS`), long statements; range
    /// reads share the reader.
    #[must_use]
    pub fn jobs(url: impl Into<String>, writers: usize) -> Self {
        Self {
            url: url.into(),
            readers: 1,
            writers,
            scanners: 0,
            point: Limits::POINT,
            range: Limits::RANGE,
            write: Limits::JOB,
            waits: Waits {
                connection: JOB_CONNECTION_WAIT,
                per_tenant: Waits::share(writers),
            },
            answer_cells: MAX_ANSWER_CELLS,
            lock_cap: LOCK_CAP,
            answer_bytes: MAX_ANSWER_BYTES,
            answer_memory: ANSWER_MEMORY,
            application_name: None,
            aggregates: AggregateSetting::Off,
        }
    }

    /// The install executor's data pool at boot and in `zn migrate`: one reader, two writers, every
    /// lane on the install bounds (pages of a backfill or recompute may take minutes).
    #[must_use]
    pub fn install(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            readers: 1,
            writers: 2,
            scanners: 0,
            point: Limits::INSTALL,
            range: Limits::INSTALL,
            write: Limits::INSTALL,
            waits: Waits {
                connection: INSTALL_CONNECTION_WAIT,
                per_tenant: Waits::share(2),
            },
            answer_cells: MAX_ANSWER_CELLS,
            lock_cap: LOCK_CAP,
            answer_bytes: MAX_ANSWER_BYTES,
            answer_memory: ANSWER_MEMORY,
            application_name: None,
            aggregates: AggregateSetting::Off,
        }
    }

    /// `ZN-S326` when the limits contradict each other (`docs/decisions.md` section 8): a lane of no
    /// connections or more than [`MAX_LANE`], a bound below 1 ms or above [`MAX_BOUND`], a
    /// `transaction_timeout` on the readers or scanners, a range statement bound below the point one,
    /// a connection wait below 1 ms, or a per-tenant share of 0 or of a whole lane of two or more.
    ///
    /// # Errors
    /// `ZN-S326`, the first contradiction found.
    pub fn check(&self) -> Result<(), DbError> {
        for (lane, size, least) in [
            ("readers", self.readers, 1),
            ("writers", self.writers, 1),
            ("scanners", self.scanners, 0),
        ] {
            if size < least || size > MAX_LANE {
                return Err(DbError::Limits(format!(
                    "{size} {lane}: a lane holds {least} to {MAX_LANE} connections"
                )));
            }
        }
        self.point.check("point")?;
        self.range.check("range")?;
        self.write.check("write")?;
        for (lane, limits) in [("point", &self.point), ("range", &self.range)] {
            if limits.transaction.is_some() {
                return Err(DbError::Limits(format!(
                    "the {lane} lane has a transaction_timeout: it would end the connection under \
                     its pipelined or leased reads; leave it off (None)"
                )));
            }
        }
        if self.range.statement < self.point.statement {
            return Err(DbError::Limits(
                "the range lane's statement_timeout is below the point lane's: point reads are the \
                 short probes"
                    .to_owned(),
            ));
        }
        bound("wait", "connection wait", self.waits.connection)?;
        let share = self.waits.per_tenant;
        for (lane, size) in [("writers", self.writers), ("scanners", self.scanners)] {
            if share == 0 || (size >= 2 && share >= size) {
                return Err(DbError::Limits(format!(
                    "a per-tenant share of {share} for {size} {lane}: at least 1, and below the lane \
                     size when it has two or more, so one tenant never holds the last connection"
                )));
            }
        }
        if self.answer_cells == 0 {
            return Err(DbError::Limits(
                "answer_cells of 0: an answer must hold at least one value".to_owned(),
            ));
        }
        if self.lock_cap == 0 || self.lock_cap > MAX_LOCK_CAP {
            return Err(DbError::Limits(format!(
                "lock_cap of {}: a wave's lock takes 1 to {MAX_LOCK_CAP} rows",
                self.lock_cap
            )));
        }
        if let Some(share) = self.aggregate_share() {
            share.check(self.range_lane())?;
        }
        self.check_answers()
    }

    /// The answer memory rules of [`DbConfig::check`]: `answer_bytes` from [`MIN_ANSWER_BYTES`] to
    /// [`ANSWER_BYTES_LIMIT`], and `answer_memory` at least twice the memory of the largest answer
    /// (a tenant's half holds one) and at most [`ANSWER_MEMORY_LIMIT`].
    fn check_answers(&self) -> Result<(), DbError> {
        if !(MIN_ANSWER_BYTES..=ANSWER_BYTES_LIMIT).contains(&self.answer_bytes) {
            return Err(DbError::Limits(format!(
                "answer_bytes of {}: one answer holds {MIN_ANSWER_BYTES} to {ANSWER_BYTES_LIMIT} \
                 bytes",
                self.answer_bytes
            )));
        }
        let least = memory::charge(self.answer_bytes, self.answer_bytes, 0).saturating_mul(2);
        if self.answer_memory < least || self.answer_memory > ANSWER_MEMORY_LIMIT {
            return Err(DbError::Limits(format!(
                "answer_memory of {}: at least {least} (a tenant's half holds the largest answer, \
                 {} times answer_bytes) and at most {ANSWER_MEMORY_LIMIT}",
                self.answer_memory,
                memory::FACTOR
            )));
        }
        Ok(())
    }

    /// [`DbConfig::check`] and the rules that need the request deadline: the point, range and write
    /// statement bounds below it (a statement ends before the request does), and the writers'
    /// `transaction_timeout`, when set, at least the deadline (a live request is never ended by it;
    /// it is the backstop for a leaked transaction).
    ///
    /// # Errors
    /// `ZN-S326`.
    pub fn check_requests(&self, deadline: Duration) -> Result<(), DbError> {
        self.check()?;
        let ms = deadline.as_millis();
        for (lane, statement) in [
            ("point", self.point.statement),
            ("range", self.range.statement),
            ("write", self.write.statement),
        ] {
            if statement >= deadline {
                return Err(DbError::Limits(format!(
                    "the {lane} lane's statement_timeout ({} ms) is not below the request deadline \
                     ({ms} ms)",
                    statement.as_millis()
                )));
            }
        }
        if let Some(t) = self.write.transaction
            && t < deadline
        {
            return Err(DbError::Limits(format!(
                "the writers' transaction_timeout ({} ms) is below the request deadline ({ms} ms): \
                 it would end live requests",
                t.as_millis()
            )));
        }
        if let Some(share) = self.aggregate_share()
            && share.wait.saturating_add(self.range.statement) >= deadline
        {
            return Err(DbError::Limits(format!(
                "the aggregate wait ({} ms) and the range lane's statement_timeout ({} ms) are not \
                 below the request deadline ({ms} ms): an aggregate read admitted at the end of its \
                 wait would outlive its request",
                share.wait.as_millis(),
                self.range.statement.as_millis()
            )));
        }
        Ok(())
    }

    /// [`DbConfig::check`] and the job rule: the writers' `transaction_timeout` is set and below the
    /// job `lease`, so a transaction never outlives the lease that admitted it.
    ///
    /// # Errors
    /// `ZN-S326`.
    pub fn check_jobs(&self, lease: Duration) -> Result<(), DbError> {
        self.check()?;
        match self.write.transaction {
            Some(t) if t < lease => Ok(()),
            t => Err(DbError::Limits(format!(
                "the job writers' transaction_timeout ({}) must be set and below the lease ({} ms)",
                t.map_or_else(|| "off".to_owned(), |t| format!("{} ms", t.as_millis())),
                lease.as_millis()
            ))),
        }
    }

    /// The aggregate share [`DbConfig::aggregates`] gives this pool: `None` when off, the defaults
    /// for its range lane ([`AggregateShare::for_lane`]) when [`AggregateSetting::Lane`].
    #[must_use]
    pub fn aggregate_share(&self) -> Option<AggregateShare> {
        match self.aggregates {
            AggregateSetting::Off => None,
            AggregateSetting::Lane => Some(AggregateShare::for_lane(self.range_lane())),
            AggregateSetting::Share(share) => Some(share),
        }
    }

    /// The connections range reads run on: the scanners, or the readers when there are none.
    fn range_lane(&self) -> usize {
        if self.scanners == 0 {
            self.readers
        } else {
            self.scanners
        }
    }
}

/// A connection target with its lane's limits as startup options, and how to open and check one.
pub(crate) struct Bounded {
    endpoint: Endpoint,
    /// The same without `client_connection_check_interval`, for a server whose platform has no
    /// client check (it refuses a non-zero value at startup).
    fallback: Endpoint,
    limits: Limits,
    lane: &'static str,
    /// Set once the server refused the client check; logged once.
    no_client_check: AtomicBool,
}

impl Bounded {
    pub(crate) fn new(base: &Endpoint, limits: Limits, lane: &'static str) -> Self {
        Self {
            endpoint: base.with_options(&limits.options_with(true)),
            fallback: base.with_options(&limits.options_with(false)),
            limits,
            lane,
            no_client_check: AtomicBool::new(false),
        }
    }

    /// The bound of opening one connection (`connect_timeout` per host).
    pub(crate) fn connect_bound(&self) -> Duration {
        super::connect_bound(&self.endpoint.config)
    }

    /// Opens one connection and reads its five settings back (one round trip, never per request,
    /// not counted by the meter: it is part of opening the connection, like the startup exchange).
    ///
    /// # Errors
    /// `ZN-S320` when it cannot be opened, `ZN-S326` when the server applies other settings.
    pub(crate) async fn open(&self) -> Result<Owned, DbError> {
        let checked = !self.no_client_check.load(Ordering::Relaxed);
        let target = if checked {
            &self.endpoint
        } else {
            &self.fallback
        };
        let client = match open_owned(target).await {
            Err(DbError::Limits(m)) if checked && m == CLIENT_CHECK_REFUSED => {
                if !self.no_client_check.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        lane = self.lane,
                        "the database server's platform has no client connection check: a \
                         statement whose client went away runs until its statement_timeout"
                    );
                }
                open_owned(&self.fallback).await?
            }
            other => other?,
        };
        let client_check = !self.no_client_check.load(Ordering::Relaxed);
        verify(&client, &self.limits, client_check, self.lane).await?;
        Ok(client)
    }
}

/// The marker [`super::open`] answers with when the server refused a non-zero
/// `client_connection_check_interval` (only Linux servers support it).
pub(crate) const CLIENT_CHECK_REFUSED: &str = "client_connection_check_interval is not supported";

/// What a refused startup means, from its SQLSTATE and message, when it is about the lane's own
/// options: the client check not supported on the server's platform (only Linux has it), or a
/// server that does not know `transaction_timeout` (`42704`: Postgres 16 or older, `ZN-S328`).
pub(crate) fn startup_refusal(sqlstate: &str, message: &str) -> Option<DbError> {
    match sqlstate {
        "22023" if message.contains("client_connection_check_interval") => {
            Some(DbError::Limits(CLIENT_CHECK_REFUSED.to_owned()))
        }
        "42704" if message.contains("transaction_timeout") => Some(DbError::OldServer(
            "16 or older (it does not know transaction_timeout)".to_owned(),
        )),
        _ => None,
    }
}

async fn verify(
    client: &Client,
    limits: &Limits,
    client_check: bool,
    lane: &str,
) -> Result<(), DbError> {
    let rows = client.query(VERIFY, &[]).await?;
    let got: Vec<Option<String>> = match rows.first() {
        Some(row) => (0..=SETTINGS.len() + 1)
            .map(|i| row.try_get::<_, Option<String>>(i).ok().flatten())
            .collect(),
        None => Vec::new(),
    };
    supported(got.get(SETTINGS.len()).cloned().flatten().as_deref())?;
    mismatch(&got, limits, client_check, lane)
        .or_else(|| {
            jit_mismatch(
                got.get(SETTINGS.len() + 1).cloned().flatten().as_deref(),
                lane,
            )
        })
        .map_or(Ok(()), |m| Err(DbError::Limits(m)))
}

/// The refusal when the server does not apply [`JIT`].
fn jit_mismatch(seen: Option<&str>, lane: &str) -> Option<String> {
    (seen != Some(JIT)).then(|| {
        format!(
            "the {lane} lane asked for jit = {JIT} and the server applies {}: a pooler that does not \
             forward startup options leaves it unset (with PgBouncer, set it in connect_query)",
            seen.unwrap_or("nothing")
        )
    })
}

/// `ZN-S328` unless `server_version_num` is [`MIN_SERVER_VERSION`] or later.
fn supported(version: Option<&str>) -> Result<(), DbError> {
    match version.and_then(|v| v.trim().parse::<u32>().ok()) {
        Some(v) if v >= MIN_SERVER_VERSION => Ok(()),
        Some(v) => Err(DbError::OldServer(v.to_string())),
        None => Err(DbError::OldServer(
            version.map_or_else(|| "unknown".to_owned(), str::to_owned),
        )),
    }
}

/// The first setting the server reports differently from what the lane asked for.
fn mismatch(
    got: &[Option<String>],
    limits: &Limits,
    client_check: bool,
    lane: &str,
) -> Option<String> {
    let want = limits.settings(client_check);
    SETTINGS
        .iter()
        .zip(want)
        .enumerate()
        .find_map(|(i, (name, want))| {
            let seen = got.get(i).cloned().flatten();
            (seen.as_deref() != Some(want.to_string().as_str())).then(|| {
            format!(
                "the {lane} lane asked for {name} = {want} ms and the server applies {}: a pooler \
                 that does not forward startup options leaves the lane unbounded (with PgBouncer, \
                 set them in connect_query)",
                seen.map_or_else(|| "nothing".to_owned(), |s| format!("{s} ms"))
            )
        })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn code<T>(r: Result<T, DbError>) -> Option<&'static str> {
        r.err().map(|e| e.code())
    }

    fn refused(c: &DbConfig, says: &str) {
        match c.check() {
            Err(e) => {
                assert_eq!(e.code(), "ZN-S326");
                assert!(e.to_string().contains(says), "{e}");
            }
            Ok(()) => panic!("accepted {c:?}"),
        }
    }

    #[test]
    fn the_defaults_are_the_table_of_decisions_8() {
        let secs = Duration::from_secs;
        let row = |l: Limits| {
            (
                l.statement,
                l.lock,
                l.idle_in_transaction,
                l.transaction,
                l.client_check,
            )
        };
        assert_eq!(
            row(Limits::POINT),
            (secs(2), secs(1), secs(15), None, secs(1))
        );
        assert_eq!(
            row(Limits::RANGE),
            (secs(8), secs(1), secs(15), None, secs(1))
        );
        assert_eq!(
            row(Limits::WRITE),
            (secs(5), secs(2), secs(15), Some(secs(12)), secs(1))
        );
        assert_eq!(
            row(Limits::JOB),
            (secs(30), secs(5), secs(60), Some(secs(295)), secs(1))
        );
        assert_eq!(
            row(Limits::INSTALL),
            (secs(600), secs(5), secs(60), None, secs(5))
        );
        assert_eq!(
            row(Limits::CONTROL),
            (secs(5), secs(2), secs(30), Some(secs(10)), secs(1))
        );
        assert_eq!(
            row(Limits::ADMIN),
            (secs(600), secs(3), secs(60), None, secs(5))
        );
        let r = DbConfig::requests("host=h");
        assert_eq!((r.readers, r.writers, r.scanners), (2, 4, 4));
        assert_eq!(
            r.waits,
            Waits {
                connection: secs(1),
                per_tenant: 3
            }
        );
        let j = DbConfig::jobs("host=h", 2);
        assert_eq!(
            (j.readers, j.writers, j.scanners, j.write),
            (1, 2, 0, Limits::JOB)
        );
        assert_eq!(
            j.waits,
            Waits {
                connection: secs(30),
                per_tenant: 1
            }
        );
        let i = DbConfig::install("host=h");
        assert_eq!((i.readers, i.writers, i.scanners), (1, 2, 0));
        assert_eq!(
            (i.point, i.range, i.write),
            (Limits::INSTALL, Limits::INSTALL, Limits::INSTALL)
        );
        assert_eq!(
            i.waits,
            Waits {
                connection: secs(60),
                per_tenant: 1
            }
        );
        // 2 readers + 4 scanners + 4 writers + the job pool's 1 + 2: 13 per process.
        let total = r.readers + r.scanners + r.writers + j.readers + j.writers;
        assert_eq!(total, 13);
        for c in [&r, &j, &i] {
            assert_eq!(c.check(), Ok(()), "{c:?}");
        }
        assert_eq!(r.check_requests(secs(10)), Ok(()));
        assert_eq!(j.check_jobs(secs(300)), Ok(()));
    }

    #[test]
    fn limits_become_startup_options_in_whole_milliseconds() {
        assert_eq!(
            Limits::WRITE.options(),
            "-c statement_timeout=5000 -c lock_timeout=2000 \
             -c idle_in_transaction_session_timeout=15000 -c transaction_timeout=12000 \
             -c client_connection_check_interval=1000 -c jit=off"
        );
        // Off is sent as 0, never left to a role default; without a client check, 0 too.
        assert!(
            Limits::POINT
                .options()
                .contains("-c transaction_timeout=0 ")
        );
        assert!(
            Limits::POINT
                .options_with(false)
                .ends_with("client_connection_check_interval=0 -c jit=off")
        );
        // Rounded up, so a bound is never 0.
        assert_eq!(millis(Duration::from_micros(1)), 1);
        assert_eq!(millis(ms(1)), 1);
        assert_eq!(millis(Duration::from_micros(1500)), 2);
        assert_eq!(millis(Duration::ZERO), 0);
    }

    #[test]
    fn every_bound_is_between_one_millisecond_and_the_postgres_maximum() {
        let with = |statement| Limits {
            statement,
            ..Limits::WRITE
        };
        assert_eq!(with(ms(1)).check("write"), Ok(()));
        assert_eq!(with(MAX_BOUND).check("write"), Ok(()));
        assert_eq!(
            code(with(Duration::from_micros(999)).check("write")),
            Some("ZN-S326")
        );
        assert_eq!(
            code(with(MAX_BOUND + ms(1)).check("write")),
            Some("ZN-S326")
        );
        let zero_tx = Limits {
            transaction: Some(Duration::ZERO),
            ..Limits::WRITE
        };
        let e = zero_tx.check("write").err().map(|e| e.to_string());
        assert!(e.is_some_and(|e| e.contains("transaction_timeout is below 1 ms")));
        for zero in [
            Limits {
                lock: Duration::ZERO,
                ..Limits::WRITE
            },
            Limits {
                idle_in_transaction: Duration::ZERO,
                ..Limits::WRITE
            },
            Limits {
                client_check: Duration::ZERO,
                ..Limits::WRITE
            },
        ] {
            assert_eq!(code(zero.check("w")), Some("ZN-S326"), "{zero:?}");
        }
    }

    #[test]
    fn check_refuses_each_contradiction() {
        let base = DbConfig::requests("host=h");
        let with = |f: &dyn Fn(&mut DbConfig)| {
            let mut c = base.clone();
            f(&mut c);
            c
        };
        refused(&with(&|c| c.readers = 0), "0 readers");
        refused(&with(&|c| c.writers = 0), "0 writers");
        refused(&with(&|c| c.scanners = MAX_LANE + 1), "257 scanners");
        assert_eq!(with(&|c| c.writers = MAX_LANE).check(), Ok(()));
        refused(
            &with(&|c| c.point.statement = Duration::ZERO),
            "point lane's statement_timeout is below 1 ms",
        );
        refused(
            &with(&|c| c.range.transaction = Some(ms(5))),
            "the range lane has a transaction_timeout",
        );
        refused(
            &with(&|c| c.point.transaction = Some(ms(5))),
            "the point lane has a transaction_timeout",
        );
        refused(
            &with(&|c| c.range.statement = ms(1999)),
            "below the point lane's",
        );
        assert_eq!(
            with(&|c| c.range.statement = ms(2000)).check(),
            Ok(()),
            "equal to the point bound is fine"
        );
        refused(
            &with(&|c| c.waits.connection = Duration::ZERO),
            "connection wait is below 1 ms",
        );
        assert_eq!(with(&|c| c.waits.connection = ms(1)).check(), Ok(()));
        refused(&with(&|c| c.waits.per_tenant = 0), "share of 0");
        refused(
            &with(&|c| c.waits.per_tenant = 4),
            "share of 4 for 4 writers",
        );
        // A lane of one: its share is the whole lane.
        let single = with(&|c| {
            c.writers = 1;
            c.scanners = 1;
            c.waits.per_tenant = 1;
        });
        assert_eq!(single.check(), Ok(()));
        let mut two = single.clone();
        two.scanners = 2;
        assert_eq!(
            two.check(),
            Ok(()),
            "1 of 2 scanners, the whole of 1 writer"
        );
        two.waits.per_tenant = 2;
        refused(&two, "share of 2 for 2 scanners");
        // No scanners: only the writers bound the share.
        assert_eq!(with(&|c| c.scanners = 0).check(), Ok(()));
        refused(&DbConfig::jobs("host=h", 0), "0 writers");
        assert_eq!(DbConfig::jobs("host=h", 1).waits.per_tenant, 1);
        assert_eq!(DbConfig::jobs("host=h", 1).check(), Ok(()));
        // The answer budget: one value is the least, the default is the query model's.
        refused(&with(&|c| c.answer_cells = 0), "answer_cells of 0");
        refused(&with(&|c| c.lock_cap = 0), "lock_cap of 0");
        refused(
            &with(&|c| c.lock_cap = MAX_LOCK_CAP + 1),
            "lock_cap of 1000001",
        );
        assert_eq!(with(&|c| c.lock_cap = MAX_LOCK_CAP).check(), Ok(()));
        assert_eq!(with(&|c| c.lock_cap = 1).check(), Ok(()));
        assert_eq!(with(&|c| c.answer_cells = 1).check(), Ok(()));
        assert_eq!(
            DbConfig::install("host=h").answer_cells,
            crate::query::MAX_ANSWER_CELLS
        );
        assert_eq!(
            [
                Waits::share(0),
                Waits::share(1),
                Waits::share(2),
                Waits::share(9)
            ],
            [1, 1, 1, 8]
        );
    }

    #[test]
    fn request_bounds_end_before_the_deadline_and_the_backstop_after_it() {
        let deadline = Duration::from_secs(10);
        // Without the aggregate share, whose wait adds to the range bound (its own test below).
        let with = |f: &dyn Fn(&mut DbConfig)| {
            let mut c = DbConfig::requests("host=h");
            c.aggregates = AggregateSetting::Off;
            f(&mut c);
            c
        };
        let says = |c: &DbConfig, d: Duration| c.check_requests(d).err().map(|e| e.to_string());
        // Each statement bound at the deadline is refused, one millisecond under it is fine.
        let range = |n| with(&|c| c.range.statement = ms(n));
        assert!(
            says(&range(10_000), deadline)
                .is_some_and(|e| e.contains("range lane's statement_timeout"))
        );
        assert_eq!(range(9_999).check_requests(deadline), Ok(()));
        let write = |n| with(&|c| c.write.statement = ms(n));
        assert!(says(&write(10_000), deadline).is_some_and(|e| e.contains("write lane's")));
        assert_eq!(write(9_999).check_requests(deadline), Ok(()));
        let point = |n| {
            with(&|c| {
                c.point.statement = ms(n);
                c.range.statement = ms(n);
            })
        };
        assert!(says(&point(10_000), deadline).is_some_and(|e| e.contains("point lane's")));
        // The writers' transaction backstop: at the deadline is fine, below it is refused.
        let tx = |t: Option<Duration>| with(&|c| c.write.transaction = t);
        assert_eq!(tx(Some(ms(12_000))).check_requests(ms(12_000)), Ok(()));
        assert!(
            says(&tx(Some(ms(11_999))), ms(12_000))
                .is_some_and(|e| e.contains("end live requests"))
        );
        assert_eq!(tx(None).check_requests(deadline), Ok(()));
        // The context-free rules apply too.
        assert_eq!(
            code(with(&|c| c.readers = 0).check_requests(deadline)),
            Some("ZN-S326")
        );
    }

    #[test]
    fn a_job_transaction_ends_before_its_lease() {
        let jobs = DbConfig::jobs("host=h", 2);
        let lease = Duration::from_secs(300);
        assert_eq!(jobs.check_jobs(lease), Ok(()));
        assert_eq!(jobs.check_jobs(Duration::from_secs(296)), Ok(()));
        assert_eq!(
            code(jobs.check_jobs(Duration::from_secs(295))),
            Some("ZN-S326")
        );
        let mut off = jobs.clone();
        off.write.transaction = None;
        let e = off.check_jobs(lease).err().map(|e| e.to_string());
        assert!(e.is_some_and(|e| e.contains("(off) must be set")));
        let mut none = jobs;
        none.writers = 0;
        assert_eq!(code(none.check_jobs(lease)), Some("ZN-S326"));
    }

    #[test]
    fn an_opening_rides_in_the_begin_text() {
        let t = TenantId(7);
        assert_eq!(Opening::default().begin(t), Ok(render::begin(t)));
        let long = Opening {
            statement: Some(Duration::from_secs(290)),
            lock: Some(ms(5000)),
            ..Opening::default()
        };
        assert_eq!(
            long.begin(t).ok().as_deref(),
            Some(
                "BEGIN; SELECT set_config('zn.tenant_id', '7', true), pg_current_xact_id(), \
                 set_config('statement_timeout', '290000', true), \
                 set_config('lock_timeout', '5000', true)"
            )
        );
        // A read-only opening carries the same bounds and no transaction id.
        assert_eq!(
            long.begin_read(t).ok().as_deref(),
            Some(
                "BEGIN; SELECT set_config('zn.tenant_id', '7', true), \
                 set_config('statement_timeout', '290000', true), \
                 set_config('lock_timeout', '5000', true)"
            )
        );
        assert_eq!(Opening::default().begin_read(t), Ok(render::begin_read(t)));
        // A transaction that checks no record takes its id at its first write: the same bounds and
        // no transaction id in its opening, on both forms.
        let lazy = Opening {
            id: TxId::OnWrite,
            ..long
        };
        assert_eq!(lazy.begin(t), long.begin_read(t));
        assert_eq!(lazy.begin_read(t), long.begin_read(t));
        // Never 0, which would switch the bound off.
        let zero = Opening {
            statement: Some(Duration::ZERO),
            lock: None,
            ..Opening::default()
        };
        assert!(
            zero.begin(t)
                .is_ok_and(|s| s.ends_with("set_config('statement_timeout', '1', true)"))
        );
        let too_long = Opening {
            statement: None,
            lock: Some(MAX_BOUND + ms(1)),
            ..Opening::default()
        };
        assert_eq!(code(too_long.begin(t)), Some("ZN-S326"));
    }

    #[test]
    fn a_setting_the_server_does_not_apply_is_named() {
        let applied: Vec<Option<String>> = ["5000", "2000", "15000", "12000", "1000"]
            .into_iter()
            .map(|s| Some(s.to_owned()))
            .collect();
        assert_eq!(mismatch(&applied, &Limits::WRITE, true, "write"), None);
        let mut dropped = applied.clone();
        dropped[0] = Some("0".to_owned());
        let m = mismatch(&dropped, &Limits::WRITE, true, "write");
        assert!(
            m.as_deref().is_some_and(|m| m
                .contains("write lane asked for statement_timeout = 5000 ms")
                && m.contains("applies 0 ms")
                && m.contains("connect_query")),
            "{m:?}"
        );
        // Without a client check the server reports 0 for it.
        let mut no_check = applied.clone();
        no_check[4] = Some("0".to_owned());
        assert_eq!(mismatch(&no_check, &Limits::WRITE, false, "write"), None);
        assert!(mismatch(&no_check, &Limits::WRITE, true, "write").is_some());
        let m = mismatch(&[], &Limits::WRITE, true, "write");
        assert!(m.is_some_and(|m| m.contains("applies nothing")));
    }

    #[test]
    fn startup_refusals_of_the_lane_options_are_named() {
        let check = startup_refusal(
            "22023",
            "invalid value for parameter \"client_connection_check_interval\": 1000",
        );
        assert_eq!(
            check,
            Some(DbError::Limits(CLIENT_CHECK_REFUSED.to_owned()))
        );
        let old = startup_refusal(
            "42704",
            "unrecognized configuration parameter \"transaction_timeout\"",
        );
        assert_eq!(old.as_ref().map(DbError::code), Some("ZN-S328"));
        assert!(old.is_some_and(|e| e.to_string().contains("16 or older")));
        assert_eq!(
            startup_refusal("42704", "unrecognized configuration parameter \"x\""),
            None
        );
        assert_eq!(
            startup_refusal("28P01", "password authentication failed"),
            None
        );
    }

    #[test]
    fn a_server_older_than_18_is_refused() {
        assert_eq!(supported(Some("180000")), Ok(()));
        assert_eq!(supported(Some("180007")), Ok(()));
        assert_eq!(supported(Some("190000")), Ok(()));
        let old = supported(Some("179999")).err();
        assert_eq!(old.as_ref().map(DbError::code), Some("ZN-S328"));
        assert!(
            old.is_some_and(|e| e.to_string().contains("179999")),
            "names the version"
        );
        for bad in [None, Some(""), Some("18.1")] {
            assert_eq!(
                supported(bad).err().map(|e| e.code()),
                Some("ZN-S328"),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn answer_bytes_and_memory_are_checked_at_their_limits() {
        let base = DbConfig::requests("host=h");
        let with = |f: &dyn Fn(&mut DbConfig)| {
            let mut c = base.clone();
            f(&mut c);
            c
        };
        // Answer bytes and memory: at each limit, and one past it.
        refused(
            &with(&|c| c.answer_bytes = MIN_ANSWER_BYTES - 1),
            "answer_bytes of 65535",
        );
        refused(
            &with(&|c| c.answer_bytes = ANSWER_BYTES_LIMIT + 1),
            "answer_bytes of 1073741825",
        );
        let at = |bytes: u64, mem: u64| {
            with(&|c| {
                c.answer_bytes = bytes;
                c.answer_memory = mem;
            })
        };
        assert_eq!(at(MIN_ANSWER_BYTES, 6 * MIN_ANSWER_BYTES).check(), Ok(()));
        refused(
            &at(MIN_ANSWER_BYTES, 6 * MIN_ANSWER_BYTES - 1),
            "answer_memory of 393215: at least 393216",
        );
        assert_eq!(at(ANSWER_BYTES_LIMIT, ANSWER_MEMORY_LIMIT).check(), Ok(()));
        refused(
            &at(MIN_ANSWER_BYTES, ANSWER_MEMORY_LIMIT + 1),
            "and at most 274877906944",
        );
        for c in [
            DbConfig::requests("h"),
            DbConfig::jobs("h", 1),
            DbConfig::install("h"),
        ] {
            assert_eq!(
                (c.answer_bytes, c.answer_memory),
                (MAX_ANSWER_BYTES, ANSWER_MEMORY)
            );
        }
    }

    #[test]
    fn a_connection_without_jit_off_is_refused() {
        assert_eq!(jit_mismatch(Some("off"), "writer"), None);
        for seen in [Some("on"), None] {
            let says = jit_mismatch(seen, "writer").unwrap_or_default();
            assert!(says.contains("jit = off"), "{says}");
            assert!(says.contains(seen.unwrap_or("nothing")), "{says}");
        }
    }

    // ── the aggregate share (#606) ──

    #[test]
    fn the_aggregate_share_fits_its_lane_and_the_request_deadline() {
        let share = |in_flight, per_tenant, wait| AggregateShare {
            in_flight,
            per_tenant,
            wait: ms(wait),
        };
        let set = |s| AggregateSetting::Share(s);
        let with = |f: &dyn Fn(&mut DbConfig)| {
            let mut c = DbConfig::requests("host=h");
            f(&mut c);
            c
        };
        // The request pool shares by its lane, whatever size it is given; the job and install
        // pools do not share.
        let requests = DbConfig::requests("host=h");
        assert_eq!(requests.aggregates, AggregateSetting::Lane);
        assert_eq!(requests.aggregate_share(), Some(share(2, 1, 1_000)));
        let lane = |scanners, readers| {
            with(&|c| {
                c.scanners = scanners;
                c.readers = readers;
            })
        };
        assert_eq!(lane(1, 2).aggregate_share(), Some(share(1, 1, 1_000)));
        assert_eq!(lane(1, 2).check(), Ok(()));
        assert_eq!(lane(0, 6).aggregate_share(), Some(share(3, 1, 1_000)));
        assert_eq!(lane(0, 1).check(), Ok(()));
        assert_eq!(DbConfig::jobs("host=h", 2).aggregate_share(), None);
        assert_eq!(DbConfig::install("host=h").aggregate_share(), None);
        // A set share: at the lane, then one past it; the scanners, or the readers without them.
        assert_eq!(
            with(&|c| c.aggregates = set(share(4, 4, 0))).check(),
            Ok(())
        );
        refused(
            &with(&|c| c.aggregates = set(share(5, 1, 0))),
            "in_flight of 5: 1 to the 4",
        );
        let readers = |n| {
            with(&|c| {
                c.scanners = 0;
                c.aggregates = set(share(n, 1, 0));
            })
        };
        assert_eq!(readers(2).check(), Ok(()));
        refused(&readers(3), "in_flight of 3: 1 to the 2");
        refused(
            &with(&|c| c.aggregates = set(share(2, 1, 5_001))),
            "at most 5000 ms",
        );
        assert_eq!(
            with(&|c| c.aggregates = AggregateSetting::Off).check(),
            Ok(())
        );
        // The wait and the range bound below the deadline: 1 s + 8 s under 10 s; at it, refused.
        let deadline = Duration::from_secs(10);
        assert_eq!(requests.check_requests(deadline), Ok(()));
        let at = |wait, range| {
            with(&|c| {
                c.aggregates = set(share(2, 1, wait));
                c.range.statement = ms(range);
            })
        };
        assert_eq!(at(1_999, 8_000).check_requests(deadline), Ok(()));
        let over = at(2_000, 8_000).check_requests(deadline);
        assert_eq!(code(over.clone()), Some("ZN-S326"));
        assert!(
            over.err()
                .is_some_and(|e| e.to_string().contains("aggregate wait (2000 ms)")),
        );
        assert_eq!(at(0, 9_999).check_requests(deadline), Ok(()));
        assert_eq!(code(at(1, 9_999).check_requests(deadline)), Some("ZN-S326"));
        // The default share counts too; without a share the range bound alone does.
        assert_eq!(
            code(with(&|c| c.range.statement = ms(9_000)).check_requests(deadline)),
            Some("ZN-S326")
        );
        let off = with(&|c| {
            c.aggregates = AggregateSetting::Off;
            c.range.statement = ms(9_999);
        });
        assert_eq!(off.check_requests(deadline), Ok(()));
    }
}
