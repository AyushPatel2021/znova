//! Partition work on the owner connection, under the migration lock (docs/decisions.md 7.7 "Slice
//! 1: time partitions", section 8 "Partition maintenance"): every install run and `zn maintain`
//! call [`Migrator::partitions`].
//!
//! In order, for every declared table ([`crate::partition::TABLES`]):
//!
//! 1. a pending detach (a `DETACH ... CONCURRENTLY` a lock wait or a crash stopped) is finished with
//!    `FINALIZE`, and the table it leaves is dropped;
//! 2. every declared index missing on the parent is made `ON ONLY` the parent;
//! 3. the partitions of the current month and the next [`Ahead`] months that are missing are made,
//!    each in one transaction ([`crate::partition::Partition`]);
//! 4. every declared index missing on an older partition is built `CONCURRENTLY` (an invalid one
//!    left by a failed build is dropped first) and attached to the parent's;
//! 5. with a retention ([`Work::keep`], `zn maintain` only), every partition wholly past it is
//!    detached `CONCURRENTLY`, oldest first and one at a time, then dropped; a detached table of
//!    the parent's (a crash between the detach and the drop) past it is dropped too.
//!
//! The state is read in one catalog statement, plus one for the indexes when the table declares
//! some, so a run with nothing to do sends one or two statements and no DDL. Every step is safe to
//! run again.

use std::collections::{BTreeMap, BTreeSet};

use super::Migrator;
use crate::control::stmt;
use crate::db::run;
use crate::ddl::{AppRole, DdlOp, Index};
use crate::error::DbError;
use crate::partition::{Ahead, KeepMonths, Month, PartitionError, Table};
use crate::query::Value;

/// Every declared table's state: its kind (`p` partitioned), its partitions with whether each is
/// detach pending and whether it is the DEFAULT partition, and plain tables named like its
/// partitions (`orphan`: detached and not yet dropped).
const STATE: &str = "SELECT t.name, p.relkind::text, c.relname::text, i.inhdetachpending, \
     c.oid = pt.partdefid, false \
     FROM jsonb_array_elements_text($1::jsonb) AS t(name) \
     LEFT JOIN pg_catalog.pg_class AS p ON p.oid = to_regclass(quote_ident(t.name)) \
     LEFT JOIN pg_catalog.pg_partitioned_table AS pt ON pt.partrelid = p.oid \
     LEFT JOIN pg_catalog.pg_inherits AS i ON i.inhparent = p.oid \
     LEFT JOIN pg_catalog.pg_class AS c ON c.oid = i.inhrelid \
     UNION ALL \
     SELECT t.name, NULL, c.relname::text, false, false, true \
     FROM jsonb_array_elements_text($1::jsonb) AS t(name) \
     JOIN pg_catalog.pg_class AS c \
     ON c.relnamespace = pg_catalog.to_regnamespace(pg_catalog.current_schema()) \
     AND c.relkind = 'r' AND NOT c.relispartition \
     AND c.relname::text ~ ('^' || t.name || '_p[0-9]{6}$')";

/// For each `[index, table]` pair whose index name exists: whether it is valid, whether it is an
/// index of that table, and whether it is attached to a parent index.
const INDEXES: &str = "SELECT t.pair->>0, x.indisvalid, \
     x.indrelid = to_regclass(quote_ident(t.pair->>1)), \
     EXISTS (SELECT 1 FROM pg_catalog.pg_inherits AS h WHERE h.inhrelid = c.oid) \
     FROM jsonb_array_elements($1::jsonb) AS t(pair) \
     JOIN pg_catalog.pg_class AS c ON c.oid = to_regclass(quote_ident(t.pair->>0)) \
     LEFT JOIN pg_catalog.pg_index AS x ON x.indexrelid = c.oid";

/// What one partition run is asked to do.
#[derive(Debug, Clone, Copy)]
pub struct Work<'a> {
    /// The partitioned tables ([`crate::partition::TABLES`]).
    pub tables: &'a [Table],
    /// The application role every partition revokes all rights from.
    pub app_role: &'a AppRole,
    /// How many months after the current one get a partition.
    pub ahead: Ahead,
    /// The current month.
    pub now: Month,
    /// The retention of each table that drops its old partitions (`zn maintain`), by table name;
    /// empty in an install run, which drops nothing but what a pending detach left.
    pub keep: &'a [(&'a str, KeepMonths)],
}

