//! The owner connection that applies framework migrations (`docs/decisions.md` section 7.1): the
//! advisory lock, the `zn_migration` ledger, and applying entries.
//!
//! An entry whose ops all run in a transaction commits with its record. An entry holding a concurrent
//! index or an id flip (`DdlOp::IdentityAlways`, each table its own unit under the DDL `lock_timeout`
//! and its retries: [`DdlOp::own_unit`]) runs op by op and records itself last, so a failure part way
//! leaves earlier ops applied; the retry therefore skips every op that is already in place (a flip
//! again changes nothing) and drops an index a failed concurrent build left `INVALID` before building
//! it again. An op that cannot run in a transaction waits for
//! its locks up to the concurrent lock wait ([`ConcurrentLock`], `ZN_INSTALL_CONCURRENT_LOCK_MS`)
//! instead of the DDL `lock_timeout`, which is put back after it.

use std::time::Duration;

use super::{ConcurrentLock, LEDGER_TABLE, LockWait, stmt};
use crate::db::{Bounded, Limits, Owned, execute, jitter, parse_config, run};
use crate::ddl::{
    self, ColumnType, CreateControlTable, DdlOp, DefaultExpr, FrameworkMigration, PartialIndex,
    PrimaryKey, TableColumn,
};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::Value;

mod release;
mod sync;

pub use release::{
    DEV, FLAG_TABLE, IDS_COLUMN, NUMBERED_COLUMN, RELEASE_SYNC_COLUMN, RELEASE_TABLE, Release,
    ReleasePhase, RunStart, STEPS_COLUMN, release_held_columns, release_ids_column,
    release_numbered_column, release_steps_column, release_sync_column, release_tables,
};
pub use sync::{HELD_NUMBERS_KEY, SYNC_PAGE, SYNC_TABLE, sync_table};

/// The advisory lock that serialises framework migrations across server processes.
pub const MIGRATION_LOCK: i64 = 0x7a6e_5f6d_6967_7261;

const LEDGER_EXISTS: &str = "SELECT to_regclass('\"zn_migration\"') IS NOT NULL";
const APPLIED: &str = "SELECT \"id\" FROM \"zn_migration\" ORDER BY \"id\"";
const RECORD: &str = "INSERT INTO \"zn_migration\" (\"id\") VALUES ($1::text)";
const TRY_LOCK: &str = "SELECT pg_try_advisory_lock($1::int8)";
/// The first and the longest pause between two tries of [`TRY_LOCK`].
const LOCK_POLL_FIRST: Duration = Duration::from_millis(50);
const LOCK_POLL_MAX: Duration = Duration::from_secs(1);
/// A waiting run logs once after this, then once per [`LOCK_LOG_EVERY`], so an operator sees why
/// a start is slow.
const LOCK_LOG_AFTER: Duration = Duration::from_secs(5);
const LOCK_LOG_EVERY: Duration = Duration::from_secs(60);
const UNLOCK: &str = "SELECT pg_advisory_unlock($1::int8)";
/// Waiting for the advisory lock is never cut short, whatever the role or database default is.
const NO_LOCK_TIMEOUT: &str = "SET lock_timeout = 0";
/// A long backfill or index build is never cut short by a role or database default either.
const NO_STATEMENT_TIMEOUT: &str = "SET statement_timeout = 0";
/// Whether a table (or index) of this name exists in the search path.
const RELATION_EXISTS: &str = "SELECT to_regclass(quote_ident($1::text)) IS NOT NULL";
const COLUMN_EXISTS: &str = "SELECT EXISTS (SELECT 1 FROM pg_attribute \
     WHERE attrelid = to_regclass(quote_ident($1::text)) AND attname = $2::text \
     AND attnum > 0 AND NOT attisdropped)";
const CONSTRAINT_EXISTS: &str = "SELECT EXISTS (SELECT 1 FROM pg_constraint \
     WHERE conrelid = to_regclass(quote_ident($1::text)) AND conname = $2::text)";
/// `true` valid, `false` left `INVALID` by a failed concurrent build, no row: no index of this name
/// on table `$2` (absent, or another relation holds the name).
const INDEX_VALID: &str = "SELECT indisvalid FROM pg_index \
     WHERE indexrelid = to_regclass(quote_ident($1::text)) \
     AND indrelid = to_regclass(quote_ident($2::text))";

