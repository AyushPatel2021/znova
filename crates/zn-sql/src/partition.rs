//! Time partitions of framework tables (docs/decisions.md 7.7 "Slice 1: time partitions", section 3
//! "Time-partitioned framework tables" and "Indexes on partitioned tables", section 8 "Partition
//! maintenance").
//!
//! A partitioned framework table is range-partitioned on a `timestamptz` column (`at`) that is part
//! of every unique key, with one partition per calendar month in UTC named `<table>_pYYYYMM`. Every
//! object of a partition is named after its parent's object with the same `_pYYYYMM` suffix, so no
//! name is left to Postgres. There is no DEFAULT partition and no foreign key to or from such a
//! table.
//!
//! - [`Table`]: a partitioned table as the framework declares it (its primary key, its indexes and
//!   its retention setting); [`TABLES`] lists them, and the install run, `zn maintain` and the
//!   server's headroom read all go over that one list.
//! - [`Month`]: a calendar month in UTC, its bounds and its partition suffix.
//! - [`Ahead`], [`Keep`], [`CheckEvery`] and [`StatementLimit`]: the named settings
//!   (`ZN_PARTITIONS_AHEAD`, the retention variable of each table, `ZN_PARTITION_CHECK_MS`,
//!   `ZN_PARTITION_STATEMENT_MS`).
//! - [`Partitioned`] and [`Partition`]: the DDL of a parent and of one month
//!   ([`crate::ddl::DdlOp::CreatePartitioned`], [`crate::ddl::DdlOp::CreatePartition`]).
//! - The work on the owner connection is [`crate::control::Migrator::partitions`]; the server's
//!   headroom read is [`crate::Db::partition_heads`].

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ddl::{
    AppRole, ColumnType, CreateTable, DdlOp, Index, NamedCheck, PrimaryKey, SqlText, TableColumn,
};
use crate::error::DbError;
use crate::ident::{Ident, MAX_IDENT_LEN};
use crate::query::{Statement, Value};

#[cfg(test)]
mod tests;

/// The partitioned framework tables, in the order they are worked on: the audit log
/// (docs/decisions.md 7.7 slice 2, [`crate::audit::TABLE`]); append new tables at the end.
pub const TABLES: &[Table] = &[crate::audit::TABLE];

/// The suffix every partition object adds to its parent object's name: `_p` and six digits.
pub const SUFFIX_LEN: usize = 8;

/// The longest name of a parent table, its primary key or one of its indexes: the partition's
/// object must still fit an identifier.
pub const MAX_PARENT_NAME: usize = MAX_IDENT_LEN - SUFFIX_LEN;

/// The `CHECK` a new partition carries until it is attached. Check names are per table and it is
/// dropped in the transaction that made it, so one fixed name serves every partition.
pub const BOUNDS: &str = "zn_partition_bounds";

/// The comment every partition gets in the transaction that makes it. Only a table carrying it is
/// ever dropped as a detached partition, so a plain table that merely holds such a name is never
/// dropped (docs/decisions.md 7.7 "As built").
pub const MARKER: &str = "znova time partition";

/// The SQLSTATE of a partition guard's refusal (a table to drop that is still a partition or lacks
/// [`MARKER`], a new partition granting rights to another role);
/// [`crate::control::Migrator::partitions`] reads it as `ZN-M153`.
pub const SHAPE_STATE: &str = "ZN153";

/// An index of a partitioned table (besides its primary key): made `ON ONLY` the parent, then
/// `CONCURRENTLY` on each partition and attached (docs/decisions.md section 3 "Indexes on partitioned
/// tables"); a new partition is made with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableIndex {
    pub name: &'static str,
    pub columns: &'static [&'static str],
    pub unique: bool,
}

/// The retention of a table: a named setting in months, its default and range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keep {
    /// The environment variable, such as `ZN_AUDIT_KEEP_MONTHS`.
    pub var: &'static str,
    pub default: u32,
    pub min: u32,
    pub max: u32,
}

/// A partitioned framework table as declared ([`TABLES`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Table {
    /// The parent table.
    pub name: &'static str,
    /// The partition key, a `timestamptz NOT NULL` column in the primary key.
    pub key: &'static str,
    /// The primary key's name and columns (the key among them).
    pub primary_key: &'static str,
    pub key_columns: &'static [&'static str],
    pub indexes: &'static [TableIndex],
    /// `None`: partitions are never dropped.
    pub keep: Option<Keep>,
}

