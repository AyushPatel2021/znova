//! The database handle: a small set of connections, tenant-scoped reads and write transactions.
//!
//! Three lanes of connection, all opened at [`Db::connect`] and reopened when the server closes them
//! (`docs/decisions.md` section 8, "Lanes"), each with its own server-side [`Limits`]:
//!
//! - **Point readers** are shared. Concurrent point reads (a record by id, a form with its lines)
//!   pipeline on them, which is safe because every read is one statement that sets the tenant
//!   transaction-locally ([`crate::render::scoped_select`]): the setting ends with the statement's
//!   own implicit transaction and cannot reach the next one. They are never cancelled (a cancel hits
//!   whatever the backend runs at that moment, maybe another request's read); `statement_timeout`
//!   bounds them, and their statements are primary-key probes.
//! - **Range scanners** are leased to one read at a time: searches, lists, counts, groups. A range
//!   read dropped before it ends (a request past its deadline) closes its connection, the backend
//!   notices within `client_connection_check_interval` and stops, and the slot reopens in the
//!   background. With no scanners, range reads share the readers.
//! - **Writers** are leased to one transaction at a time ([`Db::begin`]). The transaction sets the
//!   tenant with `set_config(.., true)`, so it ends at `COMMIT` or `ROLLBACK`. A transaction dropped
//!   without either closes its connection (the server rolls back) instead of returning it.
//!
//! A lease (writer or scanner) waits at most [`Waits::connection`] (`ZN-S327`), and one tenant holds
//! at most [`Waits::per_tenant`] connections of a lane. A reader found closed is reopened by one
//! caller at a time; after a failed reopen the lane backs off ([`lane`]).
//!
//! Nothing here ever sets the tenant at session level; [`Db::check_no_session_tenant`] proves it on
//! the live connections. Every connection runs with `TimeZone=UTC`, over TLS verified for the host
//! unless the database is on this machine (`crate::tls`: `sslmode`, `sslrootcert`).

mod lane;
mod limits;
mod memory;
mod prepared;
mod read;
mod redact;
mod tx;

use std::future::Future;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio_postgres::{Client, Config, Connection, NoTls};

pub use lane::{BACKOFF_FIRST, BACKOFF_MAX, Lane, LaneStat, LaneStats, jitter};
pub use limits::{
    ADMIN_LOCK, ADMIN_STATEMENT, CLIENT_CHECK, CONNECTION_WAIT, CONTROL_IDLE, CONTROL_LOCK,
    CONTROL_STATEMENT, CONTROL_TRANSACTION, INSTALL_CONNECTION_WAIT, INSTALL_LOCK,
    INSTALL_STATEMENT, JOB_CONNECTION_WAIT, JOB_IDLE, JOB_LOCK, JOB_STATEMENT, JOB_TRANSACTION,
    LOCK_CAP, LONG_IDLE, Limits, MAX_BOUND, MAX_LANE, MAX_LOCK_CAP, MIN_SERVER_VERSION, Opening,
    POINT_STATEMENT, RANGE_STATEMENT, READ_LOCK, SLOW_CLIENT_CHECK, TxId, WRITE_IDLE, WRITE_LOCK,
    WRITE_STATEMENT, WRITE_TRANSACTION, Waits,
};
pub use memory::{
    ANSWER_BYTES_LIMIT, ANSWER_MEMORY, ANSWER_MEMORY_LIMIT, ANSWER_WAIT, AnswerStats, CELL, FACTOR,
    Held, MAX_ANSWER_BYTES, MIN_ANSWER_BYTES, PERMIT, charge,
};
pub use prepared::CAPACITY as PREPARED_PER_READER;
pub use read::{
    Counted, Deferred, Fit, Groups, Joined, Memory, NestedRow, NestedRows, ReadRow, ReadRows,
};
pub(crate) use tx::in_insert_order;
pub use tx::{CommitWatch, Tx};

// Appended: statements sent together (C4a).
mod wave;
pub(crate) use wave::together;
pub use wave::{
    Answer, Answers, End, Fixed, Item, MAX_WAVE_ITEMS, Outcome, Wave, WaveError, WaveStats,
};

// Appended: reads under one byte budget (RT-5).
mod bounded;
pub use bounded::{Cost, ReadBudget};

// Appended: a savepoint around a write run's locking read (docs/decisions.md 2.3 "Writes in runs").
mod savepoint;
pub use savepoint::SAVEPOINTS;

// Appended: the file a `file` column names (docs/decisions.md 7.8).
pub use read::FileMeta;

// Appended: the audit records committed, by kind (docs/decisions.md 7.7 "Metrics").
pub use wave::AuditWriteStats;

// Appended: the write statements a writer connection prepares (docs/decisions.md 2.3 *Prepared lease*).
mod generic;

// Appended: the aggregate share (docs/decisions.md 8 "Aggregate share", #606).
mod aggregate;
pub use aggregate::{
    AGGREGATE_WAIT, AggregateSetting, AggregateShare, AggregateStats, MAX_AGGREGATE_WAIT,
};
use aggregate::{AggregateSlot, Aggregates};

// Appended: delete jobs refused for a dead queue job (docs/decisions.md 2.2, #833 step 5b).
pub use wave::CascadeStats;

use crate::decode::Cell;
use crate::error::DbError;
use crate::meter;
use crate::param::{texts, typed};
use crate::query::{
    Aggregate, GroupedRead, MAX_ANSWER_CELLS, Read, Select, Statement, TenantId, Value, Whole as _,
};
use crate::render;
use crate::tls::{self, Tls};
use lane::{Backoff, Census, Counters, Gate, Pooled, Reopen, Reserved};
pub(crate) use limits::Bounded;
use memory::AnswerBudget;
use prepared::{Reader, Shape, is_point};
use read::Sink;

/// One result row, values in select-list order; `None` is SQL NULL.
pub type Row = Vec<Option<Value>>;

/// How to reach the database, how many connections each lane keeps and their limits ([`DbConfig::check`]
/// says which combinations are refused). `Debug` hides the password.
#[derive(Clone, PartialEq, Eq)]
pub struct DbConfig {
    /// A libpq-style connection string: `host=... port=... user=... dbname=...` or a `postgresql://` URL,
    /// with `sslmode` (`verify-full`, or `disable` on a loopback host) and `sslrootcert` (a CA
    /// file, or `system`); see `docs/decisions.md` "Database TLS".
    pub url: String,
    /// Shared connections for point reads (at least one).
    pub readers: usize,
    /// Connections leased to write transactions (at least one); also the most transactions open at
    /// once.
    pub writers: usize,
    /// Leased connections for range reads (searches, lists, counts, groups); 0 = they share the
    /// readers.
    pub scanners: usize,
    /// The shared readers' bounds.
    pub point: Limits,
    /// The scanners' bounds.
    pub range: Limits,
    /// The writers' bounds.
    pub write: Limits,
    /// How long and how fairly a lease of a writer or scanner waits.
    pub waits: Waits,
    /// Most values one [`Read`] answer may hold ([`Read::cells`]): `Db::read` and `Tx::read` refuse
    /// a read above it before sending it (`ZN-S332`). A protection setting for one answer's size,
    /// never a cap on data: callers cut their pages to it ([`Db::answer_cells`]) and continue them
    /// with a cursor. [`MAX_ANSWER_CELLS`] by default (the server's `ZN_ANSWER_CELLS`).
    pub answer_cells: u64,
    /// Most rows one [`crate::query::Lock`] of a wave may lock: its `cap` is at most this, or the
    /// wave is refused before sending (`ZN-S334`). A protection setting, never a cap on data: a
    /// caller with more rows hands the work to a job that walks them in keyset pages. [`LOCK_CAP`]
    /// by default (the server's `ZN_LOCK_CAP`). A delete's walk locks its rows first only up to
    /// it (`render::lock_reach`); a walk reaching more is read unlocked (#741), its
    /// caller locking page by page what it reads before it deletes (#997).
    pub lock_cap: u32,
    /// Most bytes one read answer keeps, as the JSON the server writes and as wire bytes
    /// ([`MAX_ANSWER_BYTES`] by default, the server's `ZN_ANSWER_BYTES`; `db/read/size.rs`): a
    /// page whose rows pass it ends before the row that would, and continues
    /// with a cursor; a first row over it alone keeps fewer related rows and defers its largest
    /// values. A protection setting for one answer's size, never a cap on data.
    pub answer_bytes: u64,
    /// Answer memory every read of the pool shares ([`ANSWER_MEMORY`] by default, the server's
    /// `ZN_ANSWER_MEMORY`), a tenant at most half (`db/memory.rs`): a read that cannot get its first
    /// permit within [`ANSWER_WAIT`] is refused with nothing sent (`ZN-S335`).
    pub answer_memory: u64,
    /// The `application_name` of every connection, over the URL's own; `None` keeps the URL's, else
    /// `znova`. A server sets [`crate::control::SERVER_APPLICATION`], so a start that migrates sees
    /// other instances (docs/decisions.md section 5 "Migrations run outside server startup").
    pub application_name: Option<&'static str>,
    /// The aggregate share (`db/aggregate.rs`; docs/decisions.md 8 "Aggregate share"): how many
    /// aggregate reads (a group, an exact count) run at once and how many one tenant holds, each
    /// waiting at most its wait for a slot before anything is sent (`ZN-S337`). The request pool
    /// has one ([`AggregateSetting::Lane`] by default, the server's `ZN_AGGREGATE_*` as
    /// [`AggregateSetting::Share`]); the job and install pools are [`AggregateSetting::Off`] and
    /// admit every read. [`DbConfig::aggregate_share`] resolves it.
    pub aggregates: AggregateSetting,
}