/// What a partition run did, by object name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Partitions whose pending detach was finished (then dropped).
    pub finalized: Vec<String>,
    pub made: Vec<String>,
    /// Indexes built or attached (on the parent or a partition).
    pub indexed: Vec<String>,
    pub detached: Vec<String>,
    pub dropped: Vec<String>,
}

impl Report {
    /// Whether the run changed nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.finalized.is_empty()
            && self.made.is_empty()
            && self.indexed.is_empty()
            && self.detached.is_empty()
            && self.dropped.is_empty()
    }
}

/// One declared table as the catalog holds it.
#[derive(Debug, Default, Clone)]
struct Found {
    exists: bool,
    partitioned: bool,
    default: Option<String>,
    attached: BTreeSet<Month>,
    pending: BTreeSet<Month>,
    orphans: BTreeSet<Month>,
    unnamed: Option<String>,
}

/// An index as the catalog holds it.
#[derive(Debug, Clone, Copy)]
struct IndexState {
    valid: bool,
    on_table: bool,
    attached: bool,
}

impl Migrator {
    /// The partition run of `work` (see the module docs); call under [`Migrator::lock`]. What was
    /// done goes into `report` as it happens, so a failure part way still reports the steps
    /// before it, which stay done.
    ///
    /// # Errors
    /// `ZN-M151` for a wrong declaration, `ZN-M153` when the database does not hold a table as
    /// declared, `ZN-M154` naming the step that failed, `ZN-M155` when the catalog cannot be read.
    pub async fn partitions(
        &self,
        work: &Work<'_>,
        report: &mut Report,
    ) -> Result<(), PartitionError> {
        if work.tables.is_empty() {
            return Ok(());
        }
        for table in work.tables {
            table.check()?;
        }
        let names: Vec<&str> = work.tables.iter().map(|t| t.name).collect();
        let rows = run(
            &self.client,
            &stmt(STATE, vec![Value::Json(serde_json::json!(names))]),
        )
        .await
        .map_err(PartitionError::Catalog)?;
        let found = found(rows, work.tables)?;
        let indexes = self.index_states(work.tables, &found).await?;
        let missing = Found::default();
        for table in work.tables {
            let f = found.get(table.name).unwrap_or(&missing);
            self.table(table, f, &indexes, work, report).await?;
        }
        Ok(())
    }

    /// The state of every declared index: on each parent and on each attached partition.
    async fn index_states(
        &self,
        tables: &[Table],
        found: &BTreeMap<&str, Found>,
    ) -> Result<BTreeMap<String, IndexState>, PartitionError> {
        let mut pairs: Vec<[String; 2]> = Vec::new();
        for table in tables {
            let Some(f) = found.get(table.name) else {
                continue;
            };
            for index in table.indexes {
                pairs.push([index.name.to_owned(), table.name.to_owned()]);
                for month in &f.attached {
                    pairs.push([
                        Table::index_name(index, *month),
                        table.partition_name(*month),
                    ]);
                }
            }
        }
        if pairs.is_empty() {
            return Ok(BTreeMap::new());
        }
        let rows = run(
            &self.client,
            &stmt(INDEXES, vec![Value::Json(serde_json::json!(pairs))]),
        )
        .await
        .map_err(PartitionError::Catalog)?;
        let mut out = BTreeMap::new();
        for row in rows {
            let mut cells = row.into_iter();
            let (Some(Some(Value::Text(name))), valid, on_table, Some(Some(Value::Bool(attached)))) =
                (cells.next(), cells.next(), cells.next(), cells.next())
            else {
                return Err(catalog("an index row"));
            };
            let flag = |cell: Option<Option<Value>>| match cell {
                Some(Some(Value::Bool(b))) => Ok(Some(b)),
                Some(None) => Ok(None),
                _ => Err(catalog("an index flag")),
            };
            let (Some(valid), Some(on_table)) = (flag(valid)?, flag(on_table)?) else {
                return Err(PartitionError::Shape {
                    table: name.clone(),
                    why: "a relation holds the name of an index and is not an index".to_owned(),
                });
            };
            out.insert(
                name,
                IndexState {
                    valid,
                    on_table,
                    attached,
                },
            );
        }
        Ok(out)
    }