/// A calendar month in UTC: the partition of rows whose key is from its first instant up to the
/// next month's first instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    /// Months since the start of year 0: `year * 12 + month - 1`.
    index: i64,
}

impl Month {
    /// `year` from 1970 to 9999 and `month` from 1 to 12.
    #[must_use]
    pub fn new(year: i64, month: u32) -> Option<Self> {
        ((1970..=9999).contains(&year) && (1..=12).contains(&month)).then(|| Self {
            index: year * 12 + i64::from(month) - 1,
        })
    }

    /// The month holding `secs` seconds after the Unix epoch.
    #[must_use]
    pub fn of_unix(secs: i64) -> Self {
        let (year, month) = civil(secs.div_euclid(86_400));
        Self {
            index: year * 12 + month - 1,
        }
    }

    /// The month now, by the system clock.
    #[must_use]
    pub fn now() -> Self {
        Self::of_unix(unix_now())
    }

    #[must_use]
    pub fn year(self) -> i64 {
        self.index.div_euclid(12)
    }

    /// 1 to 12.
    #[must_use]
    pub fn month(self) -> i64 {
        self.index.rem_euclid(12) + 1
    }

    /// `n` months later.
    #[must_use]
    pub fn plus(self, n: u32) -> Self {
        Self {
            index: self.index.saturating_add(i64::from(n)),
        }
    }

    /// `n` months earlier.
    #[must_use]
    pub fn minus(self, n: u32) -> Self {
        Self {
            index: self.index.saturating_sub(i64::from(n)),
        }
    }

    /// Its first instant, in seconds after the Unix epoch.
    #[must_use]
    pub fn start(self) -> i64 {
        days(self.year(), self.month()) * 86_400
    }

    /// `_pYYYYMM`.
    #[must_use]
    pub fn suffix(self) -> String {
        format!("_p{:04}{:02}", self.year(), self.month())
    }

    /// Its first instant as a `timestamptz` literal that no session setting changes:
    /// `YYYY-MM-01 00:00:00+00`.
    #[must_use]
    pub fn literal(self) -> String {
        format!("{:04}-{:02}-01 00:00:00+00", self.year(), self.month())
    }

    /// The month of a partition of `parent` from its name (`<parent>_pYYYYMM`); `None` for any other
    /// name.
    #[must_use]
    pub fn of_partition(parent: &str, name: &str) -> Option<Self> {
        let digits = name.strip_prefix(parent)?.strip_prefix("_p")?;
        if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let year = digits.get(..4)?.parse().ok()?;
        let month = digits.get(4..)?.parse().ok()?;
        Self::new(year, month)
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}", self.year(), self.month())
    }
}

/// Seconds after the Unix epoch by the system clock (0 before it).
#[must_use]
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// The year and month (1 to 12) of a day counted from the Unix epoch (proleptic Gregorian).
fn civil(day: i64) -> (i64, i64) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month)
}

