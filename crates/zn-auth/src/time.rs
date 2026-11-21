//! Instants as microseconds since the Unix epoch, and their RFC 3339 form.
//!
//! The text form is exactly the one `zn-sql` decodes `timestamptz` into (`2026-11-20T09:30:00.25Z`: UTC,
//! fraction trimmed, no fraction when zero), so a value read back compares equal to the one written.
//! Postgres keeps microseconds, so everything here does too.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Microseconds since 1970-01-01T00:00:00Z.
pub(crate) type Micros = i64;

const DAY: i64 = 86_400_000_000;
/// Days from 0000-03-01 to 1970-01-01 in the proleptic Gregorian calendar.
const SHIFT: i64 = 719_468;

/// `t` in microseconds; instants before the epoch are negative, and the range saturates.
pub(crate) fn micros(t: SystemTime) -> Micros {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_micros()).map_or(i64::MIN, |m| -m),
    }
}

/// A duration in microseconds, saturating.
pub(crate) fn span(d: Duration) -> Micros {
    i64::try_from(d.as_micros()).unwrap_or(i64::MAX)
}

/// Civil date from days since 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + SHIFT;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// Days since 1970-01-01 of a civil date (the inverse of [`civil`]).
fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - SHIFT
}

/// The RFC 3339 text `zn-sql` binds and decodes for `timestamptz`.
pub(crate) fn format(t: Micros) -> String {
    let (y, m, d) = civil(t.div_euclid(DAY));
    let in_day = t.rem_euclid(DAY);
    let secs = in_day / 1_000_000;
    let frac = in_day % 1_000_000;
    let mut out = format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    );
    if frac > 0 {
        out.push('.');
        out.push_str(format!("{frac:06}").trim_end_matches('0'));
    }
    out.push('Z');
    out
}

/// Reads the form [`format`] writes (and `zn-sql` decodes). Anything else is `None`.
pub(crate) fn parse(s: &str) -> Option<Micros> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    if b[16] != b':' || b.last() != Some(&b'Z') {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> {
        let part = s.get(from..to)?;
        if part.bytes().all(|c| c.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let frac = match s.get(19..s.len() - 1)? {
        "" => 0,
        f if f.len() >= 2 && f.len() <= 7 && f.starts_with('.') => {
            let digits = &f[1..];
            let value = num(20, 20 + digits.len())?;
            value * 10_i64.pow(u32::try_from(7 - f.len()).ok()?)
        }
        _ => return None,
    };
    let valid = (1..=12).contains(&month)
        && day >= 1
        && hour < 24
        && minute < 60
        && second < 60
        && civil(days(year, month, day)) == (year, month, day);
    if !valid {
        return None;
    }
    let secs = days(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;
    Some(secs * 1_000_000 + frac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_the_database_decodes() {
        assert_eq!(format(0), "1970-01-01T00:00:00Z");
        assert_eq!(format(250_000), "1970-01-01T00:00:00.25Z");
        assert_eq!(format(1), "1970-01-01T00:00:00.000001Z");
        assert_eq!(format(-1), "1969-12-31T23:59:59.999999Z");
        // 2000-02-29T12:34:56Z, a leap day.
        assert_eq!(format(951_827_696_000_000), "2000-02-29T12:34:56Z");
    }

    #[test]
    fn parse_inverts_format() {
        for t in [
            0,
            1,
            -1,
            250_000,
            951_827_696_000_000,
            1_795_000_000_123_456,
            4_102_444_800_000_000,
        ] {
            assert_eq!(parse(&format(t)), Some(t), "{t}");
        }
    }

    #[test]
    fn parse_refuses_other_forms() {
        for bad in [
            "",
            "2026-11-20",
            "2026-11-20T09:30:00",
            "2026-11-20 09:30:00Z",
            "2026-11-20T09:30:00+00:00",
            "2026-13-20T09:30:00Z",
            "2026-02-30T09:30:00Z",
            "2026-11-20T24:00:00Z",
            "2026-11-20T09:60:00Z",
            "2026-11-20T09:30:60Z",
            "2026-11-20T09:30:00.Z",
            "2026-11-20T09:30:00.1234567Z",
            "2026-11-20T09:30:00.12a4Z",
            "2026/11/20T09:30:00Z",
            "2026-11-20T09-30:00Z",
            "2026-11-20T09:30-00Z",
            "2026-11-2xT09:30:00Z",
            "+026-11-20T09:30:00Z",
            "2026-11-20T09:30:00z",
            "2026-11-20T09:30:0\u{e9}Z",
            "2026-11-20T09:30:00\u{e9}Z",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        assert_eq!(
            parse("2026-11-20T09:30:00.5Z").map(|m| m % 1_000_000),
            Some(500_000)
        );
    }

    #[test]
    fn micros_and_spans_saturate() {
        assert_eq!(micros(UNIX_EPOCH), 0);
        assert_eq!(micros(UNIX_EPOCH + Duration::from_micros(7)), 7);
        assert_eq!(micros(UNIX_EPOCH - Duration::from_micros(7)), -7);
        assert_eq!(span(Duration::from_secs(2)), 2_000_000);
        assert_eq!(span(Duration::MAX), i64::MAX);
    }
}