impl DbConfig {
    /// The request pool ([`DbConfig::requests`]).
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self::requests(url)
    }
}

impl std::fmt::Debug for DbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbConfig")
            .field("url", &redact::redact_password(&self.url))
            .field("readers", &self.readers)
            .field("writers", &self.writers)
            .field("scanners", &self.scanners)
            .field("point", &self.point)
            .field("range", &self.range)
            .field("write", &self.write)
            .field("waits", &self.waits)
            .field("answer_cells", &self.answer_cells)
            .field("lock_cap", &self.lock_cap)
            .field("answer_bytes", &self.answer_bytes)
            .field("answer_memory", &self.answer_memory)
            .field("application_name", &self.application_name)
            .field("aggregates", &self.aggregates)
            .finish()
    }
}

/// A cheap-to-clone handle to the connection set.
#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
}

struct Inner {
    readers: Vec<Slot>,
    next: AtomicUsize,
    /// How readers are opened, and what the point lane counted.
    point: Opener,
    point_counters: Counters,
    /// The scanners; `None` when range reads share the readers.
    range: Option<Arc<Leased>>,
    write: Arc<Leased>,
    /// [`DbConfig::answer_cells`].
    answer_cells: u64,
    /// [`DbConfig::answer_bytes`] and the answer memory.
    answers: Arc<AnswerBudget>,
    /// [`DbConfig::aggregates`]: `None` admits every aggregate read.
    aggregates: Option<Aggregates>,
}

/// One shared reader and the single reopen in flight for it.
struct Slot {
    reader: Mutex<Arc<Reader>>,
    reopen: Reopen,
}

/// How a lane opens connections: its limits as startup options, checked once per connection, and
/// the backoff after a failed open.
pub(crate) struct Opener {
    bounded: Bounded,
    backoff: Mutex<Backoff>,
}

impl Opener {
    fn new(base: &Endpoint, limits: Limits, lane: Lane) -> Self {
        Self {
            bounded: Bounded::new(base, limits, lane.name()),
            backoff: Mutex::new(Backoff::default()),
        }
    }

    /// Opens one connection, unless the last open failed and the lane still waits (`ZN-S320` at
    /// once); a failure starts or lengthens the wait (once for opens that fail together).
    async fn open(&self) -> Result<Owned, DbError> {
        let started = Instant::now();
        lock(&self.backoff).ready(started)?;
        match self.bounded.open().await {
            Ok(c) => {
                lock(&self.backoff).succeeded();
                Ok(c)
            }
            Err(e) => {
                lock(&self.backoff).failed(started, Instant::now());
                Err(e)
            }
        }
    }
}

/// A leased lane (writers, scanners): its gate, its connections and how it opens more.
pub(crate) struct Leased {
    lane: Lane,
    gate: Arc<Gate>,
    /// Connections that exist or are being opened, at most the lane size.
    census: Arc<Census>,
    /// Idle connections. A lease takes a permit first, so it finds one here, opens one, or waits
    /// for one being opened.
    idle: Mutex<Vec<Pooled>>,
    opener: Opener,
    /// [`DbConfig::answer_cells`], for [`Tx::read`].
    answer_cells: u64,
    /// [`DbConfig::lock_cap`], for a wave's locks and a delete walk's lock.
    lock_cap: u32,
    /// The pool's answer budget, for [`Tx::read`]; `None` (a lane built apart from a pool): no byte
    /// budget and no answer memory.
    answers: Option<Arc<AnswerBudget>>,
    /// What the waves on this lane sent and how they ended ([`Db::waves`]).
    waves: wave::Counters,
}

impl Leased {
    fn new(base: &Endpoint, lane: Lane, size: usize, limits: Limits, waits: Waits) -> Self {
        Self {
            answer_cells: MAX_ANSWER_CELLS,
            lock_cap: LOCK_CAP,
            answers: None,
            waves: wave::Counters::default(),
            lane,
            gate: Arc::new(Gate::new(lane, size, waits.per_tenant, waits.connection)),
            census: Arc::new(Census::new(size)),
            idle: Mutex::new(Vec::with_capacity(size)),
            opener: Opener::new(base, limits, lane),
        }
    }

    /// An idle connection the server has not closed, if there is one.
    pub(crate) fn take_idle(&self) -> Option<Pooled> {
        let mut idle = lock(&self.idle);
        while let Some(c) = idle.pop() {
            if !c.is_closed() {
                return Some(c);
            }
        }
        None
    }

    /// Opens a connection into a reserved place; `reopen` counts it as opened after the start.
    async fn open_into(&self, place: Reserved, reopen: bool) -> Result<Pooled, DbError> {
        let c = self.opener.open().await?;
        if reopen {
            self.gate.counters.reopened();
        }
        Ok(place.fill(c))
    }

    /// A connection for a lease that holds a permit: an idle one, a new one while the lane has
    /// room, or else the next one that comes back or finishes opening (a refill in flight), within
    /// the connect bound. The lane never holds more connections than its size.
    ///
    /// # Errors
    /// `ZN-S320` when none can be opened or none comes back in time.
    pub(crate) async fn connection(&self) -> Result<Pooled, DbError> {
        let deadline = tokio::time::Instant::now() + self.opener.bounded.connect_bound();
        loop {
            let freed = self.census.freed.notified();
            let mut freed = std::pin::pin!(freed);
            freed.as_mut().enable();
            if let Some(c) = self.take_idle() {
                return Ok(c);
            }
            if let Some(place) = self.census.reserve() {
                // The open shares the deadline, so waiting and opening together stay within the
                // connect bound; a place whose open is cut short is given back.
                return tokio::time::timeout_at(deadline, self.open_into(place, true))
                    .await
                    .unwrap_or_else(|_| {
                        Err(DbError::Connect(
                            "a connection of the lane did not open within the connect bound"
                                .to_owned(),
                        ))
                    });
            }
            if tokio::time::timeout_at(deadline, freed).await.is_err() {
                return Err(DbError::Connect(
                    "no connection of the lane came back or finished opening in time".to_owned(),
                ));
            }
        }
    }

    /// Returns connections to the idle list, closing any beyond the lane size and any the server
    /// already closed, and wakes a lease waiting for one.
    pub(crate) fn give_back(&self, clients: impl IntoIterator<Item = Pooled>) {
        {
            let mut idle = lock(&self.idle);
            for c in clients {
                if idle.len() < self.gate.size() && !c.is_closed() {
                    idle.push(c);
                }
            }
        }
        self.census.freed.notify_waiters();
    }

    /// Opens a connection in the background to replace one closed under a dropped lease, so the
    /// next lease finds it ready; only while the lane has room (connections open, opening and idle
    /// together never pass its size), so a storm of dropped leases opens at most the lane size at
    /// once. Nothing happens outside a runtime (the pool is going away).
    pub(crate) fn refill(self: &Arc<Self>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(place) = self.census.reserve() else {
            return;
        };
        let lane = self.clone();
        runtime.spawn(async move {
            if let Ok(c) = lane.open_into(place, true).await {
                lane.give_back([c]);
            }
        });
    }

    /// Counts the statement and lock timeouts in `r` for the lane, and passes it on.
    pub(crate) fn seen<T>(&self, r: Result<T, DbError>) -> Result<T, DbError> {
        self.gate.counters.seen(self.lane, r)
    }

    fn stat(&self) -> LaneStat {
        self.gate
            .counters
            .snapshot(self.gate.size(), self.gate.in_use(), self.census.live())
    }

    /// Counts a scanner dropped in the middle of an answer ([`LaneStat::cut_drops`]).
    fn dropped(&self) {
        self.gate.counters.cut_dropped();
    }

    /// The lane's counters, for what a transaction reports of itself (a delete walk's redo).
    pub(crate) fn counters(&self) -> &Counters {
        &self.gate.counters
    }
}

/// A scanner leased for one range read. Dropped before [`Scan::done`] (the read was cancelled), it
/// closes its connection, which stops the backend within `client_connection_check_interval`, and
/// the lane reopens one in the background.
struct Scan<'a> {
    lane: &'a Arc<Leased>,
    client: Option<Pooled>,
}

impl Scan<'_> {
    fn done(mut self) {
        if let Some(c) = self.client.take() {
            self.lane.give_back([c]);
        }
    }
}

impl Drop for Scan<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.client.take() {
            drop(c);
            self.lane.refill();
        }
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // The guarded data is a plain list of handles; a panic while holding it leaves it valid.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs a future to completion on a fresh single-threaded runtime, for synchronous callers (the CLI,
/// test teardown). Must not be called from inside another runtime's thread.
///
/// # Errors
/// `ZN-S324` when the runtime cannot be created.
pub fn block_on<F: Future>(f: F) -> Result<F::Output, DbError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| DbError::Runtime(e.to_string()))?;
    Ok(rt.block_on(f))
}

/// The `connect_timeout` of a connection string that leaves it out.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A parsed connection string and how its connections are secured.
#[derive(Debug, Clone)]
pub(crate) struct Endpoint {
    pub(crate) config: Config,
    tls: Tls,
}

impl Endpoint {
    /// The same target with `extra` startup options after its own (later options win, so a
    /// connection string cannot loosen a lane's limits).
    pub(crate) fn with_options(&self, extra: &str) -> Self {
        let mut out = self.clone();
        let options = match self.config.get_options() {
            Some(o) if !o.is_empty() => format!("{o} {extra}"),
            _ => extra.to_owned(),
        };
        out.config.options(&options);
        out
    }
}