/// The day, counted from the Unix epoch, of the first of `month` (1 to 12) of `year`.
fn days(year: i64, month: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// How many months after the current one every install run and `zn maintain` make partitions for:
/// `ZN_PARTITIONS_AHEAD`, 3 by default, 1 to 24.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ahead(u32);

impl Ahead {
    pub const VAR: &'static str = "ZN_PARTITIONS_AHEAD";
    pub const MIN: u32 = 1;
    pub const MAX: u32 = 24;
    pub const DEFAULT: Self = Self(3);

    /// # Errors
    /// `ZN-M150` outside [`Ahead::MIN`] to [`Ahead::MAX`].
    pub fn new(months: u32) -> Result<Self, PartitionError> {
        if (Self::MIN..=Self::MAX).contains(&months) {
            Ok(Self(months))
        } else {
            Err(PartitionError::Ahead {
                given: months.to_string(),
            })
        }
    }

    /// The setting as written: decimal digits, surrounding white space ignored.
    ///
    /// # Errors
    /// `ZN-M150`; the error quotes at most the first 32 characters.
    pub fn parse(text: &str) -> Result<Self, PartitionError> {
        let given: String = text.trim().chars().take(32).collect();
        whole(text)
            .and_then(|n| u32::try_from(n).ok())
            .and_then(|n| Self::new(n).ok())
            .ok_or(PartitionError::Ahead { given })
    }

    /// From the environment through `get` (unset: [`Ahead::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-M150`.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, PartitionError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for Ahead {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A table's retention in months, read from its [`Keep`] setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeepMonths(u32);

impl KeepMonths {
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Keep {
    /// `months`, within the range.
    ///
    /// # Errors
    /// `ZN-M152` outside it.
    pub fn months(self, months: u32) -> Result<KeepMonths, PartitionError> {
        if (self.min..=self.max).contains(&months) {
            Ok(KeepMonths(months))
        } else {
            Err(self.refused(&months.to_string()))
        }
    }

    /// The setting as written: decimal digits, surrounding white space ignored.
    ///
    /// # Errors
    /// `ZN-M152`; the error quotes at most the first 32 characters.
    pub fn parse(self, text: &str) -> Result<KeepMonths, PartitionError> {
        let given: String = text.trim().chars().take(32).collect();
        whole(text)
            .and_then(|n| u32::try_from(n).ok())
            .and_then(|n| self.months(n).ok())
            .ok_or_else(|| self.refused(&given))
    }

    /// From the environment through `get` (unset: the default).
    ///
    /// # Errors
    /// `ZN-M152`.
    pub fn from_vars(
        self,
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<KeepMonths, PartitionError> {
        get(self.var).map_or_else(|| self.months(self.default), |text| self.parse(&text))
    }

    fn refused(self, given: &str) -> PartitionError {
        PartitionError::Keep {
            var: self.var,
            given: given.to_owned(),
            min: self.min,
            max: self.max,
        }
    }
}

/// How often the server reads the partition headroom: `ZN_PARTITION_CHECK_MS`, 60,000 by default,
/// 1,000 to 3,600,000 (jittered by the caller).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CheckEvery(std::time::Duration);

impl CheckEvery {
    pub const VAR: &'static str = "ZN_PARTITION_CHECK_MS";
    pub const MIN_MS: u64 = 1_000;
    pub const MAX_MS: u64 = 3_600_000;
    pub const DEFAULT: Self = Self(std::time::Duration::from_millis(60_000));

    /// The setting as written: decimal digits, surrounding white space ignored.
    ///
    /// # Errors
    /// `ZN-M159`; the error quotes at most the first 32 characters.
    pub fn parse(text: &str) -> Result<Self, PartitionError> {
        let given: String = text.trim().chars().take(32).collect();
        whole(text)
            .filter(|ms| (Self::MIN_MS..=Self::MAX_MS).contains(ms))
            .map(|ms| Self(std::time::Duration::from_millis(ms)))
            .ok_or(PartitionError::CheckEvery { given })
    }

    /// From the environment through `get` (unset: [`CheckEvery::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-M159`.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, PartitionError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    #[must_use]
    pub const fn get(self) -> std::time::Duration {
        self.0
    }
}

impl Default for CheckEvery {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The statement timeout of a partition run on the owner connection: `ZN_PARTITION_STATEMENT_MS`,
/// 60,000 by default, 1,000 to 3,600,000 (rule 18). It bounds the catalog reads, making a partition,
/// attaching an index, finishing or starting a detach, and a drop; a step past it fails alone and
/// the next run tries it again. A `CREATE INDEX CONCURRENTLY` runs without it: it takes as long as
/// the partition needs and blocks no writer (docs/decisions.md 7.7 "As built").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatementLimit(std::time::Duration);

impl StatementLimit {
    pub const VAR: &'static str = "ZN_PARTITION_STATEMENT_MS";
    pub const MIN_MS: u64 = 1_000;
    pub const MAX_MS: u64 = 3_600_000;
    pub const DEFAULT: Self = Self(std::time::Duration::from_millis(60_000));

    /// A limit of `ms` milliseconds.
    ///
    /// # Errors
    /// `ZN-M156` outside [`StatementLimit::MIN_MS`] to [`StatementLimit::MAX_MS`].
    pub fn new(ms: u64) -> Result<Self, PartitionError> {
        if (Self::MIN_MS..=Self::MAX_MS).contains(&ms) {
            Ok(Self(std::time::Duration::from_millis(ms)))
        } else {
            Err(PartitionError::Statement {
                given: ms.to_string(),
            })
        }
    }

    /// The setting as written: decimal digits, surrounding white space ignored.
    ///
    /// # Errors
    /// `ZN-M156`; the error quotes at most the first 32 characters.
    pub fn parse(text: &str) -> Result<Self, PartitionError> {
        let given: String = text.trim().chars().take(32).collect();
        whole(text)
            .filter(|ms| (Self::MIN_MS..=Self::MAX_MS).contains(ms))
            .map(|ms| Self(std::time::Duration::from_millis(ms)))
            .ok_or(PartitionError::Statement { given })
    }

    /// From the environment through `get` (unset: [`StatementLimit::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-M156`.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, PartitionError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    #[must_use]
    pub const fn get(self) -> std::time::Duration {
        self.0
    }

    /// In whole milliseconds, as `SET statement_timeout` takes it.
    #[must_use]
    pub fn millis(self) -> u64 {
        u64::try_from(self.0.as_millis()).unwrap_or(Self::MAX_MS)
    }
}

impl Default for StatementLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A whole number written with decimal digits only, surrounding white space ignored.
fn whole(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse().ok()
}

/// What went wrong with partitions. Messages carry names and codes, never row data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartitionError {
    /// `ZN-M150`: `ZN_PARTITIONS_AHEAD` is not a whole number from 1 to 24.
    Ahead { given: String },
    /// `ZN-M151`: a partitioned table's declaration cannot be built (a framework bug): a name too
    /// long for its partitions' suffix or not an identifier, or a key that is not a `timestamptz NOT
    /// NULL` column of the primary key.
    Declaration { table: String, why: String },
    /// `ZN-M152`: a table's retention setting is outside its range.
    Keep {
        var: &'static str,
        given: String,
        min: u32,
        max: u32,
    },
    /// `ZN-M153`: the database does not hold the table as declared: missing, not partitioned, with
    /// a DEFAULT partition, a partition named outside `<table>_pYYYYMM`, a plain table holding the
    /// name of a partition to make, a table to drop that is still a partition or lacks
    /// [`MARKER`], or a new partition that grants rights to a role besides its owner.
    Shape { table: String, why: String },
    /// `ZN-M154`: a partition step failed (`step` names it); earlier steps stay done and the next
    /// run carries on from the catalog.
    Step {
        table: String,
        step: String,
        error: DbError,
    },
    /// `ZN-M155`: the partition catalog could not be read, or answered in another shape, or the
    /// run's connection failed outside a step (setting its statement timeout).
    Catalog(DbError),
    /// `ZN-M159`: `ZN_PARTITION_CHECK_MS` is not a whole number from 1,000 to 3,600,000.
    CheckEvery { given: String },
    /// `ZN-M156`: `ZN_PARTITION_STATEMENT_MS` is not a whole number from 1,000 to 3,600,000.
    Statement { given: String },
}

impl PartitionError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Ahead { .. } => "ZN-M150",
            Self::Declaration { .. } => "ZN-M151",
            Self::Keep { .. } => "ZN-M152",
            Self::Shape { .. } => "ZN-M153",
            Self::Step { .. } => "ZN-M154",
            Self::Catalog(_) => "ZN-M155",
            Self::CheckEvery { .. } => "ZN-M159",
            Self::Statement { .. } => "ZN-M156",
        }
    }

    /// The table the error is about, when it is about one.
    #[must_use]
    pub fn table(&self) -> Option<&str> {
        match self {
            Self::Declaration { table, .. }
            | Self::Shape { table, .. }
            | Self::Step { table, .. } => Some(table),
            Self::Ahead { .. }
            | Self::Keep { .. }
            | Self::Catalog(_)
            | Self::CheckEvery { .. }
            | Self::Statement { .. } => None,
        }
    }

    fn declaration(table: &str, why: impl Into<String>) -> Self {
        Self::Declaration {
            table: table.to_owned(),
            why: why.into(),
        }
    }

    pub(crate) fn shape(table: &str, why: impl Into<String>) -> Self {
        Self::Shape {
            table: table.to_owned(),
            why: why.into(),
        }
    }
}

impl fmt::Display for PartitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.code())?;
        match self {
            Self::Ahead { given } => write!(
                f,
                "{} must be a whole number of months from {} to {}, not {given:?}",
                Ahead::VAR,
                Ahead::MIN,
                Ahead::MAX
            ),
            Self::Declaration { table, why } => {
                write!(
                    f,
                    "the partitioned table {table} is declared wrongly: {why}"
                )
            }
            Self::Keep {
                var,
                given,
                min,
                max,
            } => write!(
                f,
                "{var} must be a whole number of months from {min} to {max}, not {given:?}"
            ),
            Self::Shape { table, why } => write!(f, "partitioned table {table}: {why}"),
            Self::Step { table, step, error } => {
                write!(f, "partitioned table {table}: {step} failed: {error}")
            }
            Self::Catalog(e) => write!(
                f,
                "the partition catalog could not be read or the connection failed: {e}"
            ),
            Self::CheckEvery { given } => write!(
                f,
                "{} must be a whole number of milliseconds from {} to {}, not {given:?}",
                CheckEvery::VAR,
                CheckEvery::MIN_MS,
                CheckEvery::MAX_MS
            ),
            Self::Statement { given } => write!(
                f,
                "{} must be a whole number of milliseconds from {} to {}, not {given:?}",
                StatementLimit::VAR,
                StatementLimit::MIN_MS,
                StatementLimit::MAX_MS
            ),
        }
    }
}

