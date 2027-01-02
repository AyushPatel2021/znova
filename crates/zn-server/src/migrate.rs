//! The one framework-migration runner (`docs/decisions.md` sections 5 and 7.1).
//!
//! `zn migrate` runs it, and a server start only with `ZN_MIGRATE_ON_START=on` ([`run_alone`],
//! refused beside another instance, `ZN-H496`); a start that does not migrate only reads which of
//! [`ids`] are applied. On the owner connection it takes the migration advisory lock (waiting at
//! most `ZN_MIGRATION_LOCK_WAIT_MS`), creates the `zn_migration` ledger if missing, and applies every
//! entry of every list whose id is not recorded, list by list, in order; a ledger that also holds ids
//! no list knows stops it before any of them (`ZN-M114`). `zn tenant create` only reads where the
//! ledger stands, under the same lock ([`standing`]). The lists ([`lists`]) come
//! from each crate that owns framework tables: [`control`] here, then the `framework_migrations` of
//! zn-auth, zn-install, zn-jobs, `zn_sql::across` (the cross-tenant listings, which read the job
//! tables), `zn_sql::wave` (the `zn_guard` function of a wave's verdicts), request keys, the held
//! tenants' listing and the host change log ([`tenant_changes`] here), the stored secrets' tables
//! and key check table (`zn_sql::secret`), and last [`control_reads`] here. Ids are global and
//! never reused, so each starts with its owner
//! (`server-0001-tenants`, `auth-0001-credential`, `sql-0001-across`).

use std::fmt;

use zn_install::{Newer, NewerCause};
use zn_sql::DbError;
use zn_sql::Ident;
use zn_sql::IdentError;
use zn_sql::control::{
    self, ConcurrentLock, FLAG_TABLE, LEDGER_TABLE, LockWait, Migrator, RELEASE_TABLE,
    SERVER_APPLICATION, SYNC_TABLE,
};
use zn_sql::ddl::{AppRole, DdlOp, FrameworkMigration};

use crate::config::Config;

/// `lock_timeout` of every DDL statement: the schema planner's (`zn_schema::LOCK_TIMEOUT_MS`), so both
/// wait and fail the same way.
pub const LOCK_TIMEOUT_MS: u32 = 3000;

/// `ZN-H431`: framework migrations could not be applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrateError {
    /// Two entries share an id.
    DuplicateId(&'static str),
    /// An entry failed; carries the database error.
    Failed { id: &'static str, error: DbError },
    /// The ledger could not be read or the lock taken.
    Ledger(DbError),
    /// A list could not be built (a framework bug).
    Build(String),
    /// `ZN-H496`: a start that migrates (`ZN_MIGRATE_ON_START=on`) found other server instances
    /// connected (this many connections), so it ran nothing.
    Crowded { connections: i64 },
    /// `ZN-M114`: the ledger holds migrations this binary does not know and lacks some it would
    /// apply: the two histories differ, so nothing was applied (docs/decisions.md 5 "An older binary
    /// on a newer database").
    Diverged(Newer),
}

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::Crowded { connections } = self {
            return write!(
                f,
                "ZN-H496: ZN_MIGRATE_ON_START=on but another server instance is connected to this \
                 database ({connections} connection(s) named {SERVER_APPLICATION}); a start that \
                 migrates is for a single instance: stop the others, or set ZN_MIGRATE_ON_START=off \
                 and run zn migrate before the rollout"
            );
        }
        if let Self::Diverged(newer) = self {
            return write!(f, "ZN-M114: {newer}");
        }
        f.write_str("ZN-H431: ")?;
        match self {
            Self::DuplicateId(id) => write!(f, "framework migration id {id:?} appears twice"),
            Self::Failed { id, error } => write!(f, "framework migration {id:?} failed: {error}"),
            Self::Ledger(e) => write!(f, "the migration ledger is unavailable: {e}"),
            Self::Build(e) => write!(f, "a framework migration list cannot be built: {e}"),
            Self::Crowded { .. } | Self::Diverged(_) => Ok(()),
        }
    }
}

impl std::error::Error for MigrateError {}

impl MigrateError {
    /// The stable code: `ZN-H496` for a crowded start, `ZN-M114` for histories that differ,
    /// `ZN-H431` for everything else.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Crowded { .. } => "ZN-H496",
            Self::Diverged(_) => "ZN-M114",
            _ => "ZN-H431",
        }
    }
}

impl From<IdentError> for MigrateError {
    fn from(e: IdentError) -> Self {
        Self::Build(e.to_string())
    }
}

/// The server's own list: the tenant control tables, granted to `control_role` (the role of
/// `ZN_CONTROL_DATABASE_URL`) and to nobody else.
///
/// # Errors
/// Never in practice: the names are fixed.
pub fn control(control_role: &AppRole) -> Result<Vec<FrameworkMigration>, MigrateError> {
    Ok(vec![FrameworkMigration {
        id: "server-0001-tenants",
        ops: control::tenant_tables(Some(control_role))?,
    }])
}

/// The entries of `lists`, in order, that are not in `applied`; refuses a repeated id.
///
/// # Errors
/// [`MigrateError::DuplicateId`].
pub fn pending<'a>(
    lists: &'a [Vec<FrameworkMigration>],
    applied: &[String],
) -> Result<Vec<&'a FrameworkMigration>, MigrateError> {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for m in lists.iter().flatten() {
        if seen.contains(&m.id) {
            return Err(MigrateError::DuplicateId(m.id));
        }
        seen.push(m.id);
        if !applied.iter().any(|a| a == m.id) {
            out.push(m);
        }
    }
    Ok(out)
}

