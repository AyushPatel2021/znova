//! The database handle: a small set of connections, tenant-scoped reads and write transactions.
//!
//! Two kinds of connection, both opened at [`Db::connect`] and reopened when the server closes them:
//!
//! - **Readers** are shared. Concurrent reads pipeline on them, which is safe because every read is
//!   one statement that sets the tenant transaction-locally ([`crate::render::scoped_select`]): the
//!   setting ends with the statement's own implicit transaction and cannot reach the next one.
//! - **Writers** are leased to one transaction at a time ([`Db::begin`]). The transaction sets the
//!   tenant with `set_config(.., true)`, so it ends at `COMMIT` or `ROLLBACK`. A transaction dropped
//!   without either closes its connection (the server rolls back) instead of returning it.
//!
//! Nothing here ever sets the tenant at session level; [`Db::check_no_session_tenant`] proves it on
//! the live connections. Every connection runs with `TimeZone=UTC`, over TLS verified for the host
//! unless the database is on this machine (`crate::tls`: `sslmode`, `sslrootcert`).

mod prepared;
mod read;
mod redact;
mod tx;

use std::future::Future;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, Config, Connection, NoTls};

pub use prepared::CAPACITY as PREPARED_PER_READER;
pub use read::{Counted, Joined, NestedRow, NestedRows, ReadRow, ReadRows};
pub use tx::Tx;

use crate::decode::Cell;
use crate::error::DbError;
use crate::meter;
use crate::param::texts;
use crate::query::{Aggregate, Read, Select, Statement, TenantId, Value};
use crate::render;
use crate::tls::{self, Tls};
use prepared::{Reader, is_point};

/// One result row, values in select-list order; `None` is SQL NULL.
pub type Row = Vec<Option<Value>>;

/// How to reach the database and how many connections to keep. `Debug` hides the password.
#[derive(Clone, PartialEq, Eq)]
pub struct DbConfig {
    /// A libpq-style connection string: `host=... port=... user=... dbname=...` or a `postgresql://` URL,
    /// with `sslmode` (`verify-full`, or `disable` on a loopback host) and `sslrootcert` (a CA
    /// file, or `system`); see `docs/decisions.md` "Database TLS".
    pub url: String,
    /// Shared connections for reads (at least one is kept).
    pub readers: usize,
    /// Connections leased to write transactions (at least one is kept); also the most transactions
    /// open at once.
    pub writers: usize,
}

impl DbConfig {
    /// Two readers and four writers.
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            readers: 2,
            writers: 4,
        }
    }
}

impl std::fmt::Debug for DbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbConfig")
            .field("url", &redact::redact_password(&self.url))
            .field("readers", &self.readers)
            .field("writers", &self.writers)
            .finish()
    }
}

/// A cheap-to-clone handle to the connection set.
#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
}