/// The ledger table as a control table: `id text` primary key and `applied_at`.
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn ledger() -> Result<DdlOp, crate::IdentError> {
    let column = |name: &str, ty, default| -> Result<TableColumn, crate::IdentError> {
        Ok(TableColumn::Plain(ddl::Column {
            name: Ident::new(name)?,
            ty,
            not_null: true,
            default,
        }))
    };
    Ok(DdlOp::CreateControlTable(CreateControlTable {
        table: Ident::new(LEDGER_TABLE)?,
        columns: vec![
            column("id", ColumnType::Text, None)?,
            column(
                "applied_at",
                ColumnType::Timestamptz,
                Some(DefaultExpr::Now),
            )?,
        ],
        primary_key: PrimaryKey {
            name: Ident::new("zn_migration__id__pk")?,
            columns: vec![Ident::new("id")?],
        },
        checks: vec![],
        control_role: None,
    }))
}

/// What to do with one op of an entry applied op by op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Already in place: skip it.
    Skip,
    Run,
    /// A failed concurrent build left the index `INVALID`: drop it, then build it.
    Rebuild,
}

/// The owner connection that applies framework migrations; one per run, never shared.
pub struct Migrator {
    client: Owned,
    lock_timeout_ms: u32,
    lock_wait: LockWait,
    /// The `lock_timeout` of an op that cannot run in a transaction ([`Migrator::with_concurrent_lock`]).
    concurrent_lock: ConcurrentLock,
}

impl Migrator {
    /// Connects on the owner bounds ([`Limits::ADMIN`]: idle-in-transaction, client check, the
    /// settings read back once, the socket closed when the migrator is dropped) but without a
    /// statement timeout, since a DDL statement such as a concurrent index build may take as long
    /// as the table needs; every DDL statement run after [`Migrator::lock`] waits at most
    /// `lock_timeout_ms` for its table locks.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`, `ZN-S326`, `ZN-S328`.
    pub async fn connect(url: &str, lock_timeout_ms: u32) -> Result<Self, DbError> {
        let client = Bounded::new(&parse_config(url)?, Limits::ADMIN, "owner")
            .open()
            .await?;
        client.batch_execute(NO_STATEMENT_TIMEOUT).await?;
        Ok(Self {
            client,
            lock_timeout_ms,
            lock_wait: LockWait::DEFAULT,
            concurrent_lock: ConcurrentLock::DEFAULT,
        })
    }

    /// The longest [`Migrator::lock`] waits for another runner ([`LockWait::DEFAULT`] until set).
    #[must_use]
    pub const fn with_lock_wait(mut self, wait: LockWait) -> Self {
        self.lock_wait = wait;
        self
    }

    /// How long an op that cannot run in a transaction waits for its locks
    /// ([`ConcurrentLock::DEFAULT`] until set; see [`Migrator::apply_op`]).
    #[must_use]
    pub const fn with_concurrent_lock(mut self, lock: ConcurrentLock) -> Self {
        self.concurrent_lock = lock;
        self
    }

    /// Waits for [`MIGRATION_LOCK`] while another runner holds it, for at most the lock wait
    /// ([`Migrator::with_lock_wait`]), then sets the DDL `lock_timeout`. Held until
    /// [`Migrator::unlock`] or the connection ends. A wait longer than a few seconds is logged.
    ///
    /// The wait polls with short `pg_try_advisory_lock` statements (50 ms, doubling up to 1 s, each
    /// pause jittered) rather than one blocking `pg_advisory_lock`: a waiting statement holds a
    /// snapshot, and the holder's `CREATE INDEX CONCURRENTLY` waits for every older snapshot, so a
    /// blocking wait deadlocks.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S395` when the lock was still held when the wait ran out.
    pub async fn lock(&self) -> Result<(), DbError> {
        self.client.batch_execute(NO_LOCK_TIMEOUT).await?;
        let started = tokio::time::Instant::now();
        let deadline = started + self.lock_wait.get();
        let mut wait = LOCK_POLL_FIRST;
        let mut log_at = LOCK_LOG_AFTER;
        while self
            .flag(TRY_LOCK, vec![Value::Int(MIGRATION_LOCK)])
            .await?
            != Some(true)
        {
            let now = tokio::time::Instant::now();
            let waited = now.saturating_duration_since(started);
            if now >= deadline {
                return Err(DbError::MigrationLockBusy {
                    waited_ms: u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
                });
            }
            if waited >= log_at {
                tracing::warn!(
                    waited_s = waited.as_secs(),
                    limit_s = self.lock_wait.get().as_secs(),
                    "waiting for the framework migration lock held by another process \
                     (it gives up with ZN-S395 at the limit)"
                );
                log_at = waited + LOCK_LOG_EVERY;
            }
            let pause = (wait / 2 + jitter(wait / 2)).min(deadline - now);
            tokio::time::sleep(pause).await;
            wait = wait.saturating_mul(2).min(LOCK_POLL_MAX);
        }
        Ok(self
            .client
            .batch_execute(&ddl::set_lock_timeout(self.lock_timeout_ms))
            .await?)
    }