/// How often an entry that could not get its table locks in time (`55P03`) or lost a deadlock
/// (`40P01`) is tried again: busy tables are waited out in short tries instead of one long lock queue
/// that blocks every request. The install executor's policy, so both runners retry alike.
pub use zn_install::Retry;

/// Applies the pending entries of `lists` on the owner connection at `url`; returns their ids. The
/// migration lock another process holds is waited for at most [`LockWait::DEFAULT`], and a
/// concurrent step waits for its locks at most [`ConcurrentLock::DEFAULT`]. For tests only, which
/// have no operator setting and apply the framework's lists in parts, so a ledger with ids `lists`
/// lacks is not refused; the server and the CLI call [`run_waiting`] with every list.
///
/// # Errors
/// [`MigrateError`]; an entry that failed is named, and entries before it stay applied.
#[doc(hidden)]
pub async fn run(
    url: &str,
    lists: &[Vec<FrameworkMigration>],
) -> Result<Vec<&'static str>, MigrateError> {
    run_with(
        url,
        lists,
        LOCK_TIMEOUT_MS,
        Retry::DEFAULT,
        LockWait::DEFAULT,
        ConcurrentLock::DEFAULT,
    )
    .await
}

/// Applies the pending entries of `lists`, every one of the binary's ([`lists`]), and returns their
/// ids: refused before the first one on a ledger a newer `zn` wrote. It waits for the migration lock
/// at most `lock_wait` (`ZN_MIGRATION_LOCK_WAIT_MS`), and each step that cannot run in a transaction
/// waits for its locks at most `concurrent` (`ZN_INSTALL_CONCURRENT_LOCK_MS`).
///
/// # Errors
/// As [`run`], and [`MigrateError::Diverged`]; a lock still held when the wait ran out is
/// [`MigrateError::Ledger`] with `ZN-S395`.
pub async fn run_waiting(
    url: &str,
    lists: &[Vec<FrameworkMigration>],
    lock_wait: LockWait,
    concurrent: ConcurrentLock,
) -> Result<Vec<&'static str>, MigrateError> {
    run_lists(
        url,
        (lists, Extent::Whole),
        LOCK_TIMEOUT_MS,
        Retry::DEFAULT,
        lock_wait,
        concurrent,
    )
    .await
}

/// [`run`] with its own lock timeout and retry policy; for tests only, like it.
///
/// # Errors
/// As [`run`].
#[doc(hidden)]
pub async fn run_with(
    url: &str,
    lists: &[Vec<FrameworkMigration>],
    lock_timeout_ms: u32,
    retry: Retry,
    lock_wait: LockWait,
    concurrent: ConcurrentLock,
) -> Result<Vec<&'static str>, MigrateError> {
    let part = (lists, Extent::Part);
    run_lists(url, part, lock_timeout_ms, retry, lock_wait, concurrent).await
}

async fn run_lists(
    url: &str,
    lists: (&[Vec<FrameworkMigration>], Extent),
    lock_timeout_ms: u32,
    retry: Retry,
    lock_wait: LockWait,
    concurrent: ConcurrentLock,
) -> Result<Vec<&'static str>, MigrateError> {
    let m = Migrator::connect(url, lock_timeout_ms)
        .await
        .map_err(MigrateError::Ledger)?
        .with_lock_wait(lock_wait)
        .with_concurrent_lock(concurrent);
    m.lock().await.map_err(MigrateError::Ledger)?;
    let result = apply_locked(&m, lists, retry).await;
    // Ending the connection releases the lock as well; unlocking first lets a waiter go sooner.
    let unlocked = m.unlock().await;
    let ids = result?;
    unlocked.map_err(MigrateError::Ledger)?;
    Ok(ids)
}

async fn apply_locked(
    m: &Migrator,
    (lists, extent): (&[Vec<FrameworkMigration>], Extent),
    retry: Retry,
) -> Result<Vec<&'static str>, MigrateError> {
    m.ensure_ledger().await.map_err(MigrateError::Ledger)?;
    let applied = m.applied().await.map_err(MigrateError::Ledger)?;
    let pending = pending(lists, &applied)?;
    if extent == Extent::Whole {
        refuse_diverged(lists, &applied, &pending)?;
    }
    let mut done = Vec::new();
    for entry in pending {
        let mut tries = Tries::default();
        loop {
            // A failed entry left nothing behind, or resumes where it stopped, so it can run again.
            match m.apply_marked(entry).await {
                Ok(()) => break,
                Err(failed) if tries.again(retry, &failed) => {
                    let wait = retry.wait(tries.all - 1);
                    let error = &failed.error;
                    tracing::warn!(id = entry.id, ?wait, %error, "tables busy or deadlocked; trying again");
                    tokio::time::sleep(wait).await;
                }
                Err(failed) => {
                    return Err(MigrateError::Failed {
                        id: entry.id,
                        error: failed.error,
                    });
                }
            }
        }
        tracing::info!(id = entry.id, "framework migration applied");
        done.push(entry.id);
    }
    Ok(done)
}

/// The server's last list: `SELECT` on the migration ledger, the schema releases, the database
/// flags and the tenants' finished install runs for `control_role`, so a start that does not migrate reads the installed schema version on
/// the control connection (`zn_sql::control::Control::schema_version`). Last, since the install
/// executor's list creates two of the tables (docs/decisions.md section 5 "Migrations run outside
/// server startup").
///
/// # Errors
/// Never in practice: the names are fixed.
pub fn control_reads(control_role: &AppRole) -> Result<Vec<FrameworkMigration>, MigrateError> {
    let ops = [LEDGER_TABLE, RELEASE_TABLE, FLAG_TABLE, SYNC_TABLE]
        .into_iter()
        .map(|table| {
            Ok(DdlOp::GrantRead {
                table: Ident::new(table)?,
                role: control_role.clone(),
            })
        })
        .collect::<Result<Vec<_>, IdentError>>()?;
    Ok(vec![FrameworkMigration {
        id: "server-0002-control-reads",
        ops,
    }])
}