impl std::error::Error for PartitionError {}

/// A parent table `PARTITION BY RANGE (key)` ([`DdlOp::CreatePartitioned`]): the table, then forced
/// row-level security with the tenant policy and the application role's grants, like
/// [`CreateTable`]. Built only by [`Table::create`], which checks the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partitioned {
    pub(crate) create: CreateTable,
    pub(crate) key: Ident,
}

impl Partitioned {
    #[must_use]
    pub fn table(&self) -> &Ident {
        &self.create.table
    }
}

/// One month of a partitioned table ([`DdlOp::CreatePartition`]), made without blocking writers on
/// the parent, in one transaction: a plain table `LIKE` the parent with a `CHECK` matching its
/// bounds, every right revoked from `PUBLIC` and the application role (rows are reached only
/// through the parent), FORCE row-level security with the tenant policy as a backstop, its primary
/// key and indexes (empty, so instant), then `ATTACH PARTITION` (a `SHARE UPDATE EXCLUSIVE` lock on
/// the parent; the `CHECK` spares the scan), then the `CHECK` dropped. Built only by
/// [`Table::partition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub(crate) parent: Ident,
    pub(crate) name: Ident,
    pub(crate) key: Ident,
    pub(crate) month: Month,
    pub(crate) from: SqlText,
    pub(crate) to: SqlText,
    pub(crate) bounds: Ident,
    pub(crate) primary_key: PrimaryKey,
    pub(crate) indexes: Vec<Index>,
    pub(crate) app_role: AppRole,
}

