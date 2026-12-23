//! Partition work on the owner connection, under the migration lock (docs/decisions.md 7.7 "Slice
//! 1: time partitions", section 8 "Partition maintenance"): every install run and `zn maintain`
//! call [`Migrator::partitions`].
//!
//! The whole run is bounded by [`Work::statement`] (`ZN_PARTITION_STATEMENT_MS`, set for the session
//! and put back to none at the end), but for `CREATE INDEX CONCURRENTLY`, which takes as long as its
//! partition needs and blocks no writer. The steps that cannot run in a transaction (the build, a
//! concurrent drop, `DETACH ... CONCURRENTLY` and `FINALIZE`) wait for their locks up to the
//! concurrent lock wait (`ZN_INSTALL_CONCURRENT_LOCK_MS`), not the DDL `lock_timeout`: they wait
//! for every older snapshot while holding only `SHARE UPDATE EXCLUSIVE` (a detach's end and
//! `FINALIZE` take `ACCESS EXCLUSIVE` on the partition alone). Every step but the build still stops
//! at the statement timeout, so its wait is the lesser of the two (`57014` past the statement
//! timeout). In order:
//!
//! 1. for every declared table ([`crate::partition::TABLES`]) first, the partitions of the current
//!    month and the next [`Ahead`] months that are missing are made, each in one transaction
//!    ([`crate::partition::Partition`]), so nothing below (a detach that cannot finish, an index
//!    that cannot be built) ever keeps next month from being made;
//! 2. then for each table on its own:
//!    - a pending detach (a `DETACH ... CONCURRENTLY` a lock wait or a crash stopped) is finished
//!      with `FINALIZE`; the table it leaves is dropped only once past the run's retention;
//!    - every declared index missing on the parent is made `ON ONLY` it, under the short lock wait
//!      [`Work::parent_lock`] with a few tries ([`PARENT_INDEX_TRIES`]), so a writer waits at most
//!      that wait per try;
//!    - every declared index missing on a partition is built `CONCURRENTLY` (an invalid one left by
//!      a failed build is dropped first) and attached; while the parent's index is not valid, on
//!      the partitions about to expire as well, so the parent's index ends valid;
//!    - with a retention ([`Work::keep`], `zn maintain` only), every partition wholly past it is
//!      detached `CONCURRENTLY` and dropped, and every detached table of the parent's past it (a
//!      finished pending detach, a crash between a detach and its drop) is dropped, all oldest
//!      first and one at a time.
//!
//! A step that fails is put in [`Report::failed`] and the run goes on with the next one, so one
//! table's trouble never stops another's; a later step of a table that needs a failed one (the
//! partition indexes of a parent index that could not be made, the newer expired months after a
//! failed detach) waits for the next run. While a parent's index is not valid, a table whose index
//! step failed expires nothing in that run. The timeout `SET`, the state read and the index read
//! (when the tables declare indexes) go out together in one round trip, so a run with nothing to
//! do sends four statements in two round trips (the last one puts the timeout back) and no DDL.
//! Every step is safe to run again.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::{Migrator, NO_STATEMENT_TIMEOUT};
use crate::control::stmt;
use crate::db::{jitter, run};
use crate::ddl::{AppRole, DdlOp, Index};
use crate::error::DbError;
use crate::partition::{
    Ahead, KeepMonths, MARKER, Month, PartitionError, StatementLimit, Table, TableIndex,
};
use crate::query::Value;

