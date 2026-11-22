//! The owner connection that applies framework migrations (`docs/decisions.md` section 7.1): the
//! advisory lock, the `zn_migration` ledger, and applying entries.
//!
//! An entry whose ops all run in a transaction commits with its record. An entry holding a concurrent
//! index runs op by op and records itself last, so a failure part way leaves earlier ops applied; the
//! retry therefore skips every op that is already in place and drops an index a failed concurrent
//! build left `INVALID` before building it again.

use tokio_postgres::Client;

use super::{LEDGER_TABLE, stmt};
use crate::db::{execute, open, parse_config, run};
use crate::ddl::{
    self, ColumnType, CreateControlTable, DdlOp, DefaultExpr, FrameworkMigration, PrimaryKey,
    TableColumn,
};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::Value;

/// The advisory lock that serialises framework migrations across server processes.
pub const MIGRATION_LOCK: i64 = 0x7a6e_5f6d_6967_7261;

const LEDGER_EXISTS: &str = "SELECT to_regclass('\"zn_migration\"') IS NOT NULL";
const APPLIED: &str = "SELECT \"id\" FROM \"zn_migration\" ORDER BY \"id\"";
const RECORD: &str = "INSERT INTO \"zn_migration\" (\"id\") VALUES ($1::text)";
const LOCK: &str = "SELECT pg_advisory_lock($1::int8)";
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
/// `true` valid, `false` left `INVALID` by a failed concurrent build, no row: absent.
const INDEX_VALID: &str =
    "SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass(quote_ident($1::text))";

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
    client: Client,
    lock_timeout_ms: u32,
}

impl Migrator {
    /// Connects without a statement timeout; every DDL statement run after [`Migrator::lock`] waits at
    /// most `lock_timeout_ms` for its table locks.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`.
    pub async fn connect(url: &str, lock_timeout_ms: u32) -> Result<Self, DbError> {
        let client = open(&parse_config(url)?).await?;
        client.batch_execute(NO_STATEMENT_TIMEOUT).await?;
        Ok(Self {
            client,
            lock_timeout_ms,
        })
    }

    /// Waits for [`MIGRATION_LOCK`] as long as another runner holds it, then sets the DDL
    /// `lock_timeout`. Held until [`Migrator::unlock`] or the connection ends.
    ///
    /// # Errors
    /// `ZN-S321`.
    pub async fn lock(&self) -> Result<(), DbError> {
        self.client.batch_execute(NO_LOCK_TIMEOUT).await?;
        let st = stmt(LOCK, vec![Value::Int(MIGRATION_LOCK)]);
        execute(&self.client, &st).await?;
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

    /// Applies one entry and records it. When every op may run in a transaction, the ops and the
    /// record commit together, so a failure leaves nothing behind. Otherwise (a concurrent index) the
    /// ops run one by one and the record comes last; a retry skips the ops already in place.
    ///
    /// # Errors
    /// `ZN-S321` from the first failing statement.
    pub async fn apply(&self, migration: &FrameworkMigration) -> Result<(), DbError> {
        let record = stmt(RECORD, vec![Value::Text(migration.id.to_owned())]);
        if migration.ops.iter().all(DdlOp::in_transaction) {
            self.client.batch_execute("BEGIN").await?;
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
            return done;
        }
        for op in &migration.ops {
            let step = self.step(op).await?;
            if step == Step::Skip {
                continue;
            }
            if let (Step::Rebuild, DdlOp::CreateIndex(index)) = (step, op) {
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
        }
        execute(&self.client, &record).await.map(drop)
    }

    /// Whether `op` is already in place, from the catalog. Ops that are idempotent as rendered
    /// (defaults, `DROP NOT NULL`, validation, comments, `DROP INDEX ... IF EXISTS`) always run, and
    /// so does a constraint added with `replace`.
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
            DdlOp::CreateIndex(index) => {
                return Ok(
                    match self.flag(INDEX_VALID, vec![text(&index.name)]).await? {
                        Some(true) => Step::Skip,
                        Some(false) => Step::Rebuild,
                        None => Step::Run,
                    },
                );
            }
            _ => None,
        };
        match present {
            Some(params) => Ok(skip_if(self.flag(RELATION_EXISTS, params).await?)),
            None => Ok(Step::Run),
        }
    }
}

fn skip_if(found: Option<bool>) -> Step {
    if found == Some(true) {
        Step::Skip
    } else {
        Step::Run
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
            ])
        );
    }

    #[test]
    fn only_a_found_object_is_skipped() {
        assert_eq!(skip_if(Some(true)), Step::Skip);
        assert_eq!(skip_if(Some(false)), Step::Run);
        assert_eq!(skip_if(None), Step::Run);
    }
}