/// # Errors
/// `ZN-S320` for a string the driver cannot read, `ZN-S370`-`ZN-S374` for its TLS settings.
pub(crate) fn parse_config(url: &str) -> Result<Endpoint, DbError> {
    let (rest, asked) = tls::split(url)?;
    let mut config = Config::from_str(&rest).map_err(|e| DbError::Connect(e.to_string()))?;
    let options = match config.get_options() {
        Some(o) if !o.is_empty() => format!("{o} -c TimeZone=UTC"),
        _ => "-c TimeZone=UTC".to_owned(),
    };
    config.options(&options);
    if config.get_application_name().is_none() {
        config.application_name("znova");
    }
    if config.get_connect_timeout().is_none() {
        config.connect_timeout(DEFAULT_CONNECT_TIMEOUT);
    }
    let tls = tls::settle(&asked, &mut config)?;
    Ok(Endpoint { config, tls })
}

/// Opens one connection and drives it on the current runtime until the [`Owned`] is dropped (which
/// closes the socket at once), within [`connect_bound`]: the driver bounds only the socket connect
/// by `connect_timeout`, so a server that accepts the socket and then stalls the TLS handshake or
/// the sign-in would hang it forever. Without limits: everything but the test-only
/// `Admin::connect` opens through `limits::Bounded`, which sets and checks the lane's bounds.
///
/// # Errors
/// `ZN-S320` when the server cannot be reached, refuses, or does not finish within the bound.
pub(crate) async fn open_owned(endpoint: &Endpoint) -> Result<Owned, DbError> {
    started(endpoint)
        .await
        .map(|(client, driver)| Owned { client, driver })
}

async fn started(endpoint: &Endpoint) -> Result<(Client, tokio::task::AbortHandle), DbError> {
    let bound = connect_bound(&endpoint.config);
    tokio::time::timeout(bound, Box::pin(start(endpoint)))
        .await
        .unwrap_or_else(|_| {
            Err(DbError::Connect(format!(
                "timed out after {} s (connect_timeout for each host) before the server finished \
                 the TLS handshake (if any) and sign-in",
                bound.as_secs()
            )))
        })
}

/// A connection and the task that drives it. Dropping it ends the task, which closes the socket
/// even while a statement is in flight: the driver alone keeps the socket open until the server
/// has answered every request sent, so an abandoned statement would run to its end. The backend
/// notices the closed socket within `client_connection_check_interval` and stops.
pub(crate) struct Owned {
    client: Client,
    driver: tokio::task::AbortHandle,
}

impl std::ops::Deref for Owned {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.client
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

/// How long opening one connection may take: `connect_timeout` (10 s when left out) for each host
/// the driver may try in turn. A host whose name resolves to several addresses shares its bound.
pub(crate) fn connect_bound(config: &Config) -> Duration {
    let each = config
        .get_connect_timeout()
        .copied()
        .unwrap_or(DEFAULT_CONNECT_TIMEOUT);
    let hosts = config
        .get_hosts()
        .len()
        .max(config.get_hostaddrs().len())
        .max(1);
    each.saturating_mul(u32::try_from(hosts).unwrap_or(u32::MAX))
}

/// The socket connect and the startup exchange, without a bound. The driver's connect futures are
/// boxed: inline, they make every caller's future large.
async fn start(endpoint: &Endpoint) -> Result<(Client, tokio::task::AbortHandle), DbError> {
    let failed = |e: tokio_postgres::Error| {
        e.as_db_error()
            .and_then(|db| limits::startup_refusal(db.code().code(), db.message()))
            .unwrap_or_else(|| DbError::Connect(chain(&e)))
    };
    match &endpoint.tls {
        Tls::Off => {
            let (client, connection) = Box::pin(endpoint.config.connect(NoTls))
                .await
                .map_err(failed)?;
            Ok((client, drive(connection)))
        }
        Tls::On(connector) => {
            let (client, connection) = Box::pin(endpoint.config.connect(connector.clone()))
                .await
                .map_err(failed)?;
            Ok((client, drive(connection)))
        }
    }
}

/// Drives `connection` on the current runtime. It ends when the client is dropped (once nothing is
/// in flight), when the server closes it (the next use of the client reports that and the slot
/// reconnects), or when the returned handle aborts it.
fn drive<S, T>(connection: Connection<S, T>) -> tokio::task::AbortHandle
where
    Connection<S, T>: Future<Output = Result<(), tokio_postgres::Error>> + Send + 'static,
{
    tokio::spawn(async move {
        let _ = connection.await;
    })
    .abort_handle()
}

/// Runs a rendered statement and decodes every row.
pub(crate) async fn run(client: &Client, st: &Statement) -> Result<Vec<Row>, DbError> {
    let rows = run_raw(client, st).await?;
    rows.iter().map(decode_row).collect()
}

/// Runs a rendered statement and returns its rows undecoded.
pub(crate) async fn run_raw(
    client: &Client,
    st: &Statement,
) -> Result<Vec<tokio_postgres::Row>, DbError> {
    let texts = texts(&st.params);
    let refs = typed(&texts, &st.sql);
    meter::record(st);
    let _sent = meter::send(1);
    Ok(client.query_typed(&st.sql, &refs).await?)
}

/// Runs a rendered statement that returns no rows; returns the affected row count.
pub(crate) async fn execute(client: &Client, st: &Statement) -> Result<u64, DbError> {
    let texts = texts(&st.params);
    let refs = typed(&texts, &st.sql);
    meter::record(st);
    let _sent = meter::send(1);
    Ok(client.execute_typed(&st.sql, &refs).await?)
}

fn decode_row(r: &tokio_postgres::Row) -> Result<Row, DbError> {
    (0..r.len())
        .map(|i| {
            r.try_get::<_, Cell>(i)
                .map(|c| c.0)
                .map_err(|e| DbError::Decode(chain(&e)))
        })
        .collect()
}

/// An error and its sources, `outer: inner: ...`; the client's own message names only the column.
fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        out.push_str(": ");
        out.push_str(&s.to_string());
        source = s.source();
    }
    out
}

/// The connected role, whether it is a superuser or bypasses row-level security, and the role the
/// session logged in as (which differs when the connection switched roles, e.g.
/// `options=-c role=`). The pool's role, and the first role it is a member of (or is) through which
/// row-level security could be switched off: a superuser, a `BYPASSRLS` role, the database owner,
/// or the owner of a table or other relation outside the system schemas (an owner may
/// `ALTER TABLE ... NO FORCE ROW LEVEL SECURITY`), or of a schema outside them (its owner may drop
/// any table in it and, granting itself `CREATE` again, make one of its own under the same name;
/// review of #130). `MEMBER` counts every membership, with or without `INHERIT` or `SET`, since
/// `SET ROLE` at run time is enough. Review 2026-12-19b added three ways around row-level security
/// outside SQL: a `REPLICATION` role (the role's own flag is the sixth column; a member's counts in
/// the escalation, since it may `SET ROLE` to it and read every row through the logical decoding
/// functions, `pg_create_logical_replication_slot` and `pg_logical_slot_get_changes`, when
/// `wal_level` is `logical`), and the predefined roles that read raw server files or run programs
/// as the server's user. The seventh column is the first role among the role and its memberships
/// that may `CREATE` in any schema outside the system ones, or in the database (a new schema): an
/// object it creates in a schema a search path reads (the current one, or one named after the
/// owner, whose default path starts with `"$user"`) could shadow a function or operator the
/// statements call. The same two conditions as the across role's check (`across.rs`). Still one
/// statement.
pub(crate) const ROLE: &str = "SELECT current_user::text, r.rolsuper, r.rolbypassrls, session_user::text, \
     (SELECT min(m.rolname)::text FROM pg_roles AS m \
      WHERE pg_has_role(r.oid, m.oid, 'MEMBER') \
      AND (m.rolsuper OR m.rolbypassrls OR m.rolreplication \
       OR m.rolname IN ('pg_read_server_files', 'pg_write_server_files', 'pg_execute_server_program') \
       OR EXISTS (SELECT 1 FROM pg_database AS d WHERE d.datname = current_database() AND d.datdba = m.oid) \
       OR EXISTS (SELECT 1 FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace \
                  WHERE c.relowner = m.oid AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema') \
       OR EXISTS (SELECT 1 FROM pg_namespace AS n WHERE n.nspowner = m.oid \
                  AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'))), \
     r.rolreplication, \
     (SELECT min(m.rolname)::text FROM pg_roles AS m \
      WHERE pg_has_role(r.oid, m.oid, 'MEMBER') \
      AND (has_database_privilege(m.oid, current_database(), 'CREATE') \
       OR EXISTS (SELECT 1 FROM pg_namespace AS n \
                  WHERE n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' \
                  AND has_schema_privilege(m.oid, n.oid, 'CREATE')))) \
     FROM pg_roles AS r WHERE r.rolname = current_user";

/// Every time zone the server knows with its offset now in whole seconds: names of at most `$1` bytes,
/// at most `$2` rows.
const ZONES: &str = "SELECT z.name, EXTRACT(EPOCH FROM (to_timestamp($3::int8) AT TIME ZONE z.name) \
     - (to_timestamp($3::int8) AT TIME ZONE 'UTC'))::int4 FROM pg_timezone_names AS z \
     WHERE octet_length(z.name) <= $1::int4 LIMIT $2::int8";