/// Every framework migration list, in the order they apply: the server's control tables, zn-auth,
/// zn-install, zn-jobs, the cross-tenant listings, the wave guard, request keys, the held tenants'
/// listing (it binds zn-install's hold table), the host change log, stored secrets' tables and
/// key check table, the control role's reads, and the suspended tenants' index (appended after
/// them), then the control role's read of the relaxed columns, then the audit log (it copies
/// zn-install's hold releases into each tenant's chain, so it comes after that list; its partitions
/// are made for the month the lists are built in), then the sequences' counter table (with the wave
/// guard that knows its verdict, `ZNV07`), then the delete jobs' listing across tenants (it binds
/// zn-install's `zn_cascade`), then the parked jobs' listing across tenants (it binds zn-jobs'
/// `zn_job` and walks its parked index), then the money functions (decisions 7.20, `sql-0018-money`), then
/// the listing of the tenants behind a release (it binds the control list's `zn_tenant` and zn-install's
/// release and finished target tables), then the number key's function (`sql-0031-num-key`, decisions 5
/// "Indexes for declared paths"), then the framework ids generated always (`sql-0021-ids-always` and
/// `sql-0022-ids-always-jobs`, last, after every list whose tables they flip, decisions 7.1 "Record ids
/// are the framework's"). The one place they are built: the server's start, its schema check and the `zn`
/// database commands all use it.
///
/// # Errors
/// [`MigrateError::Build`] when a list cannot be built (a framework bug).
pub fn lists(config: &Config) -> Result<Vec<Vec<FrameworkMigration>>, MigrateError> {
    let build = |e: &dyn fmt::Display| MigrateError::Build(e.to_string());
    Ok(vec![
        control(&config.control_role)?,
        zn_auth::framework_migrations(&config.app_role)?,
        zn_install::framework_migrations(&config.app_role)?,
        zn_jobs::framework_migrations(&config.app_role).map_err(|e| build(&e))?,
        zn_sql::across::framework_migrations(&config.app_role, &config.across_role)
            .map_err(|e| build(&e))?,
        zn_sql::wave::framework_migrations(&config.app_role).map_err(|e| build(&e))?,
        zn_sql::request_key::framework_migrations(&config.app_role)?,
        zn_sql::across::held_migrations(&config.app_role, &config.across_role)
            .map_err(|e| build(&e))?,
        tenant_changes(&config.control_role)?,
        zn_sql::secret::framework_migrations(&config.app_role, &config.control_role)?,
        control_reads(&config.control_role)?,
        suspended_index()?,
        relaxed_reads(&config.control_role, &config.app_role)?,
        zn_sql::audit::framework_migrations(
            &config.app_role,
            &config.audit_role,
            zn_sql::partition::Month::now(),
        )
        .map_err(|e| build(&e))?,
        zn_sql::sequence::framework_migrations(&config.app_role).map_err(|e| build(&e))?,
        zn_sql::cascade::tenant_migrations(&config.app_role, &config.across_role)
            .map_err(|e| build(&e))?,
        zn_sql::across::parked_migrations(&config.app_role, &config.across_role)
            .map_err(|e| build(&e))?,
        zn_sql::money::framework_migrations(&config.app_role).map_err(|e| build(&e))?,
        zn_sql::across::behind_migrations(&config.app_role, &config.across_role)
            .map_err(|e| build(&e))?,
        zn_sql::num_key::framework_migrations(&config.app_role).map_err(|e| build(&e))?,
        zn_sql::ids::framework_migrations()?,
    ])
}

/// The ids of `lists`, in order.
#[must_use]
pub fn ids(lists: &[Vec<FrameworkMigration>]) -> Vec<&'static str> {
    lists.iter().flatten().map(|m| m.id).collect()
}

/// [`run_waiting`] for a start that migrates (`ZN_MIGRATE_ON_START=on`): under the migration lock,
/// before any DDL, it refuses with [`MigrateError::Crowded`] when another server instance is
/// connected (connections named [`SERVER_APPLICATION`]). On success the lock is still held
/// ([`Alone`]): the caller opens its own named connections first and then unlocks, so of two
/// instances starting together the second, which gets the lock only then, counts the first's.
///
/// # Errors
/// As [`run_waiting`], and `ZN-H496`.
pub async fn run_alone(
    url: &str,
    lists: &[Vec<FrameworkMigration>],
    lock_wait: LockWait,
    concurrent: ConcurrentLock,
) -> Result<(Alone, Vec<&'static str>), MigrateError> {
    let m = Migrator::connect(url, LOCK_TIMEOUT_MS)
        .await
        .map_err(MigrateError::Ledger)?
        .with_lock_wait(lock_wait)
        .with_concurrent_lock(concurrent);
    m.lock().await.map_err(MigrateError::Ledger)?;
    let result = match m.servers_connected().await {
        Ok(0) => apply_locked(&m, (lists, Extent::Whole), Retry::DEFAULT).await,
        Ok(connections) => Err(MigrateError::Crowded { connections }),
        Err(e) => Err(MigrateError::Ledger(e)),
    };
    match result {
        Ok(ids) => Ok((Alone(m), ids)),
        Err(e) => {
            // The error is the answer; a failed unlock ends with the session anyway.
            let _ = m.unlock().await;
            Err(e)
        }
    }
}