/// Every declared table's state: its kind (`p` partitioned), its partitions with whether each is
/// detach pending and whether it is the DEFAULT partition, and plain tables named like its
/// partitions (detached and not yet dropped), each with whether it carries the partition mark
/// (`$2`).
const STATE: &str = "SELECT t.name, p.relkind::text, c.relname::text, i.inhdetachpending, \
     c.oid = pt.partdefid, false, false \
     FROM jsonb_array_elements_text($1::jsonb) AS t(name) \
     LEFT JOIN pg_catalog.pg_class AS p ON p.oid = to_regclass(quote_ident(t.name)) \
     LEFT JOIN pg_catalog.pg_partitioned_table AS pt ON pt.partrelid = p.oid \
     LEFT JOIN pg_catalog.pg_inherits AS i ON i.inhparent = p.oid \
     LEFT JOIN pg_catalog.pg_class AS c ON c.oid = i.inhrelid \
     UNION ALL \
     SELECT t.name, NULL, c.relname::text, false, false, true, \
     pg_catalog.obj_description(c.oid, 'pg_class') IS NOT DISTINCT FROM $2::text \
     FROM jsonb_array_elements_text($1::jsonb) AS t(name) \
     JOIN pg_catalog.pg_class AS c \
     ON c.relnamespace = pg_catalog.to_regnamespace(pg_catalog.current_schema()) \
     AND c.relkind = 'r' AND NOT c.relispartition \
     AND c.relname::text ~ ('^' || t.name || '_p[0-9]{6}$')";

/// For each declared `[index, parent]` pair, every relation named like the index or like it with a
/// partition's `_pYYYYMM`: the pair, its name, whether it is a valid index (null: not an index), the
/// table it indexes, and whether it is attached to a parent index. It needs nothing from
/// [`STATE`], so both go out in one round trip.
const INDEXES: &str = "SELECT t.pair->>0, t.pair->>1, c.relname::text, x.indisvalid, \
     r.relname::text, \
     EXISTS (SELECT 1 FROM pg_catalog.pg_inherits AS h WHERE h.inhrelid = c.oid) \
     FROM jsonb_array_elements($1::jsonb) AS t(pair) \
     JOIN pg_catalog.pg_class AS c \
     ON c.relnamespace = pg_catalog.to_regnamespace(pg_catalog.current_schema()) \
     AND (c.relname::text = t.pair->>0 OR c.relname::text ~ ('^' || (t.pair->>0) || '_p[0-9]{6}$')) \
     LEFT JOIN pg_catalog.pg_index AS x ON x.indexrelid = c.oid \
     LEFT JOIN pg_catalog.pg_class AS r ON r.oid = x.indrelid";

/// How many times one run tries to make an index `ON ONLY` a parent, each under the short lock
/// wait: the build waits behind every open writer of the parent and every writer arriving after it
/// waits behind the build, so it never waits long; four tries spread over about 1.5 s of pauses
/// ride out a burst of writes, and a parent busier than that gets the index at the next run
/// (docs/decisions.md 7.7 "As built").
pub const PARENT_INDEX_TRIES: u32 = 4;
/// The pause before the second try, doubled before each later one and jittered by half.
const PARENT_INDEX_PAUSE: Duration = Duration::from_millis(200);
/// The SQLSTATE of a lock wait past `lock_timeout`.
const LOCK_NOT_AVAILABLE: &str = "55P03";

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
    /// empty in an install run, which drops nothing.
    pub keep: &'a [(&'a str, KeepMonths)],
    /// How long each try of `CREATE INDEX ON ONLY` a parent waits for its lock
    /// (`ZN_INSTALL_PAGE_LOCK_MS`): writers queue behind it for at most this.
    pub parent_lock: Duration,
    /// The statement timeout of the run (`ZN_PARTITION_STATEMENT_MS`).
    pub statement: StatementLimit,
}

/// What a partition run did, by object name, in the order it did it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Partitions whose pending detach was finished.
    pub finalized: Vec<String>,
    pub made: Vec<String>,
    /// Indexes built or attached (on the parent or a partition).
    pub indexed: Vec<String>,
    pub detached: Vec<String>,
    /// Detached partitions dropped, oldest first per table.
    pub dropped: Vec<String>,
    /// Audit log partitions whose drop was recorded in the tenants' chains before they went, each
    /// with how many chains got a record (docs/decisions.md 7.7 "Drop records").
    pub recorded: Vec<(String, u64)>,
    /// The steps that failed, each naming its table; the run went on past each.
    pub failed: Vec<PartitionError>,
    /// The tables left without the partition of the current or the next month: rows have, or soon
    /// have, nowhere to go. An install run fails on these alone (docs/decisions.md 7.7 "As built").
    pub short: Vec<String>,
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
            && self.recorded.is_empty()
    }

    /// The first failure of a table left short, the one an install run fails with.
    #[must_use]
    pub fn fatal(&self) -> Option<PartitionError> {
        let short = self.short.first()?;
        Some(
            self.failed
                .iter()
                .find(|e| e.table() == Some(short.as_str()))
                .cloned()
                .unwrap_or_else(|| {
                    PartitionError::shape(
                        short,
                        "the partition of the current or the next month is missing",
                    )
                }),
        )
    }
}