    async fn table(
        &self,
        table: &Table,
        f: &Found,
        indexes: &BTreeMap<String, IndexState>,
        work: &Work<'_>,
        report: &mut Report,
    ) -> Result<(), PartitionError> {
        let name = table.name;
        if !f.exists {
            return Err(PartitionError::shape(
                name,
                "it does not exist (its framework migration has not run)",
            ));
        }
        if !f.partitioned {
            return Err(PartitionError::shape(name, "it is not partitioned"));
        }
        if let Some(default) = &f.default {
            return Err(PartitionError::shape(
                name,
                format!(
                    "{default} is a DEFAULT partition, which znova never uses (docs/decisions.md \
                     section 8): detach and move its rows, then run again"
                ),
            ));
        }
        if let Some(other) = &f.unnamed {
            return Err(PartitionError::shape(
                name,
                format!("partition {other} is not named {name}_pYYYYMM"),
            ));
        }
        // 1. A pending detach first: only one may be pending per parent.
        for month in &f.pending {
            let partition = table.ident(&table.partition_name(*month))?;
            self.alone(
                name,
                "finishing a pending detach",
                &DdlOp::FinalizeDetach {
                    parent: table.ident(name)?,
                    partition: partition.clone(),
                },
            )
            .await?;
            report.finalized.push(partition.as_str().to_owned());
            self.drop_detached(table, *month, report).await?;
        }
        // 2. The parent's indexes, so a partition attached below joins them at once.
        self.parent_indexes(table, indexes, report).await?;
        // 3. The partitions ahead.
        for step in 0..=work.ahead.get() {
            let month = work.now.plus(step);
            if f.attached.contains(&month) {
                continue;
            }
            let partition = table.partition_name(month);
            if f.orphans.contains(&month) || f.pending.contains(&month) {
                return Err(PartitionError::shape(
                    name,
                    format!(
                        "{partition} exists and is not attached: a detached table holds the name \
                         of a partition to make; drop or rename it, then run again"
                    ),
                ));
            }
            self.alone(
                name,
                "making a partition",
                &table.partition(month, work.app_role)?,
            )
            .await?;
            report.made.push(partition);
        }
        let keep = work.keep.iter().find(|(t, _)| *t == name).map(|(_, k)| *k);
        let cutoff = keep.map(|k| work.now.minus(k.get()));
        let expired = |m: &Month| cutoff.is_some_and(|c| *m < c);
        // 4. Each older partition's indexes, but on partitions about to be dropped.
        for month in f.attached.iter().filter(|m| !expired(m)) {
            self.partition_indexes(table, *month, indexes, report)
                .await?;
        }
        // 5. Past the retention, oldest first, one at a time.
        for month in f.attached.iter().filter(|m| expired(m)) {
            let partition = table.ident(&table.partition_name(*month))?;
            self.alone(
                name,
                "detaching an expired partition",
                &DdlOp::DetachPartition {
                    parent: table.ident(name)?,
                    partition: partition.clone(),
                },
            )
            .await?;
            report.detached.push(partition.as_str().to_owned());
            self.drop_detached(table, *month, report).await?;
        }
        for month in f.orphans.iter().filter(|m| expired(m)) {
            self.drop_detached(table, *month, report).await?;
        }
        Ok(())
    }

    /// Makes every declared index missing on the parent `ON ONLY` it.
    async fn parent_indexes(
        &self,
        table: &Table,
        indexes: &BTreeMap<String, IndexState>,
        report: &mut Report,
    ) -> Result<(), PartitionError> {
        for index in table.indexes {
            match indexes.get(index.name) {
                Some(s) if s.on_table => continue,
                Some(_) => {
                    return Err(PartitionError::shape(
                        table.name,
                        format!("{} names an index of another table", index.name),
                    ));
                }
                None => {}
            }
            let op = DdlOp::IndexOnParent(index_of(table, index, table.name, index.name)?);
            self.alone(table.name, "making an index on the parent", &op)
                .await?;
            report.indexed.push(index.name.to_owned());
        }
        Ok(())
    }