    /// # Errors
    /// `ZN-S321`.
    pub async fn unlock(&self) -> Result<(), DbError> {
        let st = stmt(UNLOCK, vec![Value::Int(MIGRATION_LOCK)]);
        execute(&self.client, &st).await.map(drop)
    }

    async fn flag(&self, sql: &str, params: Vec<Value>) -> Result<Option<bool>, DbError> {
        let rows = run(&self.client, &stmt(sql, params)).await?;
        Ok(match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Bool(b))) => Some(*b),
            _ => None,
        })
    }

    /// Creates the ledger when it does not exist yet; call under the lock.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn ensure_ledger(&self) -> Result<(), DbError> {
        if self.flag(LEDGER_EXISTS, vec![]).await? == Some(true) {
            return Ok(());
        }
        let op = ledger().map_err(|e| DbError::Decode(format!("ledger name: {e}")))?;
        Ok(self.client.batch_execute(&op.unit()).await?)
    }

    /// Ids of the applied migrations, sorted.
    ///
    /// # Errors
    /// `ZN-S321`, for example when the ledger does not exist.
    pub async fn applied(&self) -> Result<Vec<String>, DbError> {
        let rows = run(&self.client, &stmt(APPLIED, vec![])).await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| match r.into_iter().next() {
                Some(Some(Value::Text(id))) => Some(id),
                _ => None,
            })
            .collect())
    }

    /// Applies one entry and records it. When no op needs its own unit ([`DdlOp::own_unit`]), the
    /// ops and the record commit together, so a failure leaves nothing behind. Otherwise (a
    /// concurrent index, an id flip) the ops run one by one and the record comes last; a retry skips
    /// the ops already in place, or runs again the idempotent ones.
    ///
    /// # Errors
    /// `ZN-S321` from the first failing statement.
    pub async fn apply(&self, migration: &FrameworkMigration) -> Result<(), DbError> {
        self.apply_marked(migration).await.map_err(|f| f.error)
    }

    /// Whether `op` is already in place, from the catalog. Ops that are idempotent as rendered
    /// (defaults, `DROP NOT NULL`, validation, comments, `DROP INDEX ... IF EXISTS`, functions, an
    /// id flip) always
    /// run, and so does a constraint added with `replace`. A partial index is checked like an index.
    async fn step(&self, op: &DdlOp) -> Result<Step, DbError> {
        let text = |i: &Ident| Value::Text(i.as_str().to_owned());
        let present = match op {
            DdlOp::CreateTable(t) => Some(vec![text(&t.table)]),
            DdlOp::CreateControlTable(t) => Some(vec![text(&t.table)]),
            DdlOp::CreateLinkTable { table, .. } => Some(vec![text(table)]),
            DdlOp::AddColumn { table, column } => {
                let found = self
                    .flag(COLUMN_EXISTS, vec![text(table), text(&column.name)])
                    .await?;
                return Ok(skip_if(found));
            }
            DdlOp::AddForeignKey(fk) if !fk.replace => {
                let found = self
                    .flag(CONSTRAINT_EXISTS, vec![text(&fk.table), text(&fk.name)])
                    .await?;
                return Ok(skip_if(found));
            }
            DdlOp::AddCheck {
                table,
                check,
                replace: false,
            } => {
                let found = self
                    .flag(CONSTRAINT_EXISTS, vec![text(table), text(&check.name)])
                    .await?;
                return Ok(skip_if(found));
            }
            DdlOp::DropConstraint { table, name } => {
                let found = self
                    .flag(CONSTRAINT_EXISTS, vec![text(table), text(name)])
                    .await?;
                return Ok(if found == Some(true) {
                    Step::Run
                } else {
                    Step::Skip
                });
            }
            DdlOp::CreateIndex(index) | DdlOp::CreatePartialIndex(PartialIndex { index, .. }) => {
                let params = vec![text(&index.name), text(&index.table)];
                return match self.flag(INDEX_VALID, params).await? {
                    Some(true) => Ok(Step::Skip),
                    Some(false) => Ok(Step::Rebuild),
                    // `CREATE INDEX ... IF NOT EXISTS` would pass silently over another relation of
                    // the name (or an index of another table) and leave the index unbuilt.
                    None if self.flag(RELATION_EXISTS, vec![text(&index.name)]).await?
                        == Some(true) =>
                    {
                        Err(DbError::Query {
                            sqlstate: Some("42P07".to_owned()),
                            constraint: None,
                            message: format!(
                                "relation {} exists and is not an index of {}",
                                index.name.as_str(),
                                index.table.as_str()
                            ),
                        })
                    }
                    None => Ok(Step::Run),
                };
            }
            _ => None,
        };
        match present {
            Some(params) => Ok(skip_if(self.flag(RELATION_EXISTS, params).await?)),
            None => Ok(Step::Run),
        }
    }

    /// Applies one op unless it is already in place (from the catalog), as its own unit: the
    /// statements of an op that runs in a transaction commit together. A retry after a failure part
    /// way therefore resumes where it stopped, and an index a failed concurrent build left `INVALID`
    /// is dropped and built again. Returns whether the op ran. Call under [`Migrator::lock`].
    ///
    /// An op that cannot run in a transaction (and the drop of an `INVALID` index before it) waits
    /// for its locks up to the concurrent lock wait, set in its own round trip before it, and the DDL
    /// `lock_timeout` is set again in another after it, whether it succeeded or not: a `SET` sharing
    /// the op's simple query would make it one implicit transaction, which a concurrent build refuses.
    ///
    /// # Errors
    /// `ZN-S321` from the failing statement (`55P03` when its table locks were not granted within the
    /// lock timeout, or the concurrent lock wait: the op left nothing behind, or an `INVALID` index
    /// the retry drops, and may be tried again); the op's error comes first when putting the DDL
    /// `lock_timeout` back fails too.
    pub async fn apply_op(&self, op: &DdlOp) -> Result<bool, DbError> {
        let step = self.step(op).await?;
        if step == Step::Skip {
            return Ok(false);
        }
        if op.in_transaction() {
            self.run_op(op, step).await?;
            return Ok(true);
        }
        self.concurrent_lock_on(&concurrent_step(op)).await?;
        let ran = self.run_op(op, step).await;
        let restored = self.concurrent_lock_off().await;
        ran?;
        restored?;
        Ok(true)
    }

    /// Runs `op`, dropping its `INVALID` index first on [`Step::Rebuild`].
    async fn run_op(&self, op: &DdlOp, step: Step) -> Result<(), DbError> {
        if let (
            Step::Rebuild,
            DdlOp::CreateIndex(index) | DdlOp::CreatePartialIndex(PartialIndex { index, .. }),
        ) = (step, op)
        {
            let drop = DdlOp::DropIndex {
                name: index.name.clone(),
            };
            self.client.batch_execute(&drop.unit()).await?;
        }
        if let Err(e) = self.client.batch_execute(&op.unit()).await {
            // A unit of several statements opened its own transaction, which the error left
            // aborted; outside a transaction this only warns.
            let _ = self.client.batch_execute("ROLLBACK").await;
            return Err(e.into());
        }
        Ok(())
    }

    /// Takes [`MIGRATION_LOCK`] if no other runner holds it, without waiting: one
    /// `pg_try_advisory_lock`. `true` when taken (held until [`Migrator::unlock`] or the connection
    /// ends), `false` when another runner holds it. For an operator action that must not run
    /// during an install run and must not wait an unbounded time for one to end (CLAUDE.md rule
    /// 18): it refuses instead and the operator tries again (`zn tenant release`). It leaves the
    /// session's `lock_timeout` alone, since such an action runs no DDL.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn try_lock(&self) -> Result<bool, DbError> {
        Ok(self
            .flag(TRY_LOCK, vec![Value::Int(MIGRATION_LOCK)])
            .await?
            == Some(true))
    }

    // ── concurrent steps wait longer (decisions 5 "Concurrent steps wait longer") ──

    /// Sets the concurrent lock wait as the session's `lock_timeout`: one simple query of its own,
    /// counted like a statement. Logs `step` and the wait once, since the step may now wait minutes
    /// for an older transaction where every other DDL step gives up after seconds.
    pub(crate) async fn concurrent_lock_on(&self, step: &str) -> Result<(), DbError> {
        tracing::info!(
            step,
            lock_wait_ms = self.concurrent_lock.millis(),
            "a concurrent DDL step starts; it waits for older transactions up to \
             ZN_INSTALL_CONCURRENT_LOCK_MS"
        );
        self.set_lock_timeout(self.concurrent_lock.millis()).await
    }

    /// Puts the DDL `lock_timeout` back: one simple query of its own, counted like a statement.
    pub(crate) async fn concurrent_lock_off(&self) -> Result<(), DbError> {
        self.set_lock_timeout(self.lock_timeout_ms).await
    }

    async fn set_lock_timeout(&self, millis: u32) -> Result<(), DbError> {
        let _sent = crate::meter::send(1);
        Ok(self
            .client
            .batch_execute(&ddl::set_lock_timeout(millis))
            .await?)
    }

    // ── which op of an entry failed (rev96 NIT R-mig2) ──

    /// [`Migrator::apply`], saying whether the op that failed is a concurrent step, so a runner
    /// gives only those the shorter retry policy (zn-server's `apply_locked`, like zn-install's
    /// per-step `Retry::for_step`). An entry of in-transaction ops never fails concurrent.
    ///
    /// # Errors
    /// `ZN-S321` from the first failing statement, marked.
    pub async fn apply_marked(&self, migration: &FrameworkMigration) -> Result<(), ApplyFailure> {
        let plain = |error: DbError| ApplyFailure {
            error,
            concurrent: false,
        };
        let record = stmt(RECORD, vec![Value::Text(migration.id.to_owned())]);
        // An entry holding a concurrent step or an id flip applies op by op ([`DdlOp::own_unit`]).
        if !migration.ops.iter().any(DdlOp::own_unit) {
            self.client
                .batch_execute("BEGIN")
                .await
                .map_err(|e| plain(e.into()))?;
            let done = async {
                for op in &migration.ops {
                    for statement in op.statements() {
                        self.client.batch_execute(&statement).await?;
                    }
                }
                execute(&self.client, &record).await?;
                self.client.batch_execute("COMMIT").await?;
                Ok::<(), DbError>(())
            }
            .await;
            if done.is_err() {
                // The first error already aborted the transaction; this ends it.
                let _ = self.client.batch_execute("ROLLBACK").await;
            }
            return done.map_err(plain);
        }
        for op in &migration.ops {
            self.apply_op(op).await.map_err(|error| ApplyFailure {
                error,
                concurrent: !op.in_transaction(),
            })?;
        }
        execute(&self.client, &record)
            .await
            .map(drop)
            .map_err(plain)
    }
}