/// One declared table as the catalog holds it, kept up to date as the run changes it.
#[derive(Debug, Default, Clone)]
struct Found {
    exists: bool,
    partitioned: bool,
    default: Option<String>,
    attached: BTreeSet<Month>,
    /// Made by this run, with every declared index (attached when the parent's index existed).
    fresh: BTreeSet<Month>,
    pending: BTreeSet<Month>,
    /// Detached tables carrying the partition mark (or left by a finished pending detach).
    orphans: BTreeSet<Month>,
    /// Plain tables holding a partition's name without the mark: never touched.
    strays: BTreeSet<Month>,
    unnamed: Option<String>,
}

/// An index as the catalog holds it.
#[derive(Debug, Clone, Copy)]
struct IndexState {
    valid: bool,
    on_table: bool,
    attached: bool,
}

/// The parent indexes of a table after the run's parent step.
#[derive(Debug, Default)]
struct ParentIndexes {
    /// On the parent, so its partitions' indexes can be attached.
    ready: BTreeSet<&'static str>,
    /// Not valid yet (made by this run, or left so): built on every attached partition.
    invalid: BTreeSet<&'static str>,
    /// Made by this run: the indexes of the partitions made before it are attached to it.
    made: BTreeSet<&'static str>,
}

impl Migrator {
    /// The partition run of `work` (see the module docs); call under [`Migrator::lock`]. What was
    /// done goes into `report` as it happens, and so does every step that failed
    /// ([`Report::failed`]) and every table left short ([`Report::short`]): check both.
    ///
    /// # Errors
    /// Only when the run could not go over the tables at all: `ZN-M151` for a wrong declaration,
    /// `ZN-M155` when the catalog cannot be read or the connection fails.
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
        let result = self.bounded(work, report).await;
        let reset = self.simple(NO_STATEMENT_TIMEOUT).await;
        result?;
        reset.map_err(PartitionError::Catalog)
    }

    /// The run between the two `SET`s: the timeout, the state and the indexes in one wave (one
    /// round trip), then the work.
    async fn bounded(&self, work: &Work<'_>, report: &mut Report) -> Result<(), PartitionError> {
        let names: Vec<&str> = work.tables.iter().map(|t| t.name).collect();
        let state = stmt(
            STATE,
            vec![
                Value::Json(serde_json::json!(names)),
                Value::Text(MARKER.to_owned()),
            ],
        );
        // The three requests go out in this order without waiting for each other, so the timeout is
        // set before either read runs.
        let timeout = statement_timeout(work.statement);
        let wave = crate::meter::hold();
        let (set, rows, indexes) = tokio::join!(
            self.simple(&timeout),
            run(&self.client, &state),
            self.index_states(work.tables),
        );
        drop(wave);
        set.map_err(PartitionError::Catalog)?;
        let mut found = found(rows.map_err(PartitionError::Catalog)?, work.tables)?;
        let indexes = indexes?;
        // 1. The months ahead of every table, before anything that may fail or wait.
        let mut usable = Vec::new();
        for table in work.tables {
            let f = found.entry(table.name).or_default();
            if let Err(e) = usable_shape(table, f) {
                report.failed.push(e);
                report.short.push(table.name.to_owned());
                continue;
            }
            self.ahead(table, f, work, report).await;
            if !(f.attached.contains(&work.now) && f.attached.contains(&work.now.plus(1))) {
                report.short.push(table.name.to_owned());
            }
            usable.push(table);
        }
        // 2. Each table's upkeep, on its own.
        for table in usable {
            if let Some(f) = found.get_mut(table.name) {
                self.upkeep(table, f, &indexes, work, report).await;
            }
        }
        Ok(())
    }

    /// The state of every declared index, on its parent and on every partition (an index named
    /// after it with a partition's suffix), by name; nothing is sent when no table declares one.
    async fn index_states(
        &self,
        tables: &[Table],
    ) -> Result<BTreeMap<String, IndexState>, PartitionError> {
        let pairs: Vec<[&str; 2]> = tables
            .iter()
            .flat_map(|t| t.indexes.iter().map(|i| [i.name, t.name]))
            .collect();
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
            let (
                Some(Some(Value::Text(declared))),
                Some(Some(Value::Text(parent))),
                Some(Some(Value::Text(name))),
                valid,
                on,
                Some(Some(Value::Bool(attached))),
            ) = (
                cells.next(),
                cells.next(),
                cells.next(),
                cells.next(),
                cells.next(),
                cells.next(),
            )
            else {
                return Err(catalog("an index row"));
            };
            let valid = match valid {
                Some(Some(Value::Bool(b))) => Some(b),
                Some(None) => None,
                _ => return Err(catalog("an index flag")),
            };
            let on = match on {
                Some(Some(Value::Text(on))) => Some(on),
                Some(None) => None,
                _ => return Err(catalog("an index's table")),
            };
            // The parent's index is on the parent; `<index>_pYYYYMM` on `<parent>_pYYYYMM`. A
            // relation that is not an index (no validity) is on no table.
            let suffix = name.get(declared.len()..).unwrap_or_default();
            let on_table = valid.is_some() && on.as_deref() == Some(&format!("{parent}{suffix}"));
            out.insert(
                name,
                IndexState {
                    valid: valid.unwrap_or(false),
                    on_table,
                    attached,
                },
            );
        }
        Ok(out)
    }

    /// Makes the missing partitions of the current month and the months ahead.
    async fn ahead(&self, table: &Table, f: &mut Found, work: &Work<'_>, report: &mut Report) {
        for step in 0..=work.ahead.get() {
            let month = work.now.plus(step);
            if f.attached.contains(&month) {
                continue;
            }
            let partition = table.partition_name(month);
            if f.pending.contains(&month) || f.orphans.contains(&month) || f.strays.contains(&month)
            {
                report.failed.push(PartitionError::shape(
                    table.name,
                    format!(
                        "{partition} exists and is not attached: a detached or stray table holds \
                         the name of a partition to make; drop or rename it, then run again"
                    ),
                ));
                continue;
            }
            let made = match table.partition(month, work.app_role) {
                Ok(op) => self.alone(table.name, "making a partition", &op).await,
                Err(e) => Err(e),
            };
            match made {
                Ok(()) => {
                    f.attached.insert(month);
                    f.fresh.insert(month);
                    report.made.push(partition);
                }
                Err(e) => report.failed.push(e),
            }
        }
    }

    /// A table's pending detach, indexes and expiry; every failure goes into the report.
    async fn upkeep(
        &self,
        table: &Table,
        f: &mut Found,
        indexes: &BTreeMap<String, IndexState>,
        work: &Work<'_>,
        report: &mut Report,
    ) {
        let keep = work
            .keep
            .iter()
            .find(|(t, _)| *t == table.name)
            .map(|(_, k)| *k);
        let cutoff = keep.map(|k| work.now.minus(k.get()));
        let expired = |m: &Month| cutoff.is_some_and(|c| *m < c);
        // A pending detach first: only one may be pending per parent. Its table is dropped below,
        // and only once past the retention.
        for month in f.pending.clone() {
            match self.finalize(table, month).await {
                Ok(name) => {
                    f.pending.remove(&month);
                    f.orphans.insert(month);
                    report.finalized.push(name);
                }
                Err(e) => report.failed.push(e),
            }
        }
        let (parents, index_failed) = self
            .table_indexes(table, f, indexes, &expired, work, report)
            .await;
        // While a parent's index is not valid, a partition that failed to get its index must not
        // be dropped: every partition left would look attached and valid, no later run would
        // attach again, and the parent's index would stay invalid for good.
        if index_failed && !parents.invalid.is_empty() {
            return;
        }
        // Past the retention, oldest first, one at a time; a failure leaves the newer ones for the
        // next run.
        let gone: BTreeSet<Month> = f
            .attached
            .iter()
            .chain(&f.orphans)
            .filter(|m| expired(m))
            .copied()
            .collect();
        for month in gone {
            if let Err(e) = self.expire(table, f, month, report).await {
                report.failed.push(e);
                break;
            }
        }
    }

    /// The parent's indexes, then each attached partition's (the expiring ones too while the
    /// parent's index is not valid); whether any index step failed. A parent index left invalid
    /// with nothing to attach is reported (`ZN-M153`): only an `ATTACH` makes Postgres check it
    /// again.
    async fn table_indexes(
        &self,
        table: &Table,
        f: &Found,
        indexes: &BTreeMap<String, IndexState>,
        expired: &impl Fn(&Month) -> bool,
        work: &Work<'_>,
        report: &mut Report,
    ) -> (ParentIndexes, bool) {
        let before = report.failed.len();
        let parents = self.parent_indexes(table, indexes, work, report).await;
        let mut touched: BTreeSet<&str> = BTreeSet::new();
        for month in &f.attached {
            for index in table.indexes {
                if !parents.ready.contains(index.name)
                    || (expired(month) && !parents.invalid.contains(index.name))
                {
                    continue;
                }
                // A partition made by this run has every declared index; it still needs
                // attaching when the parent's index is newer than it.
                let state = if f.fresh.contains(month) {
                    Some(IndexState {
                        valid: true,
                        on_table: true,
                        attached: !parents.made.contains(index.name),
                    })
                } else {
                    indexes.get(&Table::index_name(index, *month)).copied()
                };
                match self
                    .partition_index(table, *month, index, state, work.statement)
                    .await
                {
                    Ok(Some(name)) => {
                        touched.insert(index.name);
                        report.indexed.push(name);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        touched.insert(index.name);
                        report.failed.push(e);
                    }
                }
            }
        }
        let failed = report.failed.len() > before;
        for name in &parents.invalid {
            if !parents.made.contains(name) && !touched.contains(name) {
                report.failed.push(PartitionError::shape(
                    table.name,
                    format!(
                        "index {name} is not valid though every partition's index is attached (a \
                         partition was dropped while its index was missing); drop {name}, which \
                         drops its partitions' indexes too, and run again to build it whole"
                    ),
                ));
            }
        }
        (parents, failed)
    }

    async fn finalize(&self, table: &Table, month: Month) -> Result<String, PartitionError> {
        let partition = table.ident(&table.partition_name(month))?;
        self.alone(
            table.name,
            "finishing a pending detach",
            &DdlOp::FinalizeDetach {
                parent: table.ident(table.name)?,
                partition: partition.clone(),
            },
        )
        .await?;
        Ok(partition.as_str().to_owned())
    }

    /// Detaches the partition of `month` when it is attached, then drops it. A month of the audit
    /// log is first recorded in every chain it holds records of, so the first kept record binds to
    /// it; the partition stays when that fails.
    async fn expire(
        &self,
        table: &Table,
        f: &mut Found,
        month: Month,
        report: &mut Report,
    ) -> Result<(), PartitionError> {
        let partition = table.ident(&table.partition_name(month))?;
        if table.name == crate::audit::LOG_TABLE {
            let written = self
                .audit_drop_records(&partition, month.plus(1), super::audit::AUDIT_TENANT_PAGE)
                .await
                .map_err(|error| PartitionError::Step {
                    table: table.name.to_owned(),
                    step: "recording the drop in each tenant's audit chain".to_owned(),
                    error,
                })?;
            report
                .recorded
                .push((partition.as_str().to_owned(), written));
        }
        if f.attached.contains(&month) {
            self.alone(
                table.name,
                "detaching an expired partition",
                &DdlOp::DetachPartition {
                    parent: table.ident(table.name)?,
                    partition: partition.clone(),
                },
            )
            .await?;
            f.attached.remove(&month);
            f.orphans.insert(month);
            report.detached.push(partition.as_str().to_owned());
        }
        self.alone(
            table.name,
            "dropping a detached partition",
            &DdlOp::DropDetached {
                table: partition.clone(),
            },
        )
        .await?;
        f.orphans.remove(&month);
        report.dropped.push(partition.as_str().to_owned());
        Ok(())
    }

    /// Makes every declared index missing on the parent `ON ONLY` it.
    async fn parent_indexes(
        &self,
        table: &Table,
        indexes: &BTreeMap<String, IndexState>,
        work: &Work<'_>,
        report: &mut Report,
    ) -> ParentIndexes {
        let mut out = ParentIndexes::default();
        for index in table.indexes {
            match indexes.get(index.name) {
                Some(s) if s.on_table => {
                    out.ready.insert(index.name);
                    if !s.valid {
                        out.invalid.insert(index.name);
                    }
                    continue;
                }
                Some(_) => {
                    report.failed.push(PartitionError::shape(
                        table.name,
                        format!(
                            "{} names a relation that is not an index of {}",
                            index.name, table.name
                        ),
                    ));
                    continue;
                }
                None => {}
            }
            match self.parent_index(table, index, work.parent_lock).await {
                Ok(()) => {
                    out.ready.insert(index.name);
                    out.invalid.insert(index.name);
                    out.made.insert(index.name);
                    report.indexed.push(index.name.to_owned());
                }
                Err(e) => report.failed.push(e),
            }
        }
        out
    }

    /// `CREATE INDEX ON ONLY` the parent, which takes `SHARE` on it and so queues writers: each try
    /// waits at most `lock` for it, and a lock wait is tried again up to [`PARENT_INDEX_TRIES`]
    /// times with a growing, jittered pause.
    async fn parent_index(
        &self,
        table: &Table,
        index: &TableIndex,
        lock: Duration,
    ) -> Result<(), PartitionError> {
        const STEP: &str = "making an index on the parent";
        let op = DdlOp::IndexOnParent(index_of(table, index, table.name, index.name)?);
        let unit = format!(
            "BEGIN;\nSET LOCAL lock_timeout = '{}ms';\n{};\nCOMMIT",
            lock.as_millis().max(1),
            op.statements().concat()
        );
        let mut pause = PARENT_INDEX_PAUSE;
        let mut tries = 1;
        loop {
            match self.unit(table.name, STEP, &unit).await {
                Ok(()) => return Ok(()),
                Err(e) if lock_wait(&e) && tries < PARENT_INDEX_TRIES => {
                    tokio::time::sleep(pause / 2 + jitter(pause / 2)).await;
                    pause = pause.saturating_mul(2);
                    tries += 1;
                }
                Err(PartitionError::Step { table, error, .. }) if error_is_lock_wait(&error) => {
                    return Err(PartitionError::Step {
                        table,
                        step: format!(
                            "{STEP} (writers held the parent through {tries} tries of {} ms; the \
                             next run tries again)",
                            lock.as_millis()
                        ),
                        error,
                    });
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Builds the declared `index` on the partition of `month` when it is missing (`state` none)
    /// or invalid and attaches it; its name when it did anything.
    async fn partition_index(
        &self,
        table: &Table,
        month: Month,
        index: &TableIndex,
        state: Option<IndexState>,
        statement: StatementLimit,
    ) -> Result<Option<String>, PartitionError> {
        let partition = table.partition_name(month);
        let own = Table::index_name(index, month);
        if state.is_some_and(|s| !s.on_table) {
            return Err(PartitionError::shape(
                table.name,
                format!("{own} names a relation that is not an index of {partition}"),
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
            self.unbounded(
                table.name,
                "building a partition index",
                &DdlOp::CreateIndex(build),
                statement,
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
            return Ok(Some(own));
        }
        Ok(None)
    }

    /// Runs `op` (a concurrent index build) without the run's statement timeout, then puts
    /// `statement` back.
    async fn unbounded(
        &self,
        table: &str,
        step: &str,
        op: &DdlOp,
        statement: StatementLimit,
    ) -> Result<(), PartitionError> {
        let step_error = |error| PartitionError::Step {
            table: table.to_owned(),
            step: step.to_owned(),
            error,
        };
        self.simple(NO_STATEMENT_TIMEOUT)
            .await
            .map_err(step_error)?;
        let built = self.alone(table, step, op).await;
        let restored = self
            .simple(&statement_timeout(statement))
            .await
            .map_err(step_error);
        built?;
        restored
    }

    /// One simple-protocol statement, counted like a statement.
    async fn simple(&self, sql: &str) -> Result<(), DbError> {
        let _sent = crate::meter::send(1);
        Ok(self.client.batch_execute(sql).await?)
    }

    /// Runs `op` as its own unit (its statements in one transaction, or one statement alone). An
    /// op that cannot run in a transaction (a concurrent index build or drop, a concurrent detach,
    /// its `FINALIZE`) waits for its locks up to the concurrent lock wait, each `SET` in a round
    /// trip of its own, and the DDL `lock_timeout` is put back after it whether it succeeded or
    /// not ([`Migrator::apply_op`]); the run's statement timeout still bounds it, but for the
    /// build ([`Migrator::unbounded`]).
    async fn alone(&self, table: &str, step: &str, op: &DdlOp) -> Result<(), PartitionError> {
        if op.in_transaction() {
            return self.unit(table, step, &op.unit()).await;
        }
        let step_error = |error| PartitionError::Step {
            table: table.to_owned(),
            step: step.to_owned(),
            error,
        };
        self.concurrent_lock_on(&format!("{table}: {step}"))
            .await
            .map_err(step_error)?;
        let ran = self.unit(table, step, &op.unit()).await;
        let restored = self.concurrent_lock_off().await.map_err(step_error);
        ran?;
        restored
    }

    /// Runs `sql` in one simple-protocol round trip, counted like a statement. A guard's refusal
    /// (SQLSTATE [`crate::partition::SHAPE_STATE`]) is `ZN-M153`, any other failure `ZN-M154`.
    async fn unit(&self, table: &str, step: &str, sql: &str) -> Result<(), PartitionError> {
        let _sent = crate::meter::send(1);
        if let Err(e) = self.client.batch_execute(sql).await {
            // A unit of several statements opened its own transaction, which the error left
            // aborted; outside a transaction this only warns.
            let _ = self.client.batch_execute("ROLLBACK").await;
            let error = DbError::from(e);
            return Err(match error {
                DbError::Query {
                    sqlstate: Some(ref s),
                    ref message,
                    ..
                } if s == crate::partition::SHAPE_STATE => {
                    PartitionError::shape(table, format!("{step}: {message}"))
                }
                error => PartitionError::Step {
                    table: table.to_owned(),
                    step: step.to_owned(),
                    error,
                },
            });
        }
        Ok(())
    }
}

fn statement_timeout(limit: StatementLimit) -> String {
    format!("SET statement_timeout = '{}ms'", limit.millis())
}

/// Whether `e` is a step that ran out of its lock wait.
fn lock_wait(e: &PartitionError) -> bool {
    matches!(e, PartitionError::Step { error, .. } if error_is_lock_wait(error))
}

fn error_is_lock_wait(e: &DbError) -> bool {
    e.sqlstate() == Some(LOCK_NOT_AVAILABLE)
}

/// Whether the catalog holds `table` as declared: present, partitioned, without a DEFAULT
/// partition and with every partition named `<table>_pYYYYMM`.
fn usable_shape(table: &Table, f: &Found) -> Result<(), PartitionError> {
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
    Ok(())
}

fn catalog(what: &str) -> PartitionError {
    PartitionError::Catalog(DbError::Decode(format!("partition catalog: {what}")))
}

/// The declared `index` as an [`Index`] named `name` on `on`.
fn index_of(
    table: &Table,
    index: &TableIndex,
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
        let (Some(Some(Value::Text(parent))), kind, child, pending, default, orphan, marked) = (
            cells.next(),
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
                if yes(marked) {
                    f.orphans.insert(month);
                } else {
                    f.strays.insert(month);
                }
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

// ── whether an install run's partition step has work (AUDIT-1, rule 17) ──

/// Whether any table of `$n` (a [`Due`]) needs the partition step of an install run: it is
/// missing or not partitioned, has a DEFAULT partition or a pending detach, lacks a partition it
/// names (the current month and the months ahead), or lacks a declared index on the parent, or has
/// it not valid (a valid partitioned index means every partition has its index attached). Every
/// name comes from Rust ([`Table::partition_name`]); none is derived here.
const DUE: &str = "EXISTS (SELECT 1 FROM pg_catalog.jsonb_array_elements(${n}::jsonb) AS t(d) \
     LEFT JOIN pg_catalog.pg_class AS p ON p.oid = pg_catalog.to_regclass(quote_ident(t.d->>'table')) \
     LEFT JOIN pg_catalog.pg_partitioned_table AS pt ON pt.partrelid = p.oid \
     WHERE p.oid IS NULL OR p.relkind <> 'p' OR pt.partdefid <> 0 \
     OR EXISTS (SELECT 1 FROM pg_catalog.pg_inherits AS i \
       WHERE i.inhparent = p.oid AND i.inhdetachpending) \
     OR EXISTS (SELECT 1 FROM pg_catalog.jsonb_array_elements_text(t.d->'partitions') AS w(name) \
       WHERE NOT EXISTS (SELECT 1 FROM pg_catalog.pg_inherits AS i \
         JOIN pg_catalog.pg_class AS c ON c.oid = i.inhrelid \
         WHERE i.inhparent = p.oid AND c.relname::text = w.name)) \
     OR EXISTS (SELECT 1 FROM pg_catalog.jsonb_array_elements_text(t.d->'indexes') AS x(name) \
       WHERE NOT EXISTS (SELECT 1 FROM pg_catalog.pg_index AS ix \
         JOIN pg_catalog.pg_class AS c ON c.oid = ix.indexrelid \
         WHERE ix.indrelid = p.oid AND c.relname::text = x.name AND ix.indisvalid)))";

/// What an install run's first statement asks the catalog so the run's partition step can be
/// skipped when it has nothing to do ([`Migrator::latest_releases_held_due`]): per table, its
/// name, the partitions of `now` and the [`Ahead`] months after it, and its declared indexes.
///
/// What it does not look at is left to `zn maintain`, which reads the whole state on its
/// schedule: a partition named otherwise, a detached table, and a partition's own index while the
/// parent's is valid (Postgres keeps a partitioned index valid only while every partition has one
/// attached).
#[derive(Debug, Clone, PartialEq)]
pub struct Due(serde_json::Value);

impl Due {
    /// The probe of `tables` for `ahead` months after `now`.
    #[must_use]
    pub fn of(tables: &[Table], ahead: Ahead, now: Month) -> Self {
        Self(serde_json::Value::Array(
            tables
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "table": t.name,
                        "partitions": (0..=ahead.get())
                            .map(|n| t.partition_name(now.plus(n)))
                            .collect::<Vec<_>>(),
                        "indexes": t.indexes.iter().map(|i| i.name).collect::<Vec<_>>(),
                    })
                })
                .collect(),
        ))
    }

    /// No table: never due.
    #[must_use]
    pub const fn none() -> Self {
        Self(serde_json::Value::Array(Vec::new()))
    }

    pub(super) fn value(&self) -> Value {
        Value::Json(self.0.clone())
    }
}

/// The [`DUE`] expression reading its probe from parameter `$n`.
pub(super) fn due_expr(n: u8) -> String {
    DUE.replace("${n}", &format!("${n}"))
}
