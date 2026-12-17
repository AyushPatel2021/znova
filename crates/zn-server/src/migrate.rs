//! The one framework-migration runner (`docs/decisions.md` section 7.1).
//!
//! At startup, on the owner connection, it takes the migration advisory lock, creates the
//! `zn_migration` ledger if missing, and applies every entry of every list whose id is not recorded,
//! list by list, in order. Lists come from each crate that owns framework tables: [`control`] here,
//! then the `framework_migrations` of zn-auth, zn-install, zn-jobs, `zn_sql::across` (the
//! cross-tenant listings, which read the job tables) and `zn_sql::wave` (the `zn_guard` function of
//! a wave's verdicts). Ids are global and never reused, so each starts
//! with its owner (`server-0001-tenants`, `auth-0001-credential`, `sql-0001-across`).

use std::fmt;

use zn_sql::DbError;
use zn_sql::IdentError;
use zn_sql::control::{self, LockWait, Migrator};
use zn_sql::ddl::{AppRole, FrameworkMigration};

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
}

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ZN-H431: ")?;
        match self {
            Self::DuplicateId(id) => write!(f, "framework migration id {id:?} appears twice"),
            Self::Failed { id, error } => write!(f, "framework migration {id:?} failed: {error}"),
            Self::Ledger(e) => write!(f, "the migration ledger is unavailable: {e}"),
            Self::Build(e) => write!(f, "a framework migration list cannot be built: {e}"),
        }
    }
}

impl std::error::Error for MigrateError {}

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
/// migration lock another process holds is waited for at most [`LockWait::DEFAULT`]. For tests,
/// which have no operator setting; the server and the CLI call [`run_waiting`] with it.
///
/// # Errors
/// [`MigrateError`]; an entry that failed is named, and entries before it stay applied.
#[doc(hidden)]
pub async fn run(
    url: &str,
    lists: &[Vec<FrameworkMigration>],
) -> Result<Vec<&'static str>, MigrateError> {
    run_waiting(url, lists, LockWait::DEFAULT).await
}

/// [`run`] waiting for the migration lock at most `lock_wait` (`ZN_MIGRATION_LOCK_WAIT_MS`).
///
/// # Errors
/// As [`run`]; a lock still held when the wait ran out is [`MigrateError::Ledger`] with `ZN-S395`.
pub async fn run_waiting(
    url: &str,
    lists: &[Vec<FrameworkMigration>],
    lock_wait: LockWait,
) -> Result<Vec<&'static str>, MigrateError> {
    run_with(url, lists, LOCK_TIMEOUT_MS, Retry::DEFAULT, lock_wait).await
}

/// [`run`] with its own lock timeout and retry policy.
///
/// # Errors
/// As [`run`].
pub async fn run_with(
    url: &str,
    lists: &[Vec<FrameworkMigration>],
    lock_timeout_ms: u32,
    retry: Retry,
    lock_wait: LockWait,
) -> Result<Vec<&'static str>, MigrateError> {
    let m = Migrator::connect(url, lock_timeout_ms)
        .await
        .map_err(MigrateError::Ledger)?
        .with_lock_wait(lock_wait);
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
    lists: &[Vec<FrameworkMigration>],
    retry: Retry,
) -> Result<Vec<&'static str>, MigrateError> {
    m.ensure_ledger().await.map_err(MigrateError::Ledger)?;
    let applied = m.applied().await.map_err(MigrateError::Ledger)?;
    let mut done = Vec::new();
    for entry in pending(lists, &applied)? {
        let mut tried = 0;
        loop {
            // A failed entry left nothing behind, or resumes where it stopped, so it can run again.
            match m.apply(entry).await {
                Ok(()) => break,
                Err(error) if retry.again(tried, &error) => {
                    let wait = retry.wait(tried);
                    tracing::warn!(id = entry.id, ?wait, %error, "tables busy or deadlocked; trying again");
                    tokio::time::sleep(wait).await;
                    tried += 1;
                }
                Err(error) => {
                    return Err(MigrateError::Failed {
                        id: entry.id,
                        error,
                    });
                }
            }
        }
        tracing::info!(id = entry.id, "framework migration applied");
        done.push(entry.id);
    }
    Ok(done)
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
}