/// A framework entry that failed ([`Migrator::apply_marked`]): the error, and whether it came from a
/// step that cannot run in a transaction (a concurrent index build or drop, a detach, its finish).
#[derive(Debug)]
pub struct ApplyFailure {
    /// The first failing statement's error (`ZN-S321`).
    pub error: DbError,
    /// Whether the op that failed cannot run in a transaction: its try may have waited the whole
    /// concurrent lock wait, so a runner gives it the shorter policy (`Retry::for_step`).
    pub concurrent: bool,
}

fn skip_if(found: Option<bool>) -> Step {
    if found == Some(true) {
        Step::Skip
    } else {
        Step::Run
    }
}

/// What a concurrent step does and to which object, for its log line.
fn concurrent_step(op: &DdlOp) -> String {
    match op {
        DdlOp::CreateIndex(index) | DdlOp::CreatePartialIndex(PartialIndex { index, .. }) => {
            format!("building index {}", index.name.as_str())
        }
        DdlOp::DropIndex { name } => format!("dropping index {}", name.as_str()),
        DdlOp::DetachPartition { partition, .. } => {
            format!("detaching partition {}", partition.as_str())
        }
        DdlOp::FinalizeDetach { partition, .. } => {
            format!("finishing the detach of {}", partition.as_str())
        }
        _ => "a concurrent step".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ledger_is_a_control_table() {
        let op = ledger().map_err(|e| e.to_string());
        let statements = op.map(|o| o.statements());
        assert_eq!(
            statements,
            Ok(vec![
                "CREATE TABLE \"zn_migration\" (\n  \"id\" text NOT NULL,\n  \
                 \"applied_at\" timestamptz NOT NULL DEFAULT now(),\n  \
                 CONSTRAINT \"zn_migration__id__pk\" PRIMARY KEY (\"id\")\n)"
                    .to_owned(),
                "REVOKE ALL ON \"zn_migration\" FROM PUBLIC".to_owned(),
                "COMMENT ON TABLE \"zn_migration\" IS 'znova control table'".to_owned(),
            ])
        );
    }

    #[test]
    fn only_a_found_object_is_skipped() {
        assert_eq!(skip_if(Some(true)), Step::Skip);
        assert_eq!(skip_if(Some(false)), Step::Run);
        assert_eq!(skip_if(None), Step::Run);
    }

    #[test]
    fn a_concurrent_step_is_named_with_its_object_in_its_log_line() {
        let name = |s: &str| Ident::new(s).map_err(|e| e.to_string());
        let (Ok(index), Ok(parent), Ok(part)) = (name("t__a__ix"), name("t"), name("t_p203001"))
        else {
            panic!("valid names");
        };
        let build = DdlOp::CreateIndex(ddl::Index {
            name: index.clone(),
            table: parent.clone(),
            columns: vec![],
            unique: false,
            desc_nulls_last: vec![],
        });
        assert_eq!(concurrent_step(&build), "building index t__a__ix");
        assert_eq!(
            concurrent_step(&DdlOp::DropIndex { name: index }),
            "dropping index t__a__ix"
        );
        let detach = DdlOp::DetachPartition {
            parent: parent.clone(),
            partition: part.clone(),
        };
        assert_eq!(concurrent_step(&detach), "detaching partition t_p203001");
        let finish = DdlOp::FinalizeDetach {
            parent,
            partition: part,
        };
        assert_eq!(
            concurrent_step(&finish),
            "finishing the detach of t_p203001"
        );
        assert_eq!(
            concurrent_step(
                &ledger()
                    .map_err(|e| e.to_string())
                    .unwrap_or_else(|e| panic!("{e}"))
            ),
            "a concurrent step"
        );
    }
}

// Appended: other server instances, for a start that migrates.
mod instances;
pub use instances::{OLDER_SERVER_APPLICATION, SERVER_APPLICATION, Seen};

// Appended: time partitions on the owner connection (docs/decisions.md 7.7).
mod partitions;
pub use partitions::{Due, Report, Work};

// Appended: the columns a run made nullable, for servers of the release before it (docs/decisions.md
// section 3 "A field made optional during a rolling deploy").
mod relaxed;
pub use relaxed::{
    GUARD_ARGS, GUARD_FUNCTION, GUARD_STATE, MAX_RELAXED_LIMIT, Mark, NewRelease,
    RELAXED_MARK_TABLE, RELAXED_TABLE, RelaxedColumn, RelaxedPage, relaxed_guard, relaxed_tables,
};

// Appended: the audit log's heads and anchors on the owner connection (docs/decisions.md 7.7 slice 2).
mod audit;
pub use audit::AUDIT_TENANT_PAGE;

// Appended: the duplicates a numbered field's unique index refuses (docs/decisions.md 7.17 part 4, #573).
mod numbered;

// Appended: the install's hold on delete jobs (docs/decisions.md 5 "The install waits for delete
// jobs").
mod cascade;
pub use cascade::Poll;
