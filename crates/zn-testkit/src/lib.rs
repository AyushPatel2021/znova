//! Throwaway Postgres databases for tests: one template per setup script, one clone per test.
//! Dev-dependency only.
//!
//! ```text
//! #[test]
//! fn reads_its_own_rows() -> Result<(), Box<dyn std::error::Error>> {
//!     // One `block_on` around the whole test body: the `Db` connections live on its runtime.
//!     zn_sql::block_on(async {
//!         let t = zn_testkit::TestDb::new("sql", SETUP).await?;
//!         let rows = t.db().select(&query).await?;      // as `zn_app`: row-level security applies
//!         let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?; // setup only
//!         Ok::<(), Box<dyn std::error::Error>>(())
//!     })?                                               // dropping `t` drops the clone
//! }
//! ```
//!
//! Plain `#[test]` with [`zn_sql::block_on`] needs no tokio dependency. Never nest `block_on` or
//! call it once per statement: a `TestDb` must not outlive the runtime its connections were opened
//! on. `#[tokio::test]` works the same way in crates that already depend on tokio. The database is
//! dropped even when the test panics.
//!
//! # API
//!
//! - [`TestDb::new`]`(prefix, setup_sql)`: a fresh database `zn_t_<prefix>_<pid>_<n>` cloned from the
//!   template for `setup_sql`. `prefix` is `[a-z][a-z0-9_]*`, at most 24 bytes; use the crate name
//!   (`sql`, `schema`, `engine`).
//! - [`TestDb::db`]: a [`zn_sql::Db`] connected as the application role `zn_app` (no superuser, no
//!   `BYPASSRLS`), so row-level security filters exactly as in production.
//! - [`TestDb::app_url`]: the `zn_app` connection string, for a `Db` with another connection count.
//! - [`TestDb::owner_url`]: the owner connection string. In development and CI that role is a
//!   superuser, so it bypasses row-level security even with `FORCE`. Use it only to arrange data or
//!   schema through [`zn_sql::admin::Admin`] (zn-testkit enables zn-sql's `admin` feature).
//! - [`TestDb::name`]: the clone's database name.
//! - [`measure`]`(future)` and [`Budget::check`]: the statements, syncs and round trips a future sends
//!   to Postgres, for the round-trip budget tests (CLAUDE.md rule 17; zn-sql's `meter` feature, which
//!   only this crate enables).
//! - [`fairness::fairness`]`(flood, workers, ready, within, probe, probes)`: one tenant's probes
//!   while another floods the same resource, once the flood presses it, for the fair-share tests
//!   (rule 18). It times nothing: each probe asserts its own admission (decisions 12).
//!
//! # How it works
//!
//! - **Template per setup.** The template `zn_t_<prefix>_tpl_<hash>` is keyed by a stable hash of the
//!   setup script, so it is built once and reused across runs until the script changes. It is built
//!   under an advisory lock, so parallel tests and processes build it once; `setup_sql` runs as the
//!   owner, then `zn_app` is granted DML on every table and sequence (also on ones created later). A
//!   template is stamped when complete; an unstamped one (a build that crashed) is rebuilt.
//! - **Clone per test.** `CREATE DATABASE ... TEMPLATE ... STRATEGY WAL_LOG`, measured faster than a
//!   file copy for small databases.
//! - **Drop guard.** Dropping the `TestDb` runs `DROP DATABASE ... WITH (FORCE)` from a helper thread
//!   with its own runtime, so it works inside an async test.
//! - **Sweep.** The first `TestDb` of a process removes clones whose process is gone (a test killed
//!   before its drop ran), unfinished templates, and templates unused for three days. It never
//!   forces: a database another session is connected to is skipped. Only the drop guard forces, and
//!   only on its own clone.
//!
//! # Environment
//!
//! `ZN_TEST_PG_HOST` (default `127.0.0.1`), `ZN_TEST_PG_PORT` (`54318`), `ZN_TEST_PG_OWNER`
//! (`znova`), `ZN_TEST_PG_APP` (`zn_app`), matching `dev/compose.yaml` and CI.