impl Partition {
    #[must_use]
    pub fn name(&self) -> &Ident {
        &self.name
    }

    #[must_use]
    pub fn month(&self) -> Month {
        self.month
    }
}

impl Table {
    /// The checked names of the table, or why it is declared wrongly.
    ///
    /// # Errors
    /// `ZN-M151`.
    pub fn check(&self) -> Result<(), PartitionError> {
        let name = self.name;
        let fit = |what: &str, n: &str| -> Result<Ident, PartitionError> {
            let ident = Ident::new(n)
                .map_err(|e| PartitionError::declaration(name, format!("{what} {n:?}: {e}")))?;
            if n.len() > MAX_PARENT_NAME {
                return Err(PartitionError::declaration(
                    name,
                    format!(
                        "{what} {n:?} is {} bytes; with the partition suffix it must fit \
                         {MAX_PARENT_NAME}",
                        n.len()
                    ),
                ));
            }
            Ok(ident)
        };
        fit("table", self.name)?;
        fit("primary key", self.primary_key)?;
        Ident::new(self.key)
            .map_err(|e| PartitionError::declaration(name, format!("key {:?}: {e}", self.key)))?;
        if !self.key_columns.contains(&self.key) {
            return Err(PartitionError::declaration(
                name,
                format!("the key {} is not in the primary key", self.key),
            ));
        }
        lead(name, "the primary key", self.key_columns)?;
        let mut seen: Vec<&str> = vec![self.primary_key];
        for index in self.indexes {
            fit("index", index.name)?;
            if seen.contains(&index.name) {
                return Err(PartitionError::declaration(
                    name,
                    format!("{} is named twice", index.name),
                ));
            }
            seen.push(index.name);
            if index.columns.is_empty() {
                return Err(PartitionError::declaration(
                    name,
                    format!("index {} has no column", index.name),
                ));
            }
            if index.unique && !index.columns.contains(&self.key) {
                return Err(PartitionError::declaration(
                    name,
                    format!(
                        "unique index {} lacks the key {}: a unique key of a partitioned table \
                         holds its partition key",
                        index.name, self.key
                    ),
                ));
            }
            lead(name, &format!("index {}", index.name), index.columns)?;
            columns(name, index.columns)?;
        }
        columns(name, self.key_columns)?;
        if let Some(keep) = self.keep
            && (keep.min == 0
                || keep.min > keep.max
                || !(keep.min..=keep.max).contains(&keep.default))
        {
            return Err(PartitionError::declaration(
                name,
                format!(
                    "{} must range from at least 1 and hold its default {}",
                    keep.var, keep.default
                ),
            ));
        }
        Ok(())
    }

