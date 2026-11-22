//! Wall-clock values in UTC: today's date for `$date` filters and instants for `updated_at`.

use std::time::{SystemTime, UNIX_EPOCH};

use zn_engine::compile::Date;

const DAY: u64 = 86_400;

/// Seconds and microseconds since the Unix epoch; the epoch itself if the clock is before it.
fn since_epoch(now: SystemTime) -> (u64, u32) {
    now.duration_since(UNIX_EPOCH)
        .map_or((0, 0), |d| (d.as_secs(), d.subsec_micros()))
}

/// The UTC calendar day of `now`.
#[must_use]
pub fn date(now: SystemTime) -> Date {
    let (secs, _) = since_epoch(now);
    i64::try_from(secs / DAY)
        .ok()
        .and_then(|days| Date::UNIX_EPOCH.add_days(days))
        .unwrap_or(Date::UNIX_EPOCH)
}

/// `now` as RFC 3339 in UTC with microseconds, the precision Postgres keeps.
#[must_use]
pub fn instant(now: SystemTime) -> String {
    let (secs, micros) = since_epoch(now);
    let of_day = secs % DAY;
    format!(
        "{}T{:02}:{:02}:{:02}.{micros:06}Z",
        date(now),
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn dates_and_instants_are_utc() {
        let t = UNIX_EPOCH + Duration::from_micros(1_764_000_000_123_456);
        assert_eq!(date(t).to_string(), "2025-11-24");
        assert_eq!(instant(t), "2025-11-24T16:00:00.123456Z");
        assert_eq!(instant(UNIX_EPOCH), "1970-01-01T00:00:00.000000Z");
        let before = UNIX_EPOCH.checked_sub(Duration::from_secs(5));
        assert_eq!(before.map(date), Some(Date::UNIX_EPOCH));
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400 + 86_399);
        assert_eq!(instant(leap), "2000-02-29T23:59:59.000000Z");
    }
}