mod budget;
pub mod fairness;
mod sweep;

use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use zn_sql::admin::{Admin, CopyStrategy};
use zn_sql::{Db, DbConfig, DbError, Ident};

pub use budget::{Budget, Counts, measure};

/// Advisory lock key that serialises template builds and sweeps across processes.
const LOCK_KEY: i64 = 0x7a6e_5f74_6573_746b;

/// Changes when the way a template is built changes, so old templates are not reused.
const BUILD_VERSION: &str = "zn-testkit/1";

/// Longest accepted prefix, so every derived name stays within 63 bytes.
const MAX_PREFIX: usize = 24;

/// A test-database failure.
#[derive(Debug)]
pub enum TestkitError {
    /// `ZN-T901`: the prefix is not `[a-z][a-z0-9_]*` of at most 24 bytes.
    InvalidPrefix(String),
    /// `ZN-T902`: the setup script failed while building the template.
    Setup(DbError),
    /// Any other database error, with its own code.
    Db(DbError),
}

impl fmt::Display for TestkitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPrefix(p) => write!(
                f,
                "ZN-T901: test database prefix {p:?} must be [a-z][a-z0-9_]*, at most {MAX_PREFIX} bytes"
            ),
            Self::Setup(e) => write!(f, "ZN-T902: the setup script failed: {e}"),
            Self::Db(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for TestkitError {}

impl From<DbError> for TestkitError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

/// Where the test server is and which roles to use.
#[derive(Debug, Clone)]
struct Server {
    host: String,
    port: String,
    owner: String,
    app: String,
}

impl Server {
    fn from_env() -> Self {
        let var = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_owned());
        Self {
            host: var("ZN_TEST_PG_HOST", "127.0.0.1"),
            port: var("ZN_TEST_PG_PORT", "54318"),
            owner: var("ZN_TEST_PG_OWNER", "znova"),
            app: var("ZN_TEST_PG_APP", "zn_app"),
        }
    }

    fn url(&self, user: &str, db: &str) -> String {
        format!(
            "host={} port={} user={user} dbname={db}",
            self.host, self.port
        )
    }

    /// The owner's connection to the always-present maintenance database.
    fn maintenance(&self) -> String {
        self.url(&self.owner, "postgres")
    }
}

/// A database for one test, dropped with the value.
pub struct TestDb {
    name: Ident,
    server: Server,
    owner_url: String,
    app_url: String,
    db: Db,
}

/// Templates known complete in this process, so later tests skip the lock.
fn ready() -> &'static Mutex<HashSet<String>> {
    static READY: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    READY.get_or_init(|| Mutex::new(HashSet::new()))
}

static NEXT: AtomicU64 = AtomicU64::new(0);