    /// The name of the partition of `month`: `<table>_pYYYYMM`.
    #[must_use]
    pub fn partition_name(&self, month: Month) -> String {
        format!("{}{}", self.name, month.suffix())
    }

    /// The parent table with `columns` and `checks`, its primary key from the declaration, granted
    /// like [`CreateTable`].
    ///
    /// # Errors
    /// `ZN-M151` when the declaration is wrong or the key is not a `timestamptz NOT NULL` column
    /// among `columns`.
    pub fn create(
        &self,
        columns: Vec<TableColumn>,
        checks: Vec<NamedCheck>,
        app_role: &AppRole,
    ) -> Result<DdlOp, PartitionError> {
        self.check()?;
        let key_ok = columns.iter().any(|c| match c {
            TableColumn::Plain(c) => {
                c.name.as_str() == self.key && c.ty == ColumnType::Timestamptz && c.not_null
            }
            TableColumn::Identity(_) => false,
        });
        if !key_ok {
            return Err(PartitionError::declaration(
                self.name,
                format!("the key {} is not a timestamptz NOT NULL column", self.key),
            ));
        }
        Ok(DdlOp::CreatePartitioned(Partitioned {
            create: CreateTable {
                table: self.ident(self.name)?,
                columns,
                primary_key: PrimaryKey {
                    name: self.ident(self.primary_key)?,
                    columns: columns_of(self.name, self.key_columns)?,
                },
                checks,
                app_role: app_role.clone(),
            },
            key: self.ident(self.key)?,
        }))
    }

    /// The partition of `month` ([`Partition`]).
    ///
    /// # Errors
    /// `ZN-M151` when the declaration is wrong.
    pub fn partition(&self, month: Month, app_role: &AppRole) -> Result<DdlOp, PartitionError> {
        self.check()?;
        let suffix = month.suffix();
        let name = self.ident(&self.partition_name(month))?;
        let indexes = self
            .indexes
            .iter()
            .map(|i| {
                Ok(Index {
                    name: self.ident(&format!("{}{suffix}", i.name))?,
                    table: name.clone(),
                    columns: columns_of(self.name, i.columns)?,
                    unique: i.unique,
                    desc_nulls_last: vec![],
                })
            })
            .collect::<Result<Vec<_>, PartitionError>>()?;
        let text = |m: Month| {
            SqlText::new(&m.literal())
                .ok_or_else(|| PartitionError::declaration(self.name, "a bound holds NUL"))
        };
        Ok(DdlOp::CreatePartition(Partition {
            parent: self.ident(self.name)?,
            bounds: self.ident(BOUNDS)?,
            name,
            key: self.ident(self.key)?,
            month,
            from: text(month)?,
            to: text(month.plus(1))?,
            primary_key: PrimaryKey {
                name: self.ident(&format!("{}{suffix}", self.primary_key))?,
                columns: columns_of(self.name, self.key_columns)?,
            },
            indexes,
            app_role: app_role.clone(),
        }))
    }

    /// The name of index `index` on the partition of `month`.
    #[must_use]
    pub fn index_name(index: &TableIndex, month: Month) -> String {
        format!("{}{}", index.name, month.suffix())
    }

    pub(crate) fn ident(&self, n: &str) -> Result<Ident, PartitionError> {
        Ident::new(n).map_err(|e| PartitionError::declaration(self.name, format!("{n:?}: {e}")))
    }
}

/// Refuses `what` (a primary key or an index) of `table` whose columns do not start with
/// `tenant_id`: every key and index of a tenant table leads with the tenant (CLAUDE.md rule 8), so a
/// tenant's rows sit together in each partition and every plan reaches them by the tenant first.
fn lead(table: &str, what: &str, names: &[&str]) -> Result<(), PartitionError> {
    if names.first() == Some(&crate::ddl::TENANT_COLUMN) {
        return Ok(());
    }
    Err(PartitionError::declaration(
        table,
        format!(
            "{what} must lead with {}: every key and index of a tenant table does (rule 8)",
            crate::ddl::TENANT_COLUMN
        ),
    ))
}