struct Inner {
    config: Endpoint,
    readers: Vec<Mutex<Arc<Reader>>>,
    next: AtomicUsize,
    /// Idle writer connections. A lease takes a permit first, so it never waits on an empty list.
    idle: Mutex<Vec<Client>>,
    permits: Arc<Semaphore>,
    /// Most idle writers kept; extra connections are closed when returned.
    writers: usize,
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

/// Opens one connection and drives it on the current runtime until the client is dropped, within
/// [`connect_bound`]: the driver bounds only the socket connect by `connect_timeout`, so a server
/// that accepts the socket and then stalls the TLS handshake or the sign-in would hang it forever.
///
/// # Errors
/// `ZN-S320` when the server cannot be reached, refuses, or does not finish within the bound.
pub(crate) async fn open(endpoint: &Endpoint) -> Result<Client, DbError> {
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
async fn start(endpoint: &Endpoint) -> Result<Client, DbError> {
    let failed = |e: tokio_postgres::Error| DbError::Connect(chain(&e));
    match &endpoint.tls {
        Tls::Off => {
            let (client, connection) = Box::pin(endpoint.config.connect(NoTls))
                .await
                .map_err(failed)?;
            drive(connection);
            Ok(client)
        }
        Tls::On(connector) => {
            let (client, connection) = Box::pin(endpoint.config.connect(connector.clone()))
                .await
                .map_err(failed)?;
            drive(connection);
            Ok(client)
        }
    }
}

/// Drives `connection` on the current runtime. It ends when the client is dropped or the server
/// closes it; the next use of the client reports that and the slot reconnects.
fn drive<S, T>(connection: Connection<S, T>)
where
    Connection<S, T>: Future<Output = Result<(), tokio_postgres::Error>> + Send + 'static,
{
    tokio::spawn(async move {
        let _ = connection.await;
    });
}

/// Every parameter is declared `text`; the cast in the SQL gives it its type.
fn text_params(texts: &[Option<String>]) -> Vec<(&(dyn ToSql + Sync), Type)> {
    texts
        .iter()
        .map(|t| (t as &(dyn ToSql + Sync), Type::TEXT))
        .collect()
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
    let refs = text_params(&texts);
    let _sent = meter::send(1);
    Ok(client.query_typed(&st.sql, &refs).await?)
}

/// Runs a rendered statement that returns no rows; returns the affected row count.
pub(crate) async fn execute(client: &Client, st: &Statement) -> Result<u64, DbError> {
    let texts = texts(&st.params);
    let refs = text_params(&texts);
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
/// session logged in as (which differs when the connection switched roles, e.g. `options=-c role=`).
/// The pool's role, and the first role it is a member of (or is) through which row-level security
/// could be switched off: a superuser, a `BYPASSRLS` role, the database owner, or the owner of a table
/// or other relation outside the system schemas (an owner may `ALTER TABLE ... NO FORCE ROW LEVEL
/// SECURITY`). `MEMBER` counts every membership, with or without `INHERIT` or `SET`, since `SET ROLE`
/// at run time is enough.
const ROLE: &str = "SELECT current_user::text, r.rolsuper, r.rolbypassrls, session_user::text, \
     (SELECT min(m.rolname)::text FROM pg_roles AS m \
      WHERE pg_has_role(r.oid, m.oid, 'MEMBER') \
      AND (m.rolsuper OR m.rolbypassrls \
       OR EXISTS (SELECT 1 FROM pg_database AS d WHERE d.datname = current_database() AND d.datdba = m.oid) \
       OR EXISTS (SELECT 1 FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace \
                  WHERE c.relowner = m.oid AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'))) \
     FROM pg_roles AS r WHERE r.rolname = current_user";

/// The offset of one time zone now, in whole seconds.
const ZONE: &str = "SELECT EXTRACT(EPOCH FROM z.utc_offset)::int4 FROM pg_timezone_names AS z \
     WHERE z.name = $1";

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
    /// superuser, `BYPASSRLS` role, the database owner or a table owner that it is a member of (and
    /// could `SET ROLE` to at run time), or `name` itself when it owns the database or a table.
    pub escalation: Option<String>,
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
    /// Opens every connection of the set.
    ///
    /// # Errors
    /// `ZN-S320` when the connection string is invalid or a connection fails.
    pub async fn connect(config: &DbConfig) -> Result<Self, DbError> {
        let pg = parse_config(&config.url)?;
        let mut readers = Vec::with_capacity(config.readers.max(1));
        for _ in 0..config.readers.max(1) {
            readers.push(Mutex::new(Arc::new(Reader::new(open(&pg).await?))));
        }
        // Zero writers would make every `begin` wait forever.
        let writers = config.writers.max(1);
        let mut idle = Vec::with_capacity(writers);
        for _ in 0..writers {
            idle.push(open(&pg).await?);
        }
        Ok(Self {
            inner: Arc::new(Inner {
                config: pg,
                readers,
                next: AtomicUsize::new(0),
                idle: Mutex::new(idle),
                permits: Arc::new(Semaphore::new(writers)),
                writers,
            }),
        })
    }

    /// Reads rows for the select's tenant in one statement.
    ///
    /// # Errors
    /// Render errors (`ZN-S301`...), `ZN-S320` connection lost twice, `ZN-S321`, `ZN-S322`.
    pub async fn select(&self, q: &Select) -> Result<Vec<Row>, DbError> {
        let st = render::scoped_select(q)?;
        let rows = self.raw_read(&st, is_point(q)).await?;
        rows.iter().map(decode_row).collect()
    }

    /// Groups and measures for the aggregate's tenant in one statement.
    ///
    /// # Errors
    /// As [`Db::select`].
    pub async fn aggregate(&self, q: &Aggregate) -> Result<Vec<Row>, DbError> {
        self.run_read(&render::scoped_aggregate(q)?).await
    }

    /// How many write transactions may be open at once (the writer connections, at least one).
    #[must_use]
    pub fn writers(&self) -> usize {
        self.inner.writers
    }

    /// Opens a write transaction for `tenant` on a leased connection; waits while every writer is
    /// in use.
    ///
    /// # Errors
    /// `ZN-S320` when no connection can be opened, `ZN-S321` when `BEGIN` fails.
    pub async fn begin(&self, tenant: TenantId) -> Result<Tx, DbError> {
        tx::begin(self.inner.clone(), tenant).await
    }

    /// Fails with `ZN-S325` when any idle connection carries a tenant setting outside a transaction.
    /// Connections leased to an open transaction are skipped.
    ///
    /// # Errors
    /// `ZN-S325`, or the error of a failed probe.
    pub async fn check_no_session_tenant(&self) -> Result<(), DbError> {
        // Idle writers are taken out while probed, so no transaction starts on one mid-probe.
        let idle: Vec<Client> = std::mem::take(&mut *lock(&self.inner.idle));
        let mut result = Ok(());
        for client in &idle {
            if result.is_ok() {
                result = probe(client).await;
            }
        }
        self.inner.give_back(idle);
        result?;
        for slot in &self.inner.readers {
            let reader = lock(slot).clone();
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

    /// The role the pool connects as, and whether row-level security can apply to it.
    ///
    /// # Errors
    /// `ZN-S320` connection lost twice, `ZN-S321`; `ZN-S322` when the answer has another shape.
    pub async fn role(&self) -> Result<PoolRole, DbError> {
        let st = Statement {
            sql: ROLE.to_owned(),
            params: vec![],
        };
        let rows = self.run_read(&st).await?;
        match rows.first().map(Vec::as_slice) {
            Some(
                [
                    Some(Value::Text(name)),
                    Some(Value::Bool(superuser)),
                    Some(Value::Bool(bypass)),
                    Some(Value::Text(session)),
                    escalation,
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
            }),
            _ => Err(DbError::Decode("the pool role has no row".to_owned())),
        }
    }

    /// The current offset from UTC, in seconds, of the IANA time zone `name` as the server's time-zone
    /// data knows it (`pg_timezone_names`, which lists real zone names only, never abbreviations or
    /// POSIX rules); `None` for a name it does not know. Reads every zone file, so callers cache it.
    ///
    /// # Errors
    /// `ZN-S320` connection lost twice, `ZN-S321`; `ZN-S322` when the answer has another shape.
    pub async fn zone_offset(&self, name: &str) -> Result<Option<i32>, DbError> {
        let st = Statement {
            sql: ZONE.to_owned(),
            params: vec![Some(Value::Text(name.to_owned()))],
        };
        let rows = self.run_read(&st).await?;
        match rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Some(Value::Int(seconds))]) => i32::try_from(*seconds)
                .map(Some)
                .map_err(|_| DbError::Decode("a time zone offset out of range".to_owned())),
            Some(_) => Err(DbError::Decode(
                "a time zone offset has another shape".to_owned(),
            )),
        }
    }

    /// Runs a scoped read on the next reader and decodes every row.
    async fn run_read(&self, st: &Statement) -> Result<Vec<Row>, DbError> {
        self.raw_read(st, false)
            .await?
            .iter()
            .map(decode_row)
            .collect()
    }

    /// Runs a scoped read on the next reader, prepared when it is a `point` lookup; a read is
    /// idempotent, so a closed connection is reopened (with an empty statement cache) and the read
    /// retried once.
    async fn raw_read(
        &self,
        st: &Statement,
        point: bool,
    ) -> Result<Vec<tokio_postgres::Row>, DbError> {
        let i = self.inner.next.fetch_add(1, Ordering::Relaxed) % self.inner.readers.len();
        let slot = &self.inner.readers[i];
        let reader = lock(slot).clone();
        if !reader.client.is_closed() {
            match reader.run(st, point).await {
                Err(_) if reader.client.is_closed() => {}
                done => return done,
            }
        }
        let fresh = Arc::new(Reader::new(open(&self.inner.config).await?));
        *lock(slot) = fresh.clone();
        fresh.run(st, point).await
    }

    /// A screen's read in one statement and one snapshot: the page, its references under their read
    /// scopes, the nested rows and the capped count ([`Read`]).
    ///
    /// # Errors
    /// As [`Db::select`]; `ZN-S322` when the answer does not have the read's shape.
    pub async fn read(&self, q: &Read) -> Result<ReadRows, DbError> {
        crate::budget::check(q)?;
        let rows = self
            .raw_read(&render::scoped_read(q)?, is_point(&q.root))
            .await?;
        read::decode(q, &rows)
    }

    /// How many statements the reader connections keep prepared, summed (for tests and metrics).
    #[must_use]
    pub fn prepared(&self) -> usize {
        self.inner
            .readers
            .iter()
            .map(|slot| lock(slot).prepared())
            .sum()
    }
}

impl Inner {
    /// Returns writer connections to the idle list, closing any beyond `writers` (a lease that found
    /// the list empty while [`Db::check_no_session_tenant`] held it opened an extra one) and any the
    /// server already closed.
    fn give_back(&self, clients: impl IntoIterator<Item = Client>) {
        let mut idle = lock(&self.idle);
        for c in clients {
            if idle.len() < self.writers && !c.is_closed() {
                idle.push(c);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_session_options() {
        let c = DbConfig::new("host=localhost");
        assert_eq!((c.readers, c.writers), (2, 4));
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
