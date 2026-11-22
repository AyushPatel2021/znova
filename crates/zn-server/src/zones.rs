//! Users' time zones: which IANA names the database's time-zone data knows, and their offset from UTC
//! now (docs/decisions.md 2.1 params, 7.1 principal `tz`).
//!
//! Each lookup reads every zone file on the database server, so answers are cached until the next
//! quarter hour of UTC wall-clock time: offsets change only at daylight-saving transitions, and every
//! zone in use changes on a quarter hour. `UTC` never needs a lookup.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zn_auth::UTC;
use zn_sql::{Db, DbError};

/// Most zone names kept; a full cache drops expired entries first, then answers uncached.
const CAPACITY: usize = 1024;

/// Seconds between the instants a cached offset may change at.
const QUARTER_HOUR: u64 = 900;

/// Longest a zone name may be (the longest IANA name is about 30 bytes).
const MAX_NAME: usize = 64;

#[derive(Debug, Default)]
pub struct Zones {
    cache: Mutex<HashMap<String, (Option<i32>, Instant)>>,
}

/// How long an answer read at `now` stays true: until the next quarter hour of UTC.
fn ttl(now: SystemTime) -> Duration {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Duration::from_secs(QUARTER_HOUR - secs % QUARTER_HOUR)
}

impl Zones {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The offset of `name` from UTC now, in seconds; `None` for a zone the database does not know.
    ///
    /// # Errors
    /// The database error of the lookup.
    pub async fn offset(&self, db: &Db, name: &str) -> Result<Option<i32>, DbError> {
        if name == UTC {
            return Ok(Some(0));
        }
        if name.is_empty() || name.len() > MAX_NAME {
            return Ok(None);
        }
        let now = Instant::now();
        if let Some((offset, until)) = self.lock().get(name)
            && *until > now
        {
            return Ok(*offset);
        }
        let offset = db.zone_offset(name).await?;
        let until = now + ttl(SystemTime::now());
        let mut cache = self.lock();
        if cache.len() >= CAPACITY {
            cache.retain(|_, (_, until)| *until > now);
        }
        if cache.len() < CAPACITY {
            cache.insert(name.to_owned(), (offset, until));
        }
        Ok(offset)
    }

    /// The zone a principal works in: `name` when the database knows it, else [`UTC`].
    ///
    /// # Errors
    /// The database error of the lookup.
    pub async fn known(&self, db: &Db, name: Option<&str>) -> Result<String, DbError> {
        match name {
            Some(n) if self.offset(db, n).await?.is_some() => Ok(n.to_owned()),
            _ => Ok(UTC.to_owned()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (Option<i32>, Instant)>> {
        // The map holds plain values, so a panic elsewhere cannot leave it half-written.
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_last_until_the_next_quarter_hour() {
        let at = |s: u64| UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(ttl(at(0)), Duration::from_mins(15));
        assert_eq!(ttl(at(899)), Duration::from_secs(1));
        assert_eq!(ttl(at(900)), Duration::from_mins(15));
        assert_eq!(ttl(at(1_000)), Duration::from_secs(800));
    }
}