/// The role a [`Db`] connects as ([`Db::role`]). Requests must run as a role that row-level security
/// applies to: neither a superuser nor `BYPASSRLS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolRole {
    pub name: String,
    pub superuser: bool,
    pub bypass_rls: bool,
    /// The login role (`session_user`); equal to `name` unless the connection switched roles.
    pub session: String,
    /// A role through which this one could escape row-level security, when there is one: a
    /// superuser, `BYPASSRLS` role, the database owner, a table owner or a schema owner that it is
    /// a member of (and could `SET ROLE` to at run time), or `name` itself when it owns the
    /// database, a table or a schema. Since review 2026-12-19b also a `REPLICATION` member and the
    /// predefined roles that read raw server files or run programs as the server's user.
    pub escalation: Option<String>,
    /// Whether the role itself has `REPLICATION` (review 2026-12-19b).
    pub replication: bool,
    /// The first role, itself or one it is a member of (or `PUBLIC`'s grant, read as itself), that
    /// may `CREATE` in any schema outside the system ones or in the database (review 2026-12-19b).
    pub schema_create: Option<String>,
    /// The first append-only table of the connection's role (`crate::append_only::listed`) that it,
    /// a role it is a member of, or `PUBLIC` may `UPDATE`, `DELETE`, `TRUNCATE` or `MAINTAIN`, or
    /// `INSERT` into when the table is read only (docs/decisions.md 7.1 "Append-only tables stay
    /// append-only").
    pub append_only: Option<String>,
    /// The first table under the tenant policy on which it, a role it is a member of, or `PUBLIC`
    /// holds `TRUNCATE` or `MAINTAIN`, which row-level security does not filter: it would remove
    /// every tenant's rows, or rewrite the shared table under a lock every tenant waits on
    /// (docs/decisions.md 7.1 "Append-only tables stay append-only").
    pub tenant_truncate: Option<String>,
    /// The first table (or view) outside the system schemas on which it, a role it is a member of,
    /// or `PUBLIC` holds `TRIGGER`: a trigger it attaches runs in every later statement on that
    /// table, also the owner's, with that statement's rights (docs/decisions.md 7.1 "No trigger
    /// right on any table").
    pub trigger: Option<String>,
    /// The first default privilege (as the statement that revokes it) giving it, a role it is a
    /// member of, or `PUBLIC` `TRIGGER`, `TRUNCATE` or `MAINTAIN` on tables a role creates later,
    /// or `UPDATE` or `DELETE` through a member role or `PUBLIC`: a table `zn migrate` or the
    /// install creates after the check would carry it (docs/decisions.md 7.1 "No trigger right on
    /// any table").
    pub default_grant: Option<String>,
}

/// The text of the tenant setting on a connection; empty or NULL when nothing is set.
const PROBE: &str = "SELECT current_setting('zn.tenant_id', true)";

async fn probe(client: &Client) -> Result<(), DbError> {
    let rows = run(
        client,
        &Statement {
            sql: PROBE.to_owned(),
            params: vec![],
        },
    )
    .await?;
    match rows.first().and_then(|r| r.first()) {
        Some(Some(Value::Text(v))) if !v.is_empty() => Err(DbError::SessionTenant(v.clone())),
        _ => Ok(()),
    }
}

impl Db {
    /// Checks the limits ([`DbConfig::check`]) and opens every connection of every lane, each
    /// reading its settings back once.
    ///
    /// # Errors
    /// `ZN-S326` when the limits contradict each other or a connection does not get them, `ZN-S320`
    /// when the connection string is invalid or a connection fails.
    pub async fn connect(config: &DbConfig) -> Result<Self, DbError> {
        config.check()?;
        let mut pg = parse_config(&config.url)?;
        if let Some(name) = config.application_name {
            pg.config.application_name(name);
        }
        let point = Opener::new(&pg, config.point, Lane::Point);
        let mut readers = Vec::with_capacity(config.readers);
        for _ in 0..config.readers {
            readers.push(Slot {
                reader: Mutex::new(Arc::new(Reader::new(point.open().await?))),
                reopen: Reopen::new(),
            });
        }
        let answers = Arc::new(AnswerBudget::new(
            config.answer_bytes,
            config.answer_memory,
        )?);
        let write = Arc::new(Leased {
            answer_cells: config.answer_cells,
            lock_cap: config.lock_cap,
            answers: Some(answers.clone()),
            ..Leased::new(&pg, Lane::Write, config.writers, config.write, config.waits)
        });
        let range = (config.scanners > 0).then(|| {
            Arc::new(Leased {
                answer_cells: config.answer_cells,
                ..Leased::new(
                    &pg,
                    Lane::Range,
                    config.scanners,
                    config.range,
                    config.waits,
                )
            })
        });
        for lane in std::iter::once(&write).chain(range.as_ref()) {
            let mut opened = Vec::with_capacity(lane.gate.size());
            while let Some(place) = lane.census.reserve() {
                opened.push(lane.open_into(place, false).await?);
            }
            lane.give_back(opened);
        }
        Ok(Self {
            inner: Arc::new(Inner {
                readers,
                next: AtomicUsize::new(0),
                point,
                point_counters: Counters::default(),
                range,
                write,
                answer_cells: config.answer_cells,
                answers,
                aggregates: config.aggregate_share().map(Aggregates::new).transpose()?,
            }),
        })
    }

    /// Reads rows for the select's tenant in one statement.
    ///
    /// # Errors
    /// Render errors (`ZN-S301`...), `ZN-S320` connection lost twice, `ZN-S321`, `ZN-S322`.
    pub async fn select(&self, q: &Select) -> Result<Vec<Row>, DbError> {
        let st = render::scoped_select(q)?;
        self.rows(&st, is_point(q)).await
    }

    /// Groups and measures for the aggregate's tenant in one statement.
    ///
    /// # Errors
    /// As [`Db::select`]; `ZN-S337` when the aggregate share gives no slot within its wait, with
    /// nothing sent.
    pub async fn aggregate(&self, q: &Aggregate) -> Result<Vec<Row>, DbError> {
        let st = render::scoped_aggregate(q)?;
        let _slot = self.admit(q.tenant, q.whole()).await?;
        self.rows(&st, Shape::Range(q.tenant)).await
    }

    /// How many write transactions may be open at once (the writer connections).
    #[must_use]
    pub fn writers(&self) -> usize {
        self.inner.write.gate.size()
    }

    /// Opens a write transaction for `tenant` on a leased connection, on the writers' own bounds;
    /// waits at most [`Waits::connection`] for a writer, and while the tenant holds its share.
    ///
    /// # Errors
    /// `ZN-S327` when no writer is free within the wait, `ZN-S320` when no connection can be
    /// opened, `ZN-S321` when `BEGIN` fails.
    pub async fn begin(&self, tenant: TenantId) -> Result<Tx, DbError> {
        self.begin_with(tenant, Opening::default()).await
    }

    /// Fails with `ZN-S325` when any idle connection carries a tenant setting outside a transaction.
    /// Connections leased to an open transaction are skipped.
    ///
    /// # Errors
    /// `ZN-S325`, or the error of a failed probe.
    pub async fn check_no_session_tenant(&self) -> Result<(), DbError> {
        // Idle writers are taken out while probed, so no transaction starts on one mid-probe.
        for lane in std::iter::once(&self.inner.write).chain(self.inner.range.as_ref()) {
            let idle: Vec<Pooled> = std::mem::take(&mut *lock(&lane.idle));
            let mut result = Ok(());
            for client in &idle {
                if result.is_ok() {
                    result = probe(client).await;
                }
            }
            lane.give_back(idle);
            result?;
        }
        for slot in &self.inner.readers {
            let reader = lock(&slot.reader).clone();
            probe(&reader.client).await?;
        }
        Ok(())
    }

    /// One round trip on the next reader, for readiness checks.
    ///
    /// # Errors
    /// `ZN-S320` connection lost twice, `ZN-S321`.
    pub async fn ping(&self) -> Result<(), DbError> {
        let st = Statement {
            sql: "SELECT true".to_owned(),
            params: vec![],
        };
        self.run_read(&st).await.map(drop)
    }

    /// The role the pool connects as, whether row-level security can apply to it, and the first
    /// table append-only for the application role it may change rows of ([`crate::append_only`]).
    ///
    /// # Errors
    /// `ZN-S320` connection lost twice, `ZN-S321`; `ZN-S322` when the answer has another shape.
    pub async fn role(&self) -> Result<PoolRole, DbError> {
        let st = Statement {
            sql: role_sql(1, 2, crate::append_only::Holder::App),
            params: vec![
                Some(Value::Json(crate::append_only::listed(
                    crate::append_only::Holder::App,
                ))),
                Some(Value::Text(crate::ddl::TENANT_POLICY.to_owned())),
            ],
        };
        let rows = self.run_read(&st).await?;
        pool_role(&rows)
    }

    /// Every IANA time zone the server's time-zone data knows (`pg_timezone_names`, which lists real
    /// zone names only, never abbreviations or POSIX rules) whose name is at most `max_name_bytes`
    /// long, with its offset from UTC in seconds at the instant `at` (seconds since the epoch; the
    /// caller's instant, never the server's `now()`, so a server clock a little behind cannot give
    /// the offsets of the instant before a change). One statement; it reads every zone file
    /// whatever it returns (about 40 ms for 1,198 names), so callers keep the answer.
    ///
    /// # Errors
    /// `ZN-S320` connection lost twice, `ZN-S321`; `ZN-S322` when the answer has another shape, or
    /// holds more than `max_rows` names: read with a limit one above, refused, never cut.
    pub async fn zone_table(
        &self,
        at: i64,
        max_rows: u32,
        max_name_bytes: u32,
    ) -> Result<Vec<(String, i32)>, DbError> {
        let st = Statement {
            sql: ZONES.to_owned(),
            params: vec![
                Some(Value::Int(i64::from(max_name_bytes))),
                Some(Value::Int(i64::from(max_rows) + 1)),
                Some(Value::Int(at)),
            ],
        };
        let rows = self.run_read(&st).await?;
        if rows.len() > usize::try_from(max_rows).unwrap_or(usize::MAX) {
            return Err(DbError::Decode(format!(
                "the server knows more than {max_rows} time zones"
            )));
        }
        rows.iter()
            .map(|row| match row.as_slice() {
                [Some(Value::Text(name)), Some(Value::Int(seconds))] => i32::try_from(*seconds)
                    .map(|s| (name.clone(), s))
                    .map_err(|_| DbError::Decode("a time zone offset out of range".to_owned())),
                _ => Err(DbError::Decode(
                    "a time zone row has another shape".to_owned(),
                )),
            })
            .collect()
    }

