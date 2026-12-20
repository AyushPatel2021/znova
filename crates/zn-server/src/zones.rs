//! Users' time zones: which IANA names the database's time-zone data knows, and their offset from UTC
//! now (docs/decisions.md 2.1 params, 7.1 principal `tz`, "Time zone table").
//!
//! The whole of `pg_timezone_names` is read in one statement (`zn_sql::Db::zone_table`) and every
//! lookup is served from that table until the next quarter hour of UTC wall-clock time: offsets change
//! only at daylight-saving transitions, and every zone in use changes on a quarter hour. The offsets
//! are those at the quarter's first instant, which this process binds (never the database's
//! `now()`), and a newer table is never replaced by an older caller's. A name the
//! table lacks is unknown at no cost, so junk names never reach the database. The table is read again
//! on the first lookup after a boundary, by one caller at a time (single flight): the others wait for
//! that read and share its table, or its error. A failed read is answered as the error, never with
//! last quarter's offsets (an offset may have moved at the boundary); the next lookup tries again.
//! `UTC` never needs the table.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use zn_auth::UTC;
use zn_sql::{Db, DbError};

/// Most zone names accepted from the server, a structural bound rather than an operator setting:
/// the list is the server's time-zone data (1,198 names on Postgres 18), not anything a tenant or a
/// request grows, so only a broken or foreign data set passes it. Above it the read is refused
/// (`ZN-S322`), never cut. At most `MAX_ZONES * (MAX_NAME + 4)` bytes are kept.
pub const MAX_ZONES: u32 = 4096;

/// Seconds between the instants an offset may change at.
const QUARTER_HOUR: u64 = 900;

/// Longest a zone name may be (the longest IANA name is 38 bytes); longer names are unknown, and the
/// table never holds one.
pub const MAX_NAME: u32 = 64;

/// The zones of one quarter hour.
#[derive(Debug)]
struct Table {
    /// The quarter hour (seconds since the epoch / 900) the offsets are true for.
    quarter: u64,
    offsets: HashMap<String, i32>,
}

#[derive(Debug, Default)]
pub struct Zones {
    table: RwLock<Option<Arc<Table>>>,
    /// Held by the one caller reading the table; holds the error of the last read that failed.
    refresh: tokio::sync::Mutex<Option<DbError>>,
    /// Reads finished, failed or not: a waiter that sees it move found the table read (or not) for it.
    reads: AtomicU64,
}

/// The quarter hour of UTC `now` falls in.
fn quarter_of(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) / QUARTER_HOUR
}

impl Zones {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The offset of `name` from UTC now, in seconds; `None` for a zone the database does not know.
    ///
    /// # Errors
    /// The database error of the table read.
    pub async fn offset(&self, db: &Db, name: &str) -> Result<Option<i32>, DbError> {
        self.offset_at(db, name, SystemTime::now()).await
    }

    /// The zone a principal works in: `name` when the database knows it, else [`UTC`].
    ///
    /// # Errors
    /// The database error of the table read.
    pub async fn known(&self, db: &Db, name: Option<&str>) -> Result<String, DbError> {
        match name {
            Some(n) if self.offset(db, n).await?.is_some() => Ok(n.to_owned()),
            _ => Ok(UTC.to_owned()),
        }
    }

    /// [`Zones::offset`] at the instant `now`: from the table of `now`'s quarter hour or a later
    /// one, read first when the one held is older (or none is held yet).
    ///
    /// # Errors
    /// The database error of the table read, shared by every caller that waited for it.
    pub async fn offset_at(
        &self,
        db: &Db,
        name: &str,
        now: SystemTime,
    ) -> Result<Option<i32>, DbError> {
        if name == UTC {
            return Ok(Some(0));
        }
        if name.is_empty() || name.len() > MAX_NAME as usize {
            return Ok(None);
        }
        let table = self.table_at(db, quarter_of(now)).await?;
        Ok(table.offsets.get(name).copied())
    }

    /// Reads the table of the current quarter hour when none is held for it, so the first requests
    /// after a start find it (`ZN_TENANT_CACHE_WARM_MS` bounds the wait at start); the number of
    /// names it holds.
    ///
    /// # Errors
    /// The database error of the table read.
    pub async fn warm(&self, db: &Db) -> Result<usize, DbError> {
        Ok(self
            .table_at(db, quarter_of(SystemTime::now()))
            .await?
            .offsets
            .len())
    }

    /// The table of `quarter` or a later one; read by one caller at a time when the one held is
    /// older.
    async fn table_at(&self, db: &Db, quarter: u64) -> Result<Arc<Table>, DbError> {
        if let Some(table) = self.current(quarter) {
            return Ok(table);
        }
        let seen = self.reads.load(Ordering::Acquire);
        // The wait is bounded by the holder's read, which runs on a shared (multiplexed) point
        // reader with no pool wait: the point statement timeout, at most one reopen of a closed
        // reader within the connect bound and one retry of the read. A request's own timeout
        // (`ZN_REQUEST_TIMEOUT_MS`; a job's visit) cuts the wait, and a caller dropped while it
        // holds the lock releases it, so the next one reads.
        let mut failed = self.refresh.lock().await;
        if let Some(table) = self.current(quarter) {
            return Ok(table);
        }
        // A read finished while this caller waited and left no table for this quarter: it failed,
        // and its error is this caller's too, so a failing database gets one read, not one each.
        if self.reads.load(Ordering::Acquire) != seen
            && let Some(e) = failed.as_ref()
        {
            return Err(e.clone());
        }
        // The offsets at the quarter's first instant, bound by this process (a database clock a
        // little behind would otherwise give the quarter before a change for the whole quarter).
        let at = i64::try_from(quarter.saturating_mul(QUARTER_HOUR)).unwrap_or(i64::MAX);
        let read = db.zone_table(at, MAX_ZONES, MAX_NAME).await;
        self.reads.fetch_add(1, Ordering::Release);
        let rows = match read {
            Ok(rows) => rows,
            Err(e) => {
                *failed = Some(e.clone());
                return Err(e);
            }
        };
        *failed = None;
        let table = Arc::new(Table {
            quarter,
            offsets: rows.into_iter().collect(),
        });
        let mut held = self.table.write().unwrap_or_else(PoisonError::into_inner);
        // Never replace a newer table with an older caller's: that caller answers from its own.
        // Not reachable today (only the lock's holder stores, and under the lock `current` already
        // served any table of this quarter or later); kept as a defence should either change.
        if held.as_ref().is_none_or(|t| t.quarter < quarter) {
            *held = Some(Arc::clone(&table));
        }
        Ok(table)
    }

    /// The table held when it is of `quarter` or later: a caller whose instant was taken just
    /// before a boundary another caller already read is answered from the newer table.
    fn current(&self, quarter: u64) -> Option<Arc<Table>> {
        // The slot holds one `Arc`, swapped whole, so a panic elsewhere cannot leave it half-written.
        let held = self.table.read().unwrap_or_else(PoisonError::into_inner);
        held.as_ref().filter(|t| t.quarter >= quarter).cloned()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_table_is_true_for_its_quarter_hour_of_utc() {
        let at = |s: u64| UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(quarter_of(at(0)), 0);
        assert_eq!(quarter_of(at(899)), 0);
        assert_eq!(quarter_of(at(900)), 1);
        assert_eq!(quarter_of(at(1_000)), 1);
        assert_eq!(quarter_of(UNIX_EPOCH - Duration::from_secs(1)), 0);
    }
}