/// The migration lock [`run_alone`] still holds, on the owner's connection: [`Alone::unlock`]
/// releases it and closes the connection; dropping it closes the connection, which releases the
/// lock as well.
pub struct Alone(Migrator);

impl fmt::Debug for Alone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Alone")
    }
}

impl Alone {
    /// Releases the migration lock and closes the owner's connection.
    ///
    /// # Errors
    /// `ZN-H431` when the unlock cannot be sent.
    pub async fn unlock(self) -> Result<(), MigrateError> {
        self.0.unlock().await.map_err(MigrateError::Ledger)
    }
}

/// The host change log the server's host cache reads while serving: the control table
/// `zn_tenant_change`, granted to `control_role`, and the triggers on `zn_tenant` and
/// `zn_tenant_host` that write it (`zn_sql::control::changes`, docs/decisions.md 7.1 "Host
/// changes"). Expand only (risk R0): a new table and index, a new function, two triggers.
///
/// # Errors
/// Never in practice: the names and the body are fixed.
pub fn tenant_changes(control_role: &AppRole) -> Result<Vec<FrameworkMigration>, MigrateError> {
    let ops = control::changes::tenant_changes(control_role)
        .map_err(|e| MigrateError::Build(e.to_string()))?;
    Ok(vec![FrameworkMigration {
        id: control::changes::CHANGES_MIGRATION,
        ops,
    }])
}

/// The partial index the suspended tenants' read uses (`zn_sql::control::suspended_index`,
/// docs/decisions.md 7.1 "Suspended tenants listed while serving"), so a serving process's refresh
/// reads the suspended tenants only, never every tenant. Expand only (risk R0): one index built
/// concurrently, no table rewritten or blocked.
///
/// # Errors
/// Never in practice: the names are fixed.
pub fn suspended_index() -> Result<Vec<FrameworkMigration>, MigrateError> {
    Ok(vec![FrameworkMigration {
        id: control::SUSPENDED_MIGRATION,
        ops: vec![control::suspended_index()?],
    }])
}

// ── retries counted per kind of step (rev96 NIT R-mig2) ──

/// The failed tries of one entry: all of them, and those of a concurrent step. A concurrent step is
/// tried twice at most, since each try may wait the whole concurrent lock wait (decisions 5
/// "Concurrent steps wait longer"); a busy in-transaction op of the same entry keeps the full policy,
/// as zn-install's per-step `Retry::for_step` gives it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Tries {
    all: u32,
    concurrent: u32,
}

impl Tries {
    /// Counts `failed` and says whether the entry runs again under `retry`.
    fn again(&mut self, retry: Retry, failed: &zn_sql::control::ApplyFailure) -> bool {
        let policy = retry.for_step(failed.concurrent);
        let earlier = if failed.concurrent {
            self.concurrent
        } else {
            self.all
        };
        let again = retry.again(self.all, &failed.error) && policy.again(earlier, &failed.error);
        self.all += 1;
        if failed.concurrent {
            self.concurrent += 1;
        }
        again
    }
}

// ── the relaxed columns (docs/decisions.md section 3 "A field made optional during a rolling
// deploy") ──

/// The control migration that lets the control role read the relaxed columns and their mark, and
/// creates the guard a trusted page calls.
pub const RELAXED_READS_MIGRATION: &str = "server-0005-relaxed-reads";

/// `SELECT` on `zn_relaxed_column` and `zn_relaxed_mark` for `control_role`, so every server reads
/// the columns an install run made nullable and the stored G on its control connection
/// ([`crate::relaxed`]), and `zn_relaxed_guard` executable by `app_role` only, which a page
/// trusting the view calls. After zn-install's list, which creates the tables
/// (`install-0007-relaxed`). Risk R0: two grants and a new function.
///
/// # Errors
/// Never in practice: the names and the function are fixed.
pub fn relaxed_reads(
    control_role: &AppRole,
    app_role: &AppRole,
) -> Result<Vec<FrameworkMigration>, MigrateError> {
    let read = |table: &str| -> Result<DdlOp, MigrateError> {
        Ok(DdlOp::GrantRead {
            table: Ident::new(table)?,
            role: control_role.clone(),
        })
    };
    Ok(vec![FrameworkMigration {
        id: RELAXED_READS_MIGRATION,
        ops: vec![
            read(zn_sql::control::RELAXED_TABLE)?,
            read(zn_sql::control::RELAXED_MARK_TABLE)?,
            zn_sql::control::relaxed_guard(app_role)
                .map_err(|e| MigrateError::Build(e.to_string()))?,
        ],
    }])
}

// ── a ledger a newer zn wrote (docs/decisions.md 5 "An older binary on a newer database", #986) ──

/// How much of the binary's framework migrations a run's lists hold. Only against every one is an id
/// of the ledger that they lack a newer `zn`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extent {
    /// Every list ([`lists`]).
    Whole,
    /// Some of them, as a test applies them one after another.
    Part,
}

/// The ids of `applied` (the ledger's) that no entry of `lists` has, in the ledger's order.
#[must_use]
pub fn unknown(lists: &[Vec<FrameworkMigration>], applied: &[String]) -> Vec<String> {
    let known: std::collections::HashSet<&str> = lists.iter().flatten().map(|m| m.id).collect();
    applied
        .iter()
        .filter(|id| !known.contains(id.as_str()))
        .cloned()
        .collect()
}