    /// Runs a framework read (readiness, the pool role, a time zone, the cross-tenant listings of
    /// [`crate::across`]) on the next reader and decodes every row.
    pub(crate) async fn run_read(&self, st: &Statement) -> Result<Vec<Row>, DbError> {
        self.on_reader(st, false)
            .await?
            .iter()
            .map(decode_row)
            .collect()
    }

    /// Runs a scoped read on its lane: a point read on the next reader, prepared; a range read on a
    /// leased scanner, or on the next reader, planned per call, when there are no scanners.
    async fn raw_read(
        &self,
        st: &Statement,
        shape: Shape,
    ) -> Result<Vec<tokio_postgres::Row>, DbError> {
        match (shape, &self.inner.range) {
            (Shape::Point, _) => self.on_reader(st, true).await,
            (Shape::Range(tenant), Some(lane)) => lane.seen(Box::pin(scan(lane, st, tenant)).await),
            (Shape::Range(_), None) => self.on_reader(st, false).await,
        }
    }

    /// Runs a read on the next reader, prepared when `prepare`; a read is idempotent, so a closed
    /// connection is reopened (with an empty statement cache) and the read retried once.
    async fn on_reader(
        &self,
        st: &Statement,
        prepare: bool,
    ) -> Result<Vec<tokio_postgres::Row>, DbError> {
        let i = self.inner.next.fetch_add(1, Ordering::Relaxed) % self.inner.readers.len();
        let slot = &self.inner.readers[i];
        let counters = &self.inner.point_counters;
        let _flying = counters.flying();
        let reader = lock(&slot.reader).clone();
        if !reader.client.is_closed() {
            match reader.run(st, prepare).await {
                Err(_) if reader.client.is_closed() => {}
                done => return counters.seen(Lane::Point, done),
            }
        }
        let fresh = self.reopen(slot, &reader).await?;
        counters.seen(Lane::Point, fresh.run(st, prepare).await)
    }

    /// The reader of `slot` reopened, once for every caller that found `seen` closed: the first
    /// opens (or fails fast in the backoff window), the others wait for it, at most the connect
    /// bound, and use its connection.
    async fn reopen(&self, slot: &Slot, seen: &Arc<Reader>) -> Result<Arc<Reader>, DbError> {
        let _one = slot
            .reopen
            .hold(self.inner.point.bounded.connect_bound())
            .await?;
        let current = lock(&slot.reader).clone();
        if !Arc::ptr_eq(&current, seen) && !current.client.is_closed() {
            return Ok(current);
        }
        let fresh = Arc::new(Reader::new(self.inner.point.open().await?));
        self.inner.point_counters.reopened();
        *lock(&slot.reader) = fresh.clone();
        Ok(fresh)
    }

    /// A screen's read in one statement and one snapshot: the page, its references under their read
    /// scopes, the nested rows and the capped count ([`Read`]).
    ///
    /// # Errors
    /// As [`Db::select`]; `ZN-S322` when the answer does not have the read's shape.
    ///
    /// The rows arrive one at a time within the answer budget (`db/read.rs`): the page ends early
    /// ([`ReadRows::cut`]) at [`DbConfig::answer_bytes`] or when answer memory runs short, a first
    /// row over the budget alone is fitted ([`Fit::Page`]), and the answer holds its memory until
    /// it is dropped. The first permit is taken before the statement is sent.
    ///
    /// # Errors
    /// As [`Db::select`]; `ZN-S322` when the answer does not have the read's shape; `ZN-S332` above
    /// the cell bound and `ZN-S335` when no answer memory comes, both with nothing sent.
    pub async fn read(&self, q: &Read) -> Result<ReadRows, DbError> {
        self.read_fit(q, Fit::Page).await
    }

    /// [`Db::read`] for a page of one related list: its first related row is kept even when it
    /// alone is over the budget ([`Fit::List`]).
    ///
    /// # Errors
    /// As [`Db::read`].
    pub async fn read_list(&self, q: &Read) -> Result<ReadRows, DbError> {
        self.read_fit(q, Fit::List).await
    }

    async fn read_fit(&self, q: &Read, fit: Fit) -> Result<ReadRows, DbError> {
        crate::budget::check(q, self.inner.answer_cells)?;
        let st = render::scoped_read(q)?;
        self.read_sent(q, fit, &mut Pick::one(&st)).await
    }

    /// [`Db::read_fit`] of an already rendered statement, picked by `pick` when it is sent; the
    /// rows are decoded as `q` reads them.
    async fn read_sent(
        &self,
        q: &Read,
        fit: Fit,
        pick: &mut Pick<'_>,
    ) -> Result<ReadRows, DbError> {
        let shape = is_point(&q.root);
        let _slot = self.admit(q.root.tenant, q.whole()).await?;
        let answers = &self.inner.answers;
        let held = answers.memory.first(q.root.tenant).await?;
        let decoder = read::Decoder::new(q, answers.bytes, fit);
        let mut sink = Sink::new(
            decoder,
            Some(held),
            self.grow_wait(shape),
            answers.memory.tenant_bytes(),
        );
        let cut = self.stream_read(pick, shape, &mut sink).await?;
        let (decoder, memory) = sink.finish();
        decoder.finish(cut, memory)
    }

    /// Groups and measures like [`Db::aggregate`], within the answer budget: the page ends early
    /// ([`Groups::cut`]) at [`DbConfig::answer_bytes`] or when answer memory runs short (the first
    /// group is always kept), and the answer holds its memory until it is dropped.
    ///
    /// # Errors
    /// As [`Db::aggregate`]; `ZN-S335` when no answer memory comes, with nothing sent.
    pub async fn groups(&self, q: &Aggregate) -> Result<Groups, DbError> {
        let st = render::scoped_aggregate(q)?;
        let shape = Shape::Range(q.tenant);
        let _slot = self.admit(q.tenant, q.whole()).await?;
        let answers = &self.inner.answers;
        let held = answers.memory.first(q.tenant).await?;
        let mut sink = Sink::new(
            read::Flat::new(answers.bytes),
            Some(held),
            self.grow_wait(shape),
            answers.memory.tenant_bytes(),
        );
        let cut = self
            .stream_read(&mut Pick::one(&st), shape, &mut sink)
            .await?;
        let (flat, memory) = sink.finish();
        Ok(flat.groups(cut, memory))
    }

    /// Most bytes one answer keeps on this pool ([`DbConfig::answer_bytes`]).
    #[must_use]
    pub fn answer_bytes(&self) -> u64 {
        self.inner.answers.bytes
    }

    /// The answer memory: permits in use, waiters, tenants and refusals (rule 20).
    #[must_use]
    pub fn answers(&self) -> AnswerStats {
        self.inner.answers.memory.stats()
    }

    /// How long a read on `shape` waits for more answer memory once rows arrive: a range read on a
    /// leased scanner [`ANSWER_WAIT`]; a read on a shared reader not at all.
    fn grow_wait(&self, shape: Shape) -> Duration {
        match (shape, &self.inner.range) {
            (Shape::Range(_), Some(_)) => self.inner.answers.memory.wait(),
            _ => Duration::ZERO,
        }
    }

    /// Runs a scoped read on its lane like [`Db::raw_read`] and feeds its rows to `sink` as they
    /// come; `true` when the page ended early. A range read cut short drops its scanner, which
    /// closes the connection so the backend stops sending the rest within its client check; a
    /// point read cut short leaves the rest to the shared reader's connection, which reads and
    /// discards it, so the reader stays usable. `pick` chooses the statement right before it is
    /// sent on a leased scanner; a shared reader always sends its closed one ([`Pick::closed`]).
    async fn stream_read<T: read::Take>(
        &self,
        pick: &mut Pick<'_>,
        shape: Shape,
        sink: &mut Sink<T>,
    ) -> Result<bool, DbError> {
        match (shape, &self.inner.range) {
            (Shape::Point, _) => self.stream_on_reader(pick.closed(), true, sink).await,
            (Shape::Range(tenant), Some(lane)) => {
                lane.seen(Box::pin(scan_stream(lane, pick, tenant, sink)).await)
            }
            (Shape::Range(_), None) => self.stream_on_reader(pick.closed(), false, sink).await,
        }
    }

    /// [`Db::on_reader`] for a streamed answer: a connection found closed when the statement is
    /// sent is reopened and the statement sent once more; rows already read are never read twice.
    async fn stream_on_reader<T: read::Take>(
        &self,
        st: &Statement,
        prepare: bool,
        sink: &mut Sink<T>,
    ) -> Result<bool, DbError> {
        let i = self.inner.next.fetch_add(1, Ordering::Relaxed) % self.inner.readers.len();
        let slot = &self.inner.readers[i];
        let counters = &self.inner.point_counters;
        let _flying = counters.flying();
        let mut reader = lock(&slot.reader).clone();
        if reader.client.is_closed() {
            reader = self.reopen(slot, &reader).await?;
        }
        let started = match reader.stream(st, prepare).await {
            Err(_) if reader.client.is_closed() => {
                let fresh = self.reopen(slot, &reader).await?;
                fresh.stream(st, prepare).await
            }
            started => started,
        };
        let (rows, _sent) = counters.seen(Lane::Point, started)?;
        // A failure on this side leaves the statement's rest to the shared reader's connection,
        // which reads and discards it like the rest of a cut page.
        counters.seen(
            Lane::Point,
            Box::pin(sink.read(rows)).await.map_err(DbError::from),
        )
    }