fn columns(table: &str, names: &[&str]) -> Result<(), PartitionError> {
    columns_of(table, names).map(drop)
}

fn columns_of(table: &str, names: &[&str]) -> Result<Vec<Ident>, PartitionError> {
    names
        .iter()
        .map(|n| {
            Ident::new(n)
                .map_err(|e| PartitionError::declaration(table, format!("column {n:?}: {e}")))
        })
        .collect()
}

/// The newest partition of each table that the server's headroom read found
/// ([`crate::Db::partition_heads`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub table: String,
    /// The newest attached partition's month; `None` when the table has none (or is missing).
    pub newest: Option<Month>,
    /// Whether the partitions of the month read for and of the month after it are attached.
    pub current: bool,
    pub next: bool,
}

impl Head {
    /// Seconds from `now` (after the Unix epoch) to the end of the newest partition, negative when it
    /// lies behind; with no partition, the time since the start of the current month, negated.
    #[must_use]
    pub fn headroom(&self, now: i64) -> i64 {
        let end = self
            .newest
            .map_or_else(|| Month::of_unix(now).start(), |m| m.plus(1).start());
        end - now
    }

    /// Under one month of headroom: the partition of the month read for or of the month after it
    /// is missing, so rows have nowhere to go now or once that month begins.
    #[must_use]
    pub fn short(&self) -> bool {
        !(self.current && self.next)
    }
}

/// The newest attached partition of each named table, one row per name: the greatest
/// `<table>_pYYYYMM` among its partitions not being detached (the names sort by month), and whether
/// the partitions with the suffixes `$2` (the current month) and `$3` (the next) are among them.
/// Reads only the catalogs (no tenant data, docs/decisions.md 7.7 "Headroom").
pub(crate) const HEADS: &str = "SELECT t.name, max(c.relname::text) FILTER \
     (WHERE c.relname::text ~ ('^' || t.name || '_p[0-9]{6}$')), \
     coalesce(bool_or(c.relname::text = t.name || $2::text), false), \
     coalesce(bool_or(c.relname::text = t.name || $3::text), false) \
     FROM jsonb_array_elements_text($1::jsonb) AS t(name) \
     LEFT JOIN pg_catalog.pg_inherits AS i ON i.inhparent = to_regclass(quote_ident(t.name)) \
     AND NOT i.inhdetachpending \
     LEFT JOIN pg_catalog.pg_class AS c ON c.oid = i.inhrelid \
     GROUP BY t.name ORDER BY t.name";

pub(crate) fn heads_statement(tables: &[&str], month: Month) -> Statement {
    Statement {
        sql: HEADS.to_owned(),
        params: vec![
            Some(Value::Json(serde_json::json!(tables))),
            Some(Value::Text(month.suffix())),
            Some(Value::Text(month.plus(1).suffix())),
        ],
    }
}

pub(crate) fn heads_rows(rows: Vec<crate::Row>) -> Result<Vec<Head>, DbError> {
    rows.into_iter()
        .map(|row| {
            let mut cells = row.into_iter();
            let Some(Some(Value::Text(table))) = cells.next() else {
                return Err(DbError::Decode("partition head: table name".to_owned()));
            };
            let newest = match cells.next() {
                Some(Some(Value::Text(name))) => Month::of_partition(&table, &name),
                Some(None) => None,
                _ => return Err(DbError::Decode("partition head: newest".to_owned())),
            };
            let (Some(Some(Value::Bool(current))), Some(Some(Value::Bool(next)))) =
                (cells.next(), cells.next())
            else {
                return Err(DbError::Decode("partition head: months".to_owned()));
            };
            Ok(Head {
                table,
                newest,
                current,
                next,
            })
        })
        .collect()
}

impl crate::Db {
    /// The newest partition of each of `tables` ([`Head`], in name order) and whether the
    /// partitions of `month` and the month after it are attached, in one catalog statement on a
    /// reader (no tenant setting, no tenant data; docs/decisions.md 7.7 "Headroom").
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`, `ZN-S322`.
    pub async fn partition_heads(
        &self,
        tables: &[&str],
        month: Month,
    ) -> Result<Vec<Head>, DbError> {
        heads_rows(self.run_read(&heads_statement(tables, month)).await?)
    }
}