/// `ZN-M114` when the ledger both holds ids `lists` does not know and lacks some of theirs
/// (`pending`): this binary's migrations would run on a schema they were not written for.
///
/// # Errors
/// [`MigrateError::Diverged`].
pub fn refuse_diverged(
    lists: &[Vec<FrameworkMigration>],
    applied: &[String],
    pending: &[&FrameworkMigration],
) -> Result<(), MigrateError> {
    let ids = unknown(lists, applied);
    if ids.is_empty() || pending.is_empty() {
        return Ok(());
    }
    Err(MigrateError::Diverged(Newer {
        ids,
        cause: NewerCause::Diverged {
            pending: pending.iter().map(|m| m.id.to_owned()).collect(),
        },
    }))
}

/// Where the ledger of a database stands against a binary's lists ([`standing`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// No ledger: never migrated.
    Never,
    /// These migrations of the binary are not applied, in order.
    Pending(Vec<&'static str>),
    /// Every one is applied, and these besides, which the binary does not know.
    Newer(Vec<String>),
    /// Exactly the binary's.
    Current,
}

/// Where the ledger stands against `lists`, for a command that must not migrate (`zn tenant
/// create`): the owner connection and the lock wait of [`run_waiting`], read under the lock so a
/// migration run beside it has ended, with nothing created and nothing applied: one statement
/// besides taking and releasing the lock.
///
/// # Errors
/// [`MigrateError::Diverged`]; [`MigrateError::Ledger`], with `ZN-S395` for a lock still held when
/// the wait ran out; [`MigrateError::DuplicateId`].
pub async fn standing(
    url: &str,
    lists: &[Vec<FrameworkMigration>],
    lock_wait: LockWait,
) -> Result<Standing, MigrateError> {
    let m = Migrator::connect(url, LOCK_TIMEOUT_MS)
        .await
        .map_err(MigrateError::Ledger)?
        .with_lock_wait(lock_wait);
    m.lock().await.map_err(MigrateError::Ledger)?;
    let applied = m.applied().await;
    // Ending the connection releases the lock as well; unlocking first lets a waiter go sooner.
    let unlocked = m.unlock().await;
    let standing = match applied {
        Ok(applied) => judge(lists, &applied)?,
        Err(e) if e.sqlstate() == Some(UNDEFINED_TABLE) => Standing::Never,
        Err(e) => return Err(MigrateError::Ledger(e)),
    };
    unlocked.map_err(MigrateError::Ledger)?;
    Ok(standing)
}

/// SQLSTATE `undefined_table`: a database never migrated has no ledger.
const UNDEFINED_TABLE: &str = "42P01";