    /// Most values one [`Read`] answer may hold on this pool ([`DbConfig::answer_cells`]): callers
    /// cut their pages to it before sending.
    #[must_use]
    pub fn answer_cells(&self) -> u64 {
        self.inner.answer_cells
    }

    /// How many statements the reader connections keep prepared, summed (for tests and metrics).
    #[must_use]
    pub fn prepared(&self) -> usize {
        self.inner
            .readers
            .iter()
            .map(|slot| lock(&slot.reader).prepared())
            .sum()
    }

    /// Opens a write transaction for `tenant` like [`Db::begin`], with `opening`'s bounds for this
    /// transaction only, sent in the `BEGIN` text (no statement more).
    ///
    /// # Errors
    /// As [`Db::begin`]; `ZN-S326` for an opening bound above [`MAX_BOUND`].
    pub async fn begin_with(&self, tenant: TenantId, opening: Opening) -> Result<Tx, DbError> {
        tx::begin(self.inner.write.clone(), tenant, opening).await
    }

    /// Opens a read-only `REPEATABLE READ` transaction for `tenant` on a writer, like
    /// [`Db::begin_with`]: every statement in it reads one snapshot, taken at its `BEGIN` (the
    /// audit log's verification, docs/decisions.md 7.7). End it with [`Tx::rollback`].
    ///
    /// # Errors
    /// As [`Db::begin_with`].
    pub async fn snapshot(&self, tenant: TenantId, opening: Opening) -> Result<Tx, DbError> {
        tx::snapshot(self.inner.write.clone(), tenant, opening).await
    }

    /// Waits and in-flight counts per lane, for metrics (rule 20).
    #[must_use]
    pub fn lanes(&self) -> LaneStats {
        let point = &self.inner.point_counters;
        LaneStats {
            point: point.snapshot(
                self.inner.readers.len(),
                point.in_flight(),
                self.inner
                    .readers
                    .iter()
                    .filter(|slot| !lock(&slot.reader).client.is_closed())
                    .count(),
            ),
            range: self
                .inner
                .range
                .as_ref()
                .map_or_else(LaneStat::default, |lane| lane.stat()),
            write: self.inner.write.stat(),
        }
    }

    /// Runs a scoped read on its lane ([`Db::raw_read`]) and decodes every row.
    async fn rows(&self, st: &Statement, shape: Shape) -> Result<Vec<Row>, DbError> {
        self.raw_read(st, shape)
            .await?
            .iter()
            .map(decode_row)
            .collect()
    }

    /// A scoped range read of `tenant` ([`crate::principal`]: its answer carries uncapped lists,
    /// so it runs on the scanners under the tenant's share, never on a point reader), every row
    /// decoded.
    pub(crate) async fn range_rows(
        &self,
        st: &Statement,
        tenant: TenantId,
    ) -> Result<Vec<Row>, DbError> {
        self.rows(st, Shape::Range(tenant)).await
    }
}

/// A range read on a leased scanner, one statement per lease, never pipelined; a scanner the server
/// closed while idle is reopened and the read tried once more.
async fn scan(
    lane: &Arc<Leased>,
    st: &Statement,
    tenant: TenantId,
) -> Result<Vec<tokio_postgres::Row>, DbError> {
    let _share = lane.gate.acquire(tenant).await?;
    let mut held = Scan {
        lane,
        client: lane.take_idle(),
    };
    let mut retried = false;
    loop {
        let client = match held.client.take() {
            Some(c) => c,
            None => lane.connection().await?,
        };
        let client = held.client.insert(client);
        match run_raw(client, st).await {
            Err(_) if client.is_closed() && !retried => {
                held.client = None;
                retried = true;
            }
            done => {
                held.done();
                return done;
            }
        }
    }
}

/// A range read on a leased scanner like [`scan`], its rows fed to `sink` as they come. The
/// scanner goes back to the lane when the rows were read to the end or the statement itself
/// failed (the connection then has the statement behind it); a read cut short, or stopped on this
/// side (a row that does not decode, no memory for the first row), drops it instead: its socket
/// closes and the backend stops sending the rest. The statement is picked ([`Pick::statement`])
/// right before each send, after every wait.
async fn scan_stream<T: read::Take>(
    lane: &Arc<Leased>,
    pick: &mut Pick<'_>,
    tenant: TenantId,
    sink: &mut Sink<T>,
) -> Result<bool, DbError> {
    let _share = lane.gate.acquire(tenant).await?;
    let mut held = Scan {
        lane,
        client: lane.take_idle(),
    };
    let mut retried = false;
    loop {
        let client = match held.client.take() {
            Some(c) => c,
            None => lane.connection().await?,
        };
        let client = held.client.insert(client);
        match stream_raw(client, pick.statement()).await {
            Err(_) if client.is_closed() && !retried => {
                held.client = None;
                retried = true;
            }
            Err(e) => {
                held.done();
                return Err(e);
            }
            Ok((rows, _sent)) => {
                let read = sink.read(rows).await;
                if matches!(
                    read,
                    Ok(false)
                        | Err(read::Failed {
                            statement: true,
                            ..
                        })
                ) {
                    held.done();
                } else {
                    lane.dropped();
                }
                return read.map_err(DbError::from);
            }
        }
    }
}

/// Starts a rendered statement and returns its rows as they come, with the meter's mark of the
/// statement in flight.
pub(crate) async fn stream_raw(
    client: &Client,
    st: &Statement,
) -> Result<(tokio_postgres::RowStream, meter::Sent), DbError> {
    let texts = texts(&st.params);
    let refs = typed(&texts, &st.sql);
    meter::record(st);
    let sent = meter::send(1);
    let rows = client.query_typed_raw(&st.sql, refs).await?;
    Ok((rows, sent))
}

/// The [`PoolRole`] in the rows of [`role_sql`], read by a pool or by the control connection.
///
/// # Errors
/// `ZN-S322` when the answer has another shape.
pub(crate) fn pool_role(rows: &[Vec<Option<Value>>]) -> Result<PoolRole, DbError> {
    match rows.first().map(Vec::as_slice) {
        Some(
            [
                Some(Value::Text(name)),
                Some(Value::Bool(superuser)),
                Some(Value::Bool(bypass)),
                Some(Value::Text(session)),
                escalation,
                Some(Value::Bool(replication)),
                schema_create,
                append_only,
                tenant_truncate,
                trigger,
                default_grant,
            ],
        ) => Ok(PoolRole {
            name: name.clone(),
            superuser: *superuser,
            bypass_rls: *bypass,
            session: session.clone(),
            escalation: match escalation {
                Some(Value::Text(role)) => Some(role.clone()),
                _ => None,
            },
            replication: *replication,
            schema_create: match schema_create {
                Some(Value::Text(role)) => Some(role.clone()),
                _ => None,
            },
            append_only: match append_only {
                Some(Value::Text(table)) => Some(table.clone()),
                _ => None,
            },
            tenant_truncate: match tenant_truncate {
                Some(Value::Text(table)) => Some(table.clone()),
                _ => None,
            },
            trigger: match trigger {
                Some(Value::Text(table)) => Some(table.clone()),
                _ => None,
            },
            default_grant: match default_grant {
                Some(Value::Text(grant)) => Some(grant.clone()),
                _ => None,
            },
        }),
        _ => Err(DbError::Decode("the pool role has no row".to_owned())),
    }
}

/// [`ROLE`]'s columns, then the first append-only table the role may change rows of
/// ([`crate::append_only::writable`], the table names bound at `$list`), then the first table under
/// the tenant policy (its name bound at `$policy`) it may truncate ([`tenant_truncate`]), then the
/// first table it may attach a trigger to ([`TRIGGER`]), then the first default privilege that
/// would give it a refused right on a later object ([`default_grant`], judged for `holder`): the
/// role statement of a pool ([`Db::role`], [`Holder::App`](crate::append_only::Holder::App)) and of
/// the control connection ([`Holder::Control`](crate::append_only::Holder::Control)).
pub(crate) fn role_sql(list: usize, policy: usize, holder: crate::append_only::Holder) -> String {
    format!(
        "SELECT p.*, {}, {}, {TRIGGER}, {} FROM ({ROLE}) AS p",
        crate::append_only::writable(list),
        tenant_truncate(policy),
        default_grant(holder)
    )
}

/// The first table (by name) carrying the tenant policy (its name bound at `$param`,
/// [`crate::ddl::TENANT_POLICY`]) on which the connected role, or any role it is a member of in any
/// way, holds `TRUNCATE` or `MAINTAIN`; `has_table_privilege` counts `PUBLIC`'s grants. Row-level
/// security does not apply to either: `TRUNCATE` would remove every tenant's rows, and `MAINTAIN`
/// may rewrite the shared table (`VACUUM FULL`, `CLUSTER`) under an `ACCESS EXCLUSIVE` lock every
/// tenant waits on, which the application never needs. Defence in depth for `MAINTAIN`: the
/// `UPDATE` the role holds there may already `LOCK` the table in that mode (docs/decisions.md 7.1
/// "No trigger right on any table"). The tenant tables are found by the policy's name, as the
/// control role's tenant table check finds them. `NULL` when none.
fn tenant_truncate(param: usize) -> String {
    format!(
        "(SELECT min(c.oid::regclass::text) FROM pg_policy AS t \
         JOIN pg_class AS c ON c.oid = t.polrelid WHERE t.polname = ${param}::text \
         AND EXISTS (SELECT 1 FROM pg_roles AS m WHERE pg_has_role(current_user, m.oid, 'MEMBER') \
         AND has_table_privilege(m.oid, c.oid, 'TRUNCATE, MAINTAIN')))"
    )
}