    /// Builds every declared index missing on the partition of `month` and attaches it.
    async fn partition_indexes(
        &self,
        table: &Table,
        month: Month,
        indexes: &BTreeMap<String, IndexState>,
        report: &mut Report,
    ) -> Result<(), PartitionError> {
        let partition = table.partition_name(month);
        for index in table.indexes {
            let own = Table::index_name(index, month);
            let state = indexes.get(&own).copied();
            if state.is_some_and(|s| !s.on_table) {
                return Err(PartitionError::shape(
                    table.name,
                    format!("{own} names an index of another table than {partition}"),
                ));
            }
            let build = index_of(table, index, &partition, &own)?;
            if state.is_some_and(|s| !s.valid) {
                let drop = DdlOp::DropIndex {
                    name: build.name.clone(),
                };
                self.alone(table.name, "dropping an invalid partition index", &drop)
                    .await?;
            }
            if state.is_none_or(|s| !s.valid) {
                self.alone(
                    table.name,
                    "building a partition index",
                    &DdlOp::CreateIndex(build),
                )
                .await?;
            }
            if state.is_none_or(|s| !s.valid || !s.attached) {
                let op = DdlOp::AttachIndex {
                    index: table.ident(index.name)?,
                    partition_index: table.ident(&own)?,
                };
                self.alone(table.name, "attaching a partition index", &op)
                    .await?;
                report.indexed.push(own);
            }
        }
        Ok(())
    }

    async fn drop_detached(
        &self,
        table: &Table,
        month: Month,
        report: &mut Report,
    ) -> Result<(), PartitionError> {
        let partition = table.ident(&table.partition_name(month))?;
        self.alone(
            table.name,
            "dropping a detached partition",
            &DdlOp::DropDetached {
                table: partition.clone(),
            },
        )
        .await?;
        report.dropped.push(partition.as_str().to_owned());
        Ok(())
    }

    /// Runs `op` as its own unit (its statements in one transaction, or one statement alone).
    async fn alone(&self, table: &str, step: &str, op: &DdlOp) -> Result<(), PartitionError> {
        // One simple-protocol round trip, counted like a statement.
        let _sent = crate::meter::send(1);
        if let Err(e) = self.client.batch_execute(&op.unit()).await {
            // A unit of several statements opened its own transaction, which the error left
            // aborted; outside a transaction this only warns.
            let _ = self.client.batch_execute("ROLLBACK").await;
            return Err(PartitionError::Step {
                table: table.to_owned(),
                step: step.to_owned(),
                error: DbError::from(e),
            });
        }
        Ok(())
    }
}

fn catalog(what: &str) -> PartitionError {
    PartitionError::Catalog(DbError::Decode(format!("partition catalog: {what}")))
}

/// The declared `index` as an [`Index`] named `name` on `on`.
fn index_of(
    table: &Table,
    index: &crate::partition::TableIndex,
    on: &str,
    name: &str,
) -> Result<Index, PartitionError> {
    Ok(Index {
        name: table.ident(name)?,
        table: table.ident(on)?,
        columns: index
            .columns
            .iter()
            .map(|c| table.ident(c))
            .collect::<Result<_, _>>()?,
        unique: index.unique,
        desc_nulls_last: vec![],
    })
}

/// The state rows read into one [`Found`] per declared table.
fn found(
    rows: Vec<crate::Row>,
    tables: &[Table],
) -> Result<BTreeMap<&'static str, Found>, PartitionError> {
    let mut out: BTreeMap<&'static str, Found> = BTreeMap::new();
    for row in rows {
        let mut cells = row.into_iter();
        let (Some(Some(Value::Text(parent))), kind, child, pending, default, orphan) = (
            cells.next(),
            cells.next(),
            cells.next(),
            cells.next(),
            cells.next(),
            cells.next(),
        ) else {
            return Err(catalog("a table row"));
        };
        let Some(table) = tables.iter().find(|t| t.name == parent) else {
            return Err(catalog("a table not asked for"));
        };
        let yes = |cell: Option<Option<Value>>| matches!(cell, Some(Some(Value::Bool(true))));
        let f = out.entry(table.name).or_default();
        let child = match child {
            Some(Some(Value::Text(c))) => Some(c),
            Some(None) => None,
            _ => return Err(catalog("a partition name")),
        };
        if yes(orphan) {
            if let Some(month) = child
                .as_deref()
                .and_then(|c| Month::of_partition(table.name, c))
            {
                f.orphans.insert(month);
            }
            continue;
        }
        if let Some(Some(Value::Text(kind))) = kind {
            f.exists = true;
            f.partitioned = kind == "p";
        }
        let Some(child) = child else {
            continue;
        };
        if yes(default) {
            f.default = Some(child);
            continue;
        }
        match Month::of_partition(table.name, &child) {
            Some(month) if yes(pending) => {
                f.pending.insert(month);
            }
            Some(month) => {
                f.attached.insert(month);
            }
            None => f.unnamed = Some(child),
        }
    }
    Ok(out)
}