/// The decision of [`standing`] on the ids it read.
fn judge(lists: &[Vec<FrameworkMigration>], applied: &[String]) -> Result<Standing, MigrateError> {
    let pending = pending(lists, applied)?;
    refuse_diverged(lists, applied, &pending)?;
    if !pending.is_empty() {
        return Ok(Standing::Pending(pending.iter().map(|m| m.id).collect()));
    }
    let newer = unknown(lists, applied);
    Ok(if newer.is_empty() {
        Standing::Current
    } else {
        Standing::Newer(newer)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &'static str) -> FrameworkMigration {
        FrameworkMigration { id, ops: vec![] }
    }

    #[test]
    fn pending_keeps_order_skips_applied_and_refuses_repeats() {
        let lists = vec![
            vec![entry("server/1"), entry("server/2")],
            vec![entry("auth/1")],
        ];
        let ids = |r: Result<Vec<&FrameworkMigration>, MigrateError>| {
            r.map(|v| v.iter().map(|m| m.id).collect::<Vec<_>>())
        };
        assert_eq!(
            ids(pending(&lists, &[])),
            Ok(vec!["server/1", "server/2", "auth/1"])
        );
        assert_eq!(
            ids(pending(&lists, &["server/1".to_owned()])),
            Ok(vec!["server/2", "auth/1"])
        );
        let repeated = vec![vec![entry("a")], vec![entry("a")]];
        assert_eq!(
            ids(pending(&repeated, &[])),
            Err(MigrateError::DuplicateId("a"))
        );
    }

    #[test]
    fn the_control_list_creates_the_tenant_tables_and_errors_carry_the_code() {
        let role = zn_sql::Ident::new("zn_control")
            .ok()
            .and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role name");
        };
        let list = control(&role).map_err(|e| e.to_string());
        assert_eq!(
            list.as_ref().map(|l| (l.len(), l[0].id, l[0].ops.len())),
            Ok((1, "server-0001-tenants", 4))
        );
        let granted = list.map(|l| {
            l[0].ops
                .iter()
                .flat_map(zn_sql::ddl::DdlOp::statements)
                .filter(|s| s.contains("TO \"zn_control\""))
                .count()
        });
        assert_eq!(granted, Ok(3), "both tables and the tenant id sequence");
        let all = [
            MigrateError::DuplicateId("a"),
            MigrateError::Failed {
                id: "a",
                error: DbError::Connect("x".into()),
            },
            MigrateError::Ledger(DbError::Connect("x".into())),
            MigrateError::Build("x".into()),
        ];
        for e in all {
            assert!(e.to_string().starts_with("ZN-H431: "), "{e}");
        }
    }

    #[test]
    fn the_control_role_reads_the_schema_version_last_and_a_crowded_start_says_so() {
        let role = zn_sql::Ident::new("zn_control")
            .ok()
            .and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role name");
        };
        let list = control_reads(&role).map_err(|e| e.to_string());
        let statements = list.map(|l| {
            assert_eq!(l.len(), 1);
            assert_eq!(l[0].id, "server-0002-control-reads");
            l[0].ops
                .iter()
                .flat_map(zn_sql::ddl::DdlOp::statements)
                .collect::<Vec<_>>()
        });
        assert_eq!(
            statements,
            Ok(vec![
                "GRANT SELECT ON \"zn_migration\" TO \"zn_control\"".to_owned(),
                "GRANT SELECT ON \"zn_schema_release\" TO \"zn_control\"".to_owned(),
                "GRANT SELECT ON \"zn_flag\" TO \"zn_control\"".to_owned(),
                "GRANT SELECT ON \"zn_tenant_sync\" TO \"zn_control\"".to_owned(),
            ])
        );
        let crowded = MigrateError::Crowded { connections: 3 }.to_string();
        assert!(crowded.starts_with("ZN-H496: "), "{crowded}");
        assert!(
            crowded.contains("3 connection(s) named znova-server"),
            "{crowded}"
        );
        assert!(!crowded.contains("ZN-H431"), "{crowded}");
        assert_eq!(MigrateError::Crowded { connections: 1 }.code(), "ZN-H496");
        assert_eq!(MigrateError::Build("x".into()).code(), "ZN-H431");
        let lists = vec![
            vec![FrameworkMigration {
                id: "a",
                ops: vec![],
            }],
            vec![FrameworkMigration {
                id: "b",
                ops: vec![],
            }],
        ];
        assert_eq!(ids(&lists), ["a", "b"]);
    }

    // ── the isolation list tied to the migrations | review 2026-12-18b ──
    /// Every control relation the runner's lists (and the ledger it creates first) create is in
    /// the start's isolation list, and the list names nothing they do not create: a control table
    /// added to any crate's migrations without being listed fails here.
    #[test]
    fn the_isolation_list_names_every_control_relation_the_migrations_create() {
        let vars = [
            ("ZN_DATABASE_URL", "postgres://zn_app@db.invalid/znova"),
            (
                "ZN_CONTROL_DATABASE_URL",
                "postgres://zn_control@db.invalid/znova",
            ),
            ("ZN_MODULE_PATH", "/nonexistent"),
        ];
        let get = |k: &str| {
            vars.iter()
                .find(|(var, _)| *var == k)
                .map(|(_, v)| (*v).to_owned())
        };
        let config = Config::from_vars(get).map_err(|e| e.to_string());
        let lists = config.and_then(|c| lists(&c).map_err(|e| e.to_string()));
        let ledger = zn_sql::control::ledger().map_err(|e| e.to_string());
        let found = lists.and_then(|lists| {
            ledger.map(|ledger| {
                zn_sql::control::control_relations(
                    lists
                        .iter()
                        .flatten()
                        .flat_map(|m| m.ops.iter())
                        .chain(std::iter::once(&ledger)),
                )
            })
        });
        assert_eq!(
            found,
            Ok(zn_sql::control::CONTROL_RELATIONS
                .iter()
                .map(|r| (*r).to_owned())
                .collect::<Vec<_>>())
        );
    }

    fn busy(concurrent: bool) -> zn_sql::control::ApplyFailure {
        zn_sql::control::ApplyFailure {
            error: zn_sql::DbError::Query {
                sqlstate: Some("55P03".to_owned()),
                constraint: None,
                message: "lock timeout".to_owned(),
            },
            concurrent,
        }
    }

    #[test]
    fn a_busy_in_transaction_op_keeps_every_try_and_a_concurrent_step_gets_two() {
        let retry = Retry::DEFAULT;
        // An in-transaction op of an entry that also holds a concurrent step: six tries in all.
        let mut tries = Tries::default();
        let runs = (0..10)
            .take_while(|_| tries.again(retry, &busy(false)))
            .count();
        assert_eq!(runs + 1, retry.attempts as usize);
        // A concurrent step: two tries.
        let mut tries = Tries::default();
        let runs = (0..10)
            .take_while(|_| tries.again(retry, &busy(true)))
            .count();
        assert_eq!(runs + 1, Retry::CONCURRENT_ATTEMPTS as usize);
        // Mixed: busy plain ops do not use up the concurrent step's tries, and the total still ends.
        let mut tries = Tries::default();
        assert!(tries.again(retry, &busy(false)));
        assert!(tries.again(retry, &busy(false)));
        assert!(tries.again(retry, &busy(true)));
        assert!(!tries.again(retry, &busy(true)));
        let mut tries = Tries::default();
        let kinds = [false, true, false, false, false];
        assert!(kinds.iter().all(|c| tries.again(retry, &busy(*c))));
        assert!(
            !tries.again(retry, &busy(false)),
            "six tries in all at most"
        );
        // A concurrent step failing first leaves its one retry, and busy plain ops still reach the
        // total of six.
        let mut tries = Tries::default();
        assert!(tries.again(retry, &busy(true)));
        assert!((0..4).all(|_| tries.again(retry, &busy(false))));
        assert!(
            !tries.again(retry, &busy(false)),
            "six in all after a concurrent failure"
        );
        let mut tries = Tries::default();
        assert!(tries.again(retry, &busy(true)));
        assert!(tries.again(retry, &busy(false)));
        assert!(
            !tries.again(retry, &busy(true)),
            "the concurrent step's second failure ends it"
        );
        // An error that is not busy or a deadlock is never tried again.
        let mut tries = Tries::default();
        let mut other = busy(false);
        other.error = zn_sql::DbError::Query {
            sqlstate: Some("42P07".to_owned()),
            constraint: None,
            message: "exists".to_owned(),
        };
        assert!(!tries.again(retry, &other));
    }

    // ── the append-only list tied to the migrations | rights1 ──
    /// Every table a list of the runner makes append-only ([`zn_sql::ddl::DdlOp::AppendOnly`]) or
    /// read only ([`zn_sql::ddl::DdlOp::ReadOnly`]) is in [`zn_sql::append_only::APPEND_ONLY`] for
    /// the role it revokes from, with the same read-only flag, and the list names nothing they do not
    /// revoke: a table made append-only in any crate's migrations without being listed, revoked from
    /// another role than the listed one, or listed with the other flag, fails here.
    #[test]
    fn the_append_only_list_names_every_table_the_migrations_make_append_only() {
        use zn_sql::append_only::{APPEND_ONLY, Holder, revoked};
        let vars = [
            ("ZN_DATABASE_URL", "postgres://zn_app@db.invalid/znova"),
            (
                "ZN_CONTROL_DATABASE_URL",
                "postgres://zn_control@db.invalid/znova",
            ),
            ("ZN_MODULE_PATH", "/nonexistent"),
        ];
        let get = |k: &str| {
            vars.iter()
                .find(|(var, _)| *var == k)
                .map(|(_, v)| (*v).to_owned())
        };
        let config = Config::from_vars(get).map_err(|e| e.to_string());
        let found = config.as_ref().map_err(Clone::clone).and_then(|c| {
            lists(c)
                .map(|lists| revoked(lists.iter().flatten().flat_map(|m| m.ops.iter())))
                .map_err(|e| e.to_string())
        });
        let expected = config.map(|c| {
            let mut out: Vec<(String, String, bool)> = APPEND_ONLY
                .iter()
                .map(|t| {
                    let role = match t.holder {
                        Holder::App => &c.app_role,
                        Holder::Control => &c.control_role,
                        Holder::Operator | Holder::Owner => {
                            panic!("no table is append-only for the operator or the owner")
                        }
                    };
                    (
                        t.table.to_owned(),
                        role.ident().as_str().to_owned(),
                        t.read_only,
                    )
                })
                .collect();
            out.sort_unstable();
            out
        });
        assert_eq!(found, expected);
        assert!(found.is_ok_and(|f| f.len() == APPEND_ONLY.len()));
    }

    // ── the own sets tied to the migrations | R-rights3 ──
    /// What every list of the runner grants the application role and the control role is inside
    /// their own sets (docs/decisions.md 7.1 "Own sets, not lists of what is refused"), and the
    /// function sets name nothing the lists do not grant: the application role gets tenant tables
    /// (found by the policy) and exactly [`zn_sql::control::functions`]`(Holder::App)`, never
    /// another table; the control role only control relations and no function, never a tenant
    /// table. A grant added to any crate's migrations outside the sets fails here.
    #[test]
    fn what_the_migrations_grant_each_role_is_inside_its_own_set() {
        use zn_sql::append_only::Holder;
        use zn_sql::control::{CONTROL_RELATIONS, due_functions, functions, granted};
        let vars = [
            ("ZN_DATABASE_URL", "postgres://zn_app@db.invalid/znova"),
            (
                "ZN_CONTROL_DATABASE_URL",
                "postgres://zn_control@db.invalid/znova",
            ),
            ("ZN_MODULE_PATH", "/nonexistent"),
        ];
        let get = |k: &str| {
            vars.iter()
                .find(|(var, _)| *var == k)
                .map(|(_, v)| (*v).to_owned())
        };
        let Ok(config) = Config::from_vars(get) else {
            panic!("the test configuration is valid");
        };
        let Ok(lists) = lists(&config) else {
            panic!("every list builds");
        };
        let ops = || lists.iter().flatten().flat_map(|m| m.ops.iter());
        let ids = ids(&lists);
        let app = granted(ops(), config.app_role.ident().as_str());
        // A writer counts once the list holds its migration (decisions 7.7 "Readers one release
        // ahead"): W0 names zn_audit_append before AUDIT-1 creates it.
        assert_eq!(app.functions, due_functions(Holder::App, &ids));
        assert!(
            functions(Holder::App)
                .iter()
                .all(|f| app.functions.contains(f) || f.starts_with("zn_audit_append(")),
            "{app:?}"
        );
        assert_eq!(app.tables, Vec::<String>::new(), "only tenant tables");
        assert_ne!(app.tenant_tables.len(), 0);
        let control = granted(ops(), config.control_role.ident().as_str());
        assert_eq!(control.functions, functions(Holder::Control));
        assert_eq!(control.tenant_tables, Vec::<String>::new());
        assert!(
            control
                .tables
                .iter()
                .all(|t| CONTROL_RELATIONS.contains(&t.as_str())),
            "{control:?}"
        );
        assert_ne!(control.tables.len(), 0);
    }

    // ── the writers' migrations reserved by W0 (docs/decisions.md 7.7 "A frozen contract") ──

    /// No migration of the runner's lists takes the number of a writer's reserved migration under
    /// another name: a pull request that needs a server or zn-sql id before them takes the next free
    /// one after them, and the writer's own migration keeps its pinned id.
    #[test]
    fn no_migration_takes_a_number_reserved_for_a_writer() {
        let vars = [
            ("ZN_DATABASE_URL", "postgres://zn_app@db.invalid/znova"),
            (
                "ZN_CONTROL_DATABASE_URL",
                "postgres://zn_control@db.invalid/znova",
            ),
            ("ZN_MODULE_PATH", "/nonexistent"),
        ];
        let get = |k: &str| {
            vars.iter()
                .find(|(var, _)| *var == k)
                .map(|(_, v)| (*v).to_owned())
        };
        let Ok(config) = Config::from_vars(get) else {
            panic!("the test configuration is valid");
        };
        let Ok(lists) = lists(&config) else {
            panic!("every list builds");
        };
        let number = |id: &str| id.splitn(3, '-').take(2).collect::<Vec<_>>().join("-");
        for reserved in zn_sql::audit_role::writer_migrations() {
            for id in ids(&lists) {
                assert!(
                    id == reserved || number(id) != number(reserved),
                    "{id} takes the number of {reserved}, reserved for a writer"
                );
            }
        }
        assert_eq!(number("server-0006-control-audit"), "server-0006");
    }

    // ── a ledger a newer zn wrote | #986 ──

    #[test]
    fn a_ledger_is_never_migrated_from_two_histories() {
        let lists = vec![
            vec![entry("server-1"), entry("server-2")],
            vec![entry("auth-1")],
        ];
        let held = |ids: &[&str]| ids.iter().map(|&id| id.to_owned()).collect::<Vec<_>>();
        let all = ["auth-1", "server-1", "server-2"];
        assert_eq!(judge(&lists, &held(&all)), Ok(Standing::Current));
        assert_eq!(
            judge(&lists, &held(&["server-1"])),
            Ok(Standing::Pending(vec!["server-2", "auth-1"]))
        );
        let newer = held(&["auth-1", "later-1", "later-2", "server-1", "server-2"]);
        assert_eq!(unknown(&lists, &newer), ["later-1", "later-2"]);
        assert_eq!(
            judge(&lists, &newer),
            Ok(Standing::Newer(held(&["later-1", "later-2"])))
        );
        let both = held(&["later-1", "server-1", "server-2"]);
        let refused = judge(&lists, &both);
        let expected = MigrateError::Diverged(Newer {
            ids: held(&["later-1"]),
            cause: NewerCause::Diverged {
                pending: held(&["auth-1"]),
            },
        });
        assert_eq!(refused, Err(expected.clone()));
        assert_eq!(expected.code(), "ZN-M114");
        let text = expected.to_string();
        assert!(
            text.starts_with("ZN-M114: a newer zn migrated this database"),
            "{text}"
        );
        assert!(
            text.contains("later-1") && text.contains("auth-1"),
            "{text}"
        );
        assert!(!text.contains("ZN-H431"), "{text}");
    }

    /// Every framework migration id on `main`, sorted. Append-only: an id is never removed or renamed
    /// (docs/decisions.md 5 "An older binary on a newer database"), only added in its place.
    const PINNED: &[&str] = &[
        "auth-0001-credential",
        "auth-0002-session",
        "auth-0003-login-failure",
        "auth-0004-session-breached",
        "auth-0008-credential-setup",
        "files-0001-tables",
        "install-0001-release",
        "install-0002-module",
        "install-0003-data",
        "install-0004-hold",
        "install-0005-sync",
        "install-0006-hold-release",
        "install-0007-relaxed",
        "install-0008-numbered",
        "install-0009-release-sync",
        "install-0010-ids",
        "install-0013-steps",
        "jobs-0001-queue",
        "jobs-0002-lease",
        "jobs-0003-purge",
        "jobs-0004-lease-kinds",
        "jobs-0007-dead-kind",
        "jobs-0008-running-kind",
        "jobs-0009-drop-state-ix",
        "jobs-0010-parked",
        "jobs-0014-parked-kind",
        "server-0001-tenants",
        "server-0002-control-reads",
        "server-0003-tenant-changes",
        "server-0004-suspended-index",
        "server-0005-relaxed-reads",
        "sql-0001-across",
        "sql-0002-guard",
        "sql-0003-request-keys",
        "sql-0004-held-tenants",
        "sql-0005-secrets",
        "sql-0006-secret-keys-append-only",
        "sql-0007-secret-check-append-only",
        "sql-0008-audit-log",
        "sql-0009-audit-drop-owner",
        "sql-0010-sequence-counter",
        "sql-0011-cascade",
        "sql-0012-cascade-tenants",
        "sql-0016-parked-tenants",
        "sql-0018-money",
        "sql-0020-behind-tenants",
        "sql-0021-ids-always",
        "sql-0022-ids-always-jobs",
        "sql-0023-cascade-walk",
        "sql-0031-num-key",
    ];

    /// A ledger keeps every id it ever recorded, so one that left the lists, or changed its name, would
    /// make every upgraded database read as migrated by a newer `zn`: nothing planned there any more,
    /// and a new target refused with `ZN-M114`.
    #[test]
    fn a_framework_migration_id_is_never_removed_or_renamed() {
        let vars = [
            ("ZN_DATABASE_URL", "postgres://zn_app@db.invalid/znova"),
            (
                "ZN_CONTROL_DATABASE_URL",
                "postgres://zn_control@db.invalid/znova",
            ),
            ("ZN_MODULE_PATH", "/nonexistent"),
        ];
        let get = |k: &str| {
            vars.iter()
                .find(|(var, _)| *var == k)
                .map(|(_, v)| (*v).to_owned())
        };
        let config = Config::from_vars(get).map_err(|e| e.to_string());
        let lists = config.and_then(|c| lists(&c).map_err(|e| e.to_string()));
        let mut held = lists.map(|lists| ids(&lists));
        if let Ok(held) = &mut held {
            held.sort_unstable();
        }
        assert_eq!(
            held.as_deref(),
            Ok(PINNED),
            "add a new id here; never take one out or change it"
        );
    }
}