/// The first table, partitioned table, partition, view or foreign table (by name) outside the `pg_`
/// schemas on which the connected role, or any role it is a member of in any way, holds `TRIGGER`;
/// `has_table_privilege` counts `PUBLIC`'s grants. A trigger runs in every later statement on its
/// table with that statement's rights, the owner's or the install executor's too, and its function
/// may live in the role's own `pg_temp` (docs/decisions.md 7.1 "No trigger right on any table").
/// `information_schema` is read too: its tables take a trigger like any other (checked live);
/// `pg_catalog` refuses one on a system catalog, and no role may create a `pg_` schema. The
/// memberships are read once (a materialized list of one or two rows), then each relation is
/// checked against them. `NULL` when none.
const TRIGGER: &str = "(WITH m AS MATERIALIZED (SELECT r.oid FROM pg_roles AS r \
     WHERE pg_has_role(current_user, r.oid, 'MEMBER')) \
     SELECT min(c.oid::regclass::text) FROM pg_class AS c \
     JOIN pg_namespace AS n ON n.oid = c.relnamespace \
     WHERE c.relkind IN ('r', 'p', 'v', 'f') AND n.nspname NOT LIKE 'pg\\_%' \
     AND EXISTS (SELECT 1 FROM m WHERE has_table_privilege(m.oid, c.oid, 'TRIGGER')))";

/// The first default privilege (by the statement that revokes it) whose grantee is the connected
/// role, a role it is a member of in any way, or `PUBLIC` (grantee `0`), in one schema or in every
/// one (`defaclnamespace` `0`), that `holder` must not get on objects made later. The table checks
/// above read the tables that exist; `zn migrate` and the install check the roles before they
/// create the module tables, so a default privilege would hand the role a right on a table the same
/// run creates and fills as the owner, a trigger it attaches in between firing in that run's
/// backfill (review of #130). The creator's own entry (grantee `defaclrole`, its rights on its own
/// objects) is left out: owning one already counts as an escalation. `NULL` when none.
///
/// - The application role: `TRIGGER`, `TRUNCATE` or `MAINTAIN` on tables, or `UPDATE` or `DELETE`
///   to a grantee other than the role itself (the migrations grant those on every tenant table and
///   revoke them from it on each append-only one, a revoke a grant to a member role or `PUBLIC`
///   would survive).
/// - The control role: any privilege on tables or sequences, since it only ever gets the
///   migrations' explicit grants (a default `SELECT` would land on every tenant table the install
///   creates, which `ZN-H520` refuses only at the next start), and `EXECUTE` on functions to the
///   role or a member role (a function's `REVOKE ALL ... FROM PUBLIC` and its new owner leave such
///   a grant in place; `PUBLIC`'s own `EXECUTE` is every function's default and is revoked per
///   function).
fn default_grant(holder: crate::append_only::Holder) -> String {
    let refused = match holder {
        crate::append_only::Holder::App => {
            "d.defaclobjtype = 'r' AND (a.privilege_type IN ('TRIGGER', 'TRUNCATE', 'MAINTAIN') \
             OR (a.privilege_type IN ('UPDATE', 'DELETE') \
             AND g.rolname IS DISTINCT FROM current_user::text))"
        }
        // The operator role, like the control role, gets only the migrations' explicit grants. No
        // role statement is built for the owner; were one, it would be judged as strictly.
        crate::append_only::Holder::Control
        | crate::append_only::Holder::Operator
        | crate::append_only::Holder::Owner => {
            "(d.defaclobjtype IN ('r', 'S') \
             OR (d.defaclobjtype = 'f' AND a.privilege_type = 'EXECUTE' AND a.grantee <> 0))"
        }
    };
    format!(
        "(WITH m AS MATERIALIZED (SELECT r.oid FROM pg_roles AS r \
         WHERE pg_has_role(current_user, r.oid, 'MEMBER') UNION ALL SELECT 0::oid) \
         SELECT min(format('ALTER DEFAULT PRIVILEGES FOR ROLE %I%s REVOKE %s ON %s FROM %s', \
         c.rolname, \
         CASE WHEN d.defaclnamespace = 0 THEN '' ELSE format(' IN SCHEMA %I', n.nspname) END, \
         a.privilege_type, \
         CASE d.defaclobjtype WHEN 'S' THEN 'SEQUENCES' WHEN 'f' THEN 'FUNCTIONS' \
         ELSE 'TABLES' END, \
         CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE quote_ident(g.rolname) END)) \
         FROM pg_default_acl AS d CROSS JOIN LATERAL aclexplode(d.defaclacl) AS a \
         JOIN pg_roles AS c ON c.oid = d.defaclrole \
         LEFT JOIN pg_namespace AS n ON n.oid = d.defaclnamespace \
         LEFT JOIN pg_roles AS g ON g.oid = a.grantee \
         WHERE a.grantee <> d.defaclrole AND a.grantee IN (SELECT oid FROM m) AND {refused})"
    )
}

// ── reads that trust a view until an instant (docs/decisions.md section 3 "A field made optional
// during a rolling deploy") ──

/// The statement a read sends: `first`, or `then`'s statement from `then`'s instant on. A leased
/// scanner asks [`Pick::statement`] right before each send; a shared reader asks [`Pick::closed`].
pub(crate) struct Pick<'a> {
    first: &'a Statement,
    then: Option<(Instant, &'a Statement)>,
    /// Whether the statement handed out last was `first`.
    first_sent: bool,
}

impl<'a> Pick<'a> {
    /// Always `st`.
    fn one(st: &'a Statement) -> Self {
        Self {
            first: st,
            then: None,
            first_sent: true,
        }
    }

    /// The statement to send now: `first` before `then`'s instant, the other one from it on.
    fn statement(&mut self) -> &'a Statement {
        match self.then {
            Some((at, other)) if Instant::now() >= at => {
                self.first_sent = false;
                other
            }
            _ => {
                self.first_sent = true;
                self.first
            }
        }
    }

    /// The statement a read off a leased scanner sends: `then`'s whenever there is one.
    fn closed(&mut self) -> &'a Statement {
        self.first_sent = self.then.is_none();
        self.then.map_or(self.first, |(_, other)| other)
    }
}

/// Until when a page may trust the relaxed-column view: `until` on this machine's clock, a cheap
/// pre-check made right before the send, and `until_db` on the database's, which the statement's
/// guard checks against its own start (`docs/decisions.md` section 3 "A field made optional during
/// a rolling deploy").
#[derive(Debug, Clone, Copy)]
pub struct Trust<'a> {
    pub until: Instant,
    /// RFC 3339, as [`crate::control::RelaxedPage::until`] gave it.
    pub until_db: &'a str,
}

/// Which statement a [`Db::read_trusting`] page sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// The trusted one, and its guard let it run.
    Trusted,
    /// The closed one: off a leased scanner, or past the pre-check's instant.
    Closed,
    /// The trusted one, refused by its guard (the database's clock had passed the trust), then the
    /// closed one: two statements.
    Refused,
}

impl Db {
    /// [`Db::read`] of `trusted` when it goes out on a leased scanner before `trust.until`, else of
    /// `closed`: the choice is made right before the statement is sent, after every wait (answer
    /// memory, the tenant's share of the scanners, a connection), and again before a resend on a
    /// reopened connection. A read off a leased scanner (a point read, or a pool without
    /// scanners) sends `closed`. The trusted statement carries `trust.until_db` into its guard
    /// ([`render::guarded_read`]): when the database starts it at or after that instant it raises
    /// [`crate::control::GUARD_STATE`] and `closed` is sent instead. One statement, two only then.
    ///
    /// The two reads differ only in their filters and keysets (a page over the same columns): the
    /// rows are decoded as `closed` reads them, and its shape picks the lane.
    ///
    /// # Errors
    /// As [`Db::read`].
    pub async fn read_trusting(
        &self,
        trusted: &Read,
        closed: &Read,
        trust: Trust<'_>,
    ) -> Result<(ReadRows, Sent), DbError> {
        crate::budget::check(closed, self.inner.answer_cells)?;
        let first = render::guarded_read(trusted, trust.until_db)?;
        let other = render::scoped_read(closed)?;
        let mut pick = Pick {
            first: &first,
            then: Some((trust.until, &other)),
            first_sent: false,
        };
        match self.read_sent(closed, Fit::Page, &mut pick).await {
            Ok(rows) if pick.first_sent => Ok((rows, Sent::Trusted)),
            Ok(rows) => Ok((rows, Sent::Closed)),
            Err(e) if pick.first_sent && e.sqlstate() == Some(crate::control::GUARD_STATE) => {
                let rows = self
                    .read_sent(closed, Fit::Page, &mut Pick::one(&other))
                    .await?;
                Ok((rows, Sent::Refused))
            }
            Err(e) => Err(e),
        }
    }
}

// ── Framework listings on the range lane (the audit log's pages, docs/decisions.md 7.7) ──

impl Db {
    /// A framework listing of `tenant` ([`crate::audit`]'s pages): `st` on the range lane (a leased
    /// scanner under the tenant's share, cancelled when dropped; the next reader unprepared without
    /// scanners), its rows held in answer memory like [`Db::read`]'s and counted as JSON by
    /// [`read::Listed`] (`envelope` bytes, then `per_row` and each value): the page ends at the row
    /// before the byte budget or before answer memory runs short, the first row always kept.
    ///
    /// # Errors
    /// `ZN-S335` when no answer memory comes for the first row (none sent when it is the first
    /// permit); the statement's own errors.
    pub(crate) async fn range_listed(
        &self,
        st: &Statement,
        tenant: TenantId,
        envelope: u64,
        per_row: u64,
    ) -> Result<read::Listing, DbError> {
        let shape = Shape::Range(tenant);
        let answers = &self.inner.answers;
        let held = answers.memory.first(tenant).await?;
        let mut sink = Sink::new(
            read::Listed::new(answers.bytes, envelope, per_row),
            Some(held),
            self.grow_wait(shape),
            answers.memory.tenant_bytes(),
        );
        let cut = self
            .stream_read(&mut Pick::one(st), shape, &mut sink)
            .await?;
        let (listed, memory) = sink.finish();
        Ok(listed.listing(cut, memory))
    }
}