/// 64-bit FNV-1a: stable across Rust releases, unlike the standard hasher.
fn fnv1a(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for b in part.bytes().chain([0]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn check_prefix(prefix: &str) -> Result<(), TestkitError> {
    let mut chars = prefix.chars();
    let valid = prefix.len() <= MAX_PREFIX
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(TestkitError::InvalidPrefix(prefix.to_owned()))
    }
}

fn ident(name: &str) -> Result<Ident, TestkitError> {
    // Names are built from a checked prefix, digits and hex, so this fails only on a bug here.
    Ident::new(name).map_err(|e| TestkitError::InvalidPrefix(format!("{name}: {e}")))
}

fn template_name(prefix: &str, server: &Server, setup_sql: &str) -> Result<Ident, TestkitError> {
    let hash = fnv1a(&[BUILD_VERSION, &server.app, setup_sql]);
    ident(&format!("zn_t_{prefix}_tpl_{hash:016x}"))
}

/// Makes sure the template exists and is complete; sweeps stale databases once per process.
async fn ensure_template(
    server: &Server,
    tpl: &Ident,
    setup_sql: &str,
) -> Result<(), TestkitError> {
    let known = ready()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(tpl.as_str());
    if known {
        return Ok(());
    }
    let admin = Admin::connect(&server.maintenance()).await?;
    admin.lock(LOCK_KEY).await?;
    let result = build_locked(&admin, server, tpl, setup_sql).await;
    // Disconnecting releases the lock too; unlocking first lets waiters go sooner.
    admin.unlock(LOCK_KEY).await?;
    result?;
    ready()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(tpl.as_str().to_owned());
    Ok(())
}

async fn build_locked(
    admin: &Admin,
    server: &Server,
    tpl: &Ident,
    setup_sql: &str,
) -> Result<(), TestkitError> {
    sweep::once(admin, tpl, now()).await?;
    if admin.stamped(tpl).await?.is_some() {
        admin.stamp(tpl, now()).await?;
        return Ok(());
    }
    admin.drop_database(tpl).await?;
    admin.create_database(tpl, None).await?;
    let built = async {
        let owner = Admin::connect(&server.url(&server.owner, tpl.as_str())).await?;
        owner.script(setup_sql).await.map_err(TestkitError::Setup)?;
        owner.grant_app_access(&ident(&server.app)?).await?;
        Ok::<(), TestkitError>(())
    }
    .await;
    if let Err(e) = built {
        admin.drop_database(tpl).await?;
        return Err(e);
    }
    admin.end_sessions(tpl).await?;
    admin.forbid_connections(tpl).await?;
    admin.stamp(tpl, now()).await?;
    Ok(())
}

impl TestDb {
    /// A fresh database with `setup_sql` applied, for one test.
    ///
    /// # Errors
    /// `ZN-T901` bad prefix, `ZN-T902` setup failed, or the database error (`ZN-S320` when Postgres
    /// is not running).
    pub async fn new(prefix: &str, setup_sql: &str) -> Result<Self, TestkitError> {
        check_prefix(prefix)?;
        let server = Server::from_env();
        let tpl = template_name(prefix, &server, setup_sql)?;
        ensure_template(&server, &tpl, setup_sql).await?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = ident(&format!("zn_t_{prefix}_{}_{n}", std::process::id()))?;
        let admin = Admin::connect(&server.maintenance()).await?;
        admin
            .create_database(&name, Some((&tpl, CopyStrategy::WalLog)))
            .await?;
        let owner_url = server.url(&server.owner, name.as_str());
        let app_url = server.url(&server.app, name.as_str());
        // The request lanes on few connections, routed as in production: point reads on the one
        // reader, range reads on three scanners, three writers; a tenant may hold two of each (two
        // transactions of one tenant at once, as tests holding a lock while they write need).
        // Seven connections per test database (CI raises `max_connections` for it).
        let mut config = DbConfig::new(app_url.clone());
        config.readers = 1;
        config.writers = 3;
        config.scanners = 3;
        config.waits.per_tenant = 2;
        let db = match Db::connect(&config).await {
            Ok(db) => db,
            Err(e) => {
                admin.drop_database(&name).await?;
                return Err(e.into());
            }
        };
        Ok(Self {
            name,
            server,
            owner_url,
            app_url,
            db,
        })
    }

    /// The clone's database name.
    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    /// Connection string for the owner (superuser). Setup and inspection only.
    #[must_use]
    pub fn owner_url(&self) -> &str {
        &self.owner_url
    }

    /// Connection string for `zn_app`, the role row-level security applies to.
    #[must_use]
    pub fn app_url(&self) -> &str {
        &self.app_url
    }

    /// A handle connected as `zn_app` (one reader, two writers).
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.db
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let url = self.server.maintenance();
        let name = self.name.clone();
        let dropped = std::thread::spawn(move || {
            zn_sql::block_on(async move { Admin::connect(&url).await?.drop_database(&name).await })
                .and_then(|r| r)
        })
        .join();
        match dropped {
            Ok(Ok(())) => {}
            // The next run's sweep removes it.
            Ok(Err(e)) => eprintln!("zn-testkit: could not drop {}: {e}", self.name.as_str()),
            Err(_) => eprintln!(
                "zn-testkit: the drop thread for {} panicked",
                self.name.as_str()
            ),
        }
    }
}

#[cfg(test)]
mod tests;
