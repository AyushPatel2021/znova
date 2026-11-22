//! Dates and instants between the forms `zn-sql` reads and writes (`YYYY-MM-DD`, RFC 3339 in UTC with
//! the fraction trimmed) and the forms logic sees (days since 1970-01-01, epoch milliseconds with
//! microseconds in the fraction; `docs/decisions.md` section 2.1). Proleptic Gregorian calendar, years 1
//! to 9999, the range `zn-sql` decodes.

const MICROS_PER_DAY: i64 = 86_400_000_000;

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn digits(s: &str) -> Option<i64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of `YYYY-MM-DD`; `None` for anything else.
#[must_use]
pub fn parse_date(s: &str) -> Option<i32> {
    let mut parts = s.split('-');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let (year, month, day) = (digits(y)?, digits(m)?, digits(d)?);
    let valid = (1..=9999).contains(&year)
        && (1..=12).contains(&month)
        && (1..=days_in_month(year, month)).contains(&day);
    valid
        .then(|| i32::try_from(days_from_civil(year, month, day)).ok())
        .flatten()
}

/// `YYYY-MM-DD` of days since 1970-01-01; `None` outside years 1 to 9999.
#[must_use]
pub fn format_date(days: i32) -> Option<String> {
    let (y, m, d) = civil_from_days(i64::from(days));
    (1..=9999)
        .contains(&y)
        .then(|| format!("{y:04}-{m:02}-{d:02}"))
}

/// Microseconds since the Unix epoch of an RFC 3339 instant in UTC (`Z`), as `zn-sql` decodes them.
#[must_use]
pub fn parse_instant(s: &str) -> Option<i64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let days = i64::from(parse_date(date)?);
    let (clock, fraction) = match time.split_once('.') {
        Some((c, f)) => (c, Some(f)),
        None => (time, None),
    };
    let mut parts = clock.split(':');
    let (h, m, sec) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || h.len() != 2 || m.len() != 2 || sec.len() != 2 {
        return None;
    }
    let (h, m, sec) = (digits(h)?, digits(m)?, digits(sec)?);
    if h > 23 || m > 59 || sec > 59 {
        return None;
    }
    let micros = match fraction {
        Some(f) if f.len() <= 6 => digits(f)? * 10i64.pow(6 - u32::try_from(f.len()).ok()?),
        Some(_) => return None,
        None => 0,
    };
    Some(days * MICROS_PER_DAY + ((h * 60 + m) * 60 + sec) * 1_000_000 + micros)
}

/// The RFC 3339 form `zn-sql` decodes to: UTC, the fraction without trailing zeros, none when zero.
#[must_use]
pub fn format_instant(micros: i64) -> Option<String> {
    let days = i32::try_from(micros.div_euclid(MICROS_PER_DAY)).ok()?;
    let rest = micros.rem_euclid(MICROS_PER_DAY);
    let date = format_date(days)?;
    let secs = rest / 1_000_000;
    let frac = rest % 1_000_000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let mut out = format!("{date}T{h:02}:{m:02}:{s:02}");
    if frac != 0 {
        let text = format!("{frac:06}");
        out.push('.');
        out.push_str(text.trim_end_matches('0'));
    }
    out.push('Z');
    Some(out)
}

/// Epoch milliseconds (microseconds in the fraction) of microseconds since the epoch.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "exact to the microsecond within about 285 years of 1970, to tens of microseconds at the \
              ends of years 1 to 9999; logic receives datetimes as Float64 milliseconds by contract"
)]
pub fn millis_of(micros: i64) -> f64 {
    micros as f64 / 1000.0
}

/// Microseconds of epoch milliseconds, rounded to the microsecond; `None` when not finite or out of
/// range.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is rounded and range-checked first"
)]
pub fn micros_of(millis: f64) -> Option<i64> {
    let micros = (millis * 1000.0).round();
    (micros.is_finite() && micros.abs() < 4e17).then_some(micros as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip() {
        assert_eq!(parse_date("1970-01-01"), Some(0));
        assert_eq!(parse_date("1969-12-31"), Some(-1));
        assert_eq!(parse_date("2000-03-01"), Some(11_017));
        assert_eq!(format_date(11_017).as_deref(), Some("2000-03-01"));
        assert_eq!(
            parse_date("2024-02-29").and_then(format_date).as_deref(),
            Some("2024-02-29")
        );
        assert_eq!(
            parse_date("0001-01-01").and_then(format_date).as_deref(),
            Some("0001-01-01")
        );
        for bad in [
            "2023-02-29",
            "2023-13-01",
            "2023-1-01",
            "0000-01-01",
            "2023-01-01x",
            "a-b-c",
            "",
        ] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
        assert_eq!(format_date(i32::MAX), None);
    }

    #[test]
    fn instants_round_trip_in_the_decoded_form() {
        for s in [
            "1970-01-01T00:00:00Z",
            "2026-11-20T09:30:00.25Z",
            "2000-01-01T00:00:00.000001Z",
            "1969-12-31T23:59:59.5Z",
        ] {
            assert_eq!(
                parse_instant(s).and_then(format_instant).as_deref(),
                Some(s),
                "{s}"
            );
        }
        assert_eq!(parse_instant("1970-01-01T00:00:01Z"), Some(1_000_000));
        for bad in [
            "1970-01-01T00:00:00",
            "1970-01-01 00:00:00Z",
            "1970-01-01T24:00:00Z",
            "1970-01-01T00:00:00.1234567Z",
        ] {
            assert_eq!(parse_instant(bad), None, "{bad}");
        }
        assert_eq!(format_instant(i64::MAX), None);
    }

    #[test]
    fn millis_keep_microseconds() {
        assert!((millis_of(1_500) - 1.5).abs() < f64::EPSILON);
        assert_eq!(micros_of(1.5), Some(1_500));
        assert_eq!(micros_of(0.0004), Some(0));
        assert_eq!(micros_of(f64::NAN), None);
        assert_eq!(micros_of(f64::INFINITY), None);
        assert_eq!(micros_of(1e18), None);
    }
}