// ── The aggregate share (docs/decisions.md 8 "Aggregate share", #606) ──

impl Db {
    /// A slot of the aggregate share for a `whole` statement of `tenant` (one that reads every row
    /// its filter matches, [`crate::query::Whole`]), taken before answer memory and
    /// the scanner and held until the read ends or is dropped; `None` for a page, and on a pool
    /// without a share.
    ///
    /// # Errors
    /// `ZN-S337` when no slot came within the share's wait; nothing was sent.
    pub(crate) async fn admit(
        &self,
        tenant: TenantId,
        whole: bool,
    ) -> Result<Option<AggregateSlot>, DbError> {
        match (&self.inner.aggregates, whole) {
            (Some(share), true) => share.admit(tenant).await.map(Some),
            _ => Ok(None),
        }
    }

    /// The aggregate share: slots in use, waiters, tenants and refusals (rule 20); `None` on a pool
    /// without one.
    #[must_use]
    pub fn aggregates(&self) -> Option<AggregateStats> {
        self.inner.aggregates.as_ref().map(Aggregates::stats)
    }
}

// ── The grouped records read (docs/decisions.md 4.2 part 3, #602) ──

pub use read::{GroupRow, GroupedRows};

impl Db {
    /// A page of groups with their counts, measures and first records ([`GroupedRead`]) in one
    /// statement and one snapshot, on the range lane under the tenant's share (an aggregate: it
    /// takes a slot of the aggregate share first, [`crate::query::Whole`]). The groups arrive one at
    /// a time within the answer budget: the page ends early ([`GroupedRows::cut`]) at a group the
    /// byte budget or answer memory has no room for, the first group always kept (with the records
    /// that fit), and the answer holds its memory until it is dropped.
    ///
    /// # Errors
    /// `ZN-S332` above the cell bound, `ZN-S337` when no aggregate slot comes and `ZN-S335` when no
    /// answer memory comes, all with nothing sent; render errors; the statement's own errors.
    pub async fn grouped(&self, q: &GroupedRead) -> Result<GroupedRows, DbError> {
        crate::budget::check_grouped(q, self.inner.answer_cells)?;
        let st = render::scoped_grouped_read(q)?;
        self.grouped_sent(q, &mut Pick::one(&st)).await
    }

    /// [`Db::grouped`] of `trusted` when it goes out on a leased scanner before `trust.until`, else
    /// of `closed`, as [`Db::read_trusting`] picks: the two differ only in which key columns may
    /// hold nulls (the record branches and the page's keyset), so the groups are decoded as `closed`
    /// reads them. One statement, two only when the trusted one's guard refuses it.
    ///
    /// # Errors
    /// As [`Db::grouped`].
    pub async fn grouped_trusting(
        &self,
        trusted: &GroupedRead,
        closed: &GroupedRead,
        trust: Trust<'_>,
    ) -> Result<(GroupedRows, Sent), DbError> {
        crate::budget::check_grouped(closed, self.inner.answer_cells)?;
        let first = render::guarded_grouped_read(trusted, trust.until_db)?;
        let other = render::scoped_grouped_read(closed)?;
        let mut pick = Pick {
            first: &first,
            then: Some((trust.until, &other)),
            first_sent: false,
        };
        match self.grouped_sent(closed, &mut pick).await {
            Ok(rows) if pick.first_sent => Ok((rows, Sent::Trusted)),
            Ok(rows) => Ok((rows, Sent::Closed)),
            Err(e) if pick.first_sent && e.sqlstate() == Some(crate::control::GUARD_STATE) => {
                let rows = self.grouped_sent(closed, &mut Pick::one(&other)).await?;
                Ok((rows, Sent::Refused))
            }
            Err(e) => Err(e),
        }
    }

    /// [`Db::grouped`] of an already rendered statement, picked by `pick` when it is sent.
    async fn grouped_sent(
        &self,
        q: &GroupedRead,
        pick: &mut Pick<'_>,
    ) -> Result<GroupedRows, DbError> {
        let tenant = q.groups.tenant;
        let shape = Shape::Range(tenant);
        let _slot = self.admit(tenant, q.whole()).await?;
        let answers = &self.inner.answers;
        let held = answers.memory.first(tenant).await?;
        let mut sink = Sink::new(
            read::Grouped::new(q, answers.bytes),
            Some(held),
            self.grow_wait(shape),
            answers.memory.tenant_bytes(),
        );
        let cut = self.stream_read(pick, shape, &mut sink).await?;
        let (grouped, memory) = sink.finish();
        Ok(grouped.finish(cut, memory))
    }
}

// ── The readable ones of listed ids of several tables (rule 17, #955) ──

impl Db {
    /// Of each table's listed ids, those whose rows pass its filter, with each row's number column
    /// ([`crate::query::Listed`]): one statement that sets the tenant itself, a point read on a
    /// reader (every branch picks its rows by id), whatever the tables and ids. Bounded by the
    /// pool's answer budget like a [`crate::query::Read`]: three values per listed id.
    ///
    /// # Errors
    /// `ZN-S332` above the answer budget and render errors (`ZN-S302` no table or a table without
    /// ids), with nothing sent; as [`Db::select`]; `ZN-S322` for an answer of another shape.
    pub async fn listed(
        &self,
        q: &crate::query::Listed,
    ) -> Result<Vec<crate::query::ListedRow>, DbError> {
        let asked = q.cells();
        if asked > self.inner.answer_cells {
            return Err(DbError::AnswerCells {
                asked,
                max: self.inner.answer_cells,
            });
        }
        let st = render::listed(q)?;
        let rows = self.rows(&st, Shape::Point).await?;
        render::listed_rows(&rows, q.tables.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_session_options() {
        let c = DbConfig::new("host=localhost");
        assert_eq!((c.readers, c.writers, c.scanners), (2, 4, 4));
        assert_eq!(c, DbConfig::requests("host=localhost"));
        let pg = parse_config("host=localhost user=a").ok().map(|e| e.config);
        let pg = pg.as_ref();
        assert_eq!(pg.and_then(Config::get_options), Some("-c TimeZone=UTC"));
        assert_eq!(pg.and_then(Config::get_application_name), Some("znova"));
        assert!(pg.and_then(Config::get_connect_timeout).is_some());
        let pg = parse_config("host=localhost options='-c work_mem=4MB' application_name=x")
            .ok()
            .map(|e| e.config);
        let pg = pg.as_ref();
        assert_eq!(
            pg.and_then(Config::get_options),
            Some("-c work_mem=4MB -c TimeZone=UTC")
        );
        assert_eq!(pg.and_then(Config::get_application_name), Some("x"));
        assert!(matches!(
            parse_config("host=localhost port=notaport"),
            Err(DbError::Connect(_))
        ));
    }

    #[test]
    fn connecting_is_bounded_by_connect_timeout_for_each_host() {
        let bound = |url: &str| parse_config(url).ok().map(|e| connect_bound(&e.config));
        let secs = Duration::from_secs;
        assert_eq!(bound("host=localhost"), Some(secs(10)));
        assert_eq!(bound("host=localhost connect_timeout=1"), Some(secs(1)));
        assert_eq!(
            bound("host=localhost,127.0.0.1 connect_timeout=3"),
            Some(secs(6))
        );
        assert_eq!(
            bound("hostaddr=127.0.0.1,::1 connect_timeout=2"),
            Some(secs(4))
        );
        assert_eq!(bound("user=a connect_timeout=2"), Some(secs(2)));
        let mut none = Config::new();
        none.host("localhost");
        assert_eq!(connect_bound(&none), secs(10), "left out");
    }

    #[test]
    fn debug_hides_the_password() {
        let mut c = DbConfig::new("host=h password=secret");
        c.writers = 0;
        let shown = format!("{c:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(
            shown.contains("password=***") && shown.contains("writers: 0"),
            "{shown}"
        );
    }

    #[test]
    fn a_pick_sends_the_first_statement_until_its_instant_and_the_closed_one_off_a_scanner() {
        let st = |sql: &str| Statement {
            sql: sql.to_owned(),
            params: vec![],
        };
        let (open, closed) = (st("open"), st("closed"));
        let ahead = Instant::now() + Duration::from_secs(60);
        let mut pick = Pick {
            first: &open,
            then: Some((ahead, &closed)),
            first_sent: false,
        };
        assert_eq!(pick.statement().sql, "open");
        assert!(pick.first_sent);
        assert_eq!(pick.closed().sql, "closed", "off a scanner");
        assert!(!pick.first_sent);
        pick.then = Some((Instant::now(), &closed));
        assert_eq!(pick.statement().sql, "closed", "the instant passed");
        assert!(!pick.first_sent);
        let mut one = Pick::one(&open);
        assert_eq!(one.statement().sql, "open");
        assert_eq!(one.closed().sql, "open");
        assert!(one.first_sent);
    }

    #[test]
    fn block_on_runs_a_future() {
        assert_eq!(block_on(async { 4 }), Ok(4));
    }

    #[test]
    fn poisoned_lock_still_yields() {
        let m = Arc::new(Mutex::new(1));
        let m2 = m.clone();
        let _ = std::thread::spawn(move || {
            let _g = m2.lock();
            panic!("poison");
        })
        .join();
        assert!(m.is_poisoned());
        assert_eq!(*lock(&m), 1);
    }
}
