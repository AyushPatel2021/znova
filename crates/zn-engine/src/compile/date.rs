//! Calendar dates and `$date` expressions, without a date library: the proleptic Gregorian calendar,
//! years 1 to 9999.

use std::fmt;

/// A calendar date. Always valid: built only through [`Date::new`] or arithmetic that checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: i32,
    month: u8,
    day: u8,
}

const MAX_OFFSET: u32 = 99_999;

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl Date {
    /// 1970-01-01.
    pub const UNIX_EPOCH: Date = Date {
        year: 1970,
        month: 1,
        day: 1,
    };

    /// `None` unless the date exists and the year is 1 to 9999.
    #[must_use]
    pub fn new(year: i32, month: u8, day: u8) -> Option<Date> {
        ((1..=9999).contains(&year)
            && (1..=12).contains(&month)
            && day >= 1
            && day <= days_in_month(year, month))
        .then_some(Date { year, month, day })
    }

    #[must_use]
    pub fn year(self) -> i32 {
        self.year
    }

    #[must_use]
    pub fn month(self) -> u8 {
        self.month
    }

    #[must_use]
    pub fn day(self) -> u8 {
        self.day
    }

    /// Days since 1970-01-01 (negative before), by Howard Hinnant's `days_from_civil`.
    fn to_days(self) -> i64 {
        let y = i64::from(self.year) - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let m = i64::from(self.month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    /// The inverse of [`Date::to_days`].
    fn from_days(days: i64) -> Option<Date> {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        Date::new(
            i32::try_from(year).ok()?,
            u8::try_from(month).ok()?,
            u8::try_from(day).ok()?,
        )
    }

    #[must_use]
    pub fn add_days(self, days: i64) -> Option<Date> {
        Date::from_days(self.to_days().checked_add(days)?)
    }

    /// Calendar months; the day is clamped to the end of a shorter month (Jan 31 + 1m = Feb 28/29).
    #[must_use]
    pub fn add_months(self, months: i64) -> Option<Date> {
        let total = i64::from(self.year) * 12 + i64::from(self.month) - 1 + months;
        let year = i32::try_from(total.div_euclid(12)).ok()?;
        let month = u8::try_from(total.rem_euclid(12) + 1).ok()?;
        if !(1..=9999).contains(&year) {
            return None;
        }
        Date::new(year, month, self.day.min(days_in_month(year, month)))
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// `YYYY-MM-DD`, an existing date.
#[must_use]
pub fn parse_date(s: &str) -> Option<Date> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<u32> {
        let part = s.get(r)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    Date::new(
        i32::try_from(num(0..4)?).ok()?,
        u8::try_from(num(5..7)?).ok()?,
        u8::try_from(num(8..10)?).ok()?,
    )
}

/// The last day a relative date is checked from, 2199-12-31 ([`relative`]).
const LAST_CHECKED: Date = Date {
    year: 2199,
    month: 12,
    day: 31,
};

/// Evaluate `today`, `today+3d`, `today-2w`, `today+1m`, `today-1y` against `today`.
///
/// An offset that leaves the years 1 to 9999 from 1970-01-01 or from 2199-12-31 is refused whatever
/// `today` is, so `zn check`, which reads it on its own day, and every later run give one answer.
///
/// # Errors
/// A message saying what is wrong with the expression.
pub(crate) fn relative(expr: &str, today: Date) -> Result<Date, String> {
    let Some(rest) = expr.strip_prefix("today") else {
        return Err(format!("{expr:?} does not start with today"));
    };
    if rest.is_empty() {
        return Ok(today);
    }
    let (sign, rest) = match rest.split_at_checked(1) {
        Some(("+", r)) => (1, r),
        Some(("-", r)) => (-1, r),
        _ => return Err(format!("{expr:?}: expected + or - after today")),
    };
    let Some((digits, unit)) = rest.split_at_checked(rest.len().saturating_sub(1)) else {
        return Err(format!("{expr:?}: expected a number and a unit"));
    };
    let n: u32 = match digits.parse() {
        Ok(n) if digits.bytes().all(|c| c.is_ascii_digit()) && n <= MAX_OFFSET => n,
        _ => {
            return Err(format!(
                "{expr:?}: the offset must be a whole number up to {MAX_OFFSET}"
            ));
        }
    };
    let n = i64::from(n) * sign;
    let (days, months) = match unit {
        "d" => (n, 0),
        "w" => (n * 7, 0),
        "m" => (0, n),
        "y" => (0, n * 12),
        other => return Err(format!("{expr:?}: unknown unit {other:?}")),
    };
    let from = |start: Date| start.add_days(days)?.add_months(months);
    from(Date::UNIX_EPOCH)
        .and_then(|_| from(LAST_CHECKED))
        .and_then(|_| from(today))
        .ok_or_else(|| format!("{expr:?} falls outside the years 1 to 9999"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Date {
        parse_date(s).expect("valid date")
    }

    #[test]
    fn parses_only_real_dates() {
        assert_eq!(d("2024-02-29").to_string(), "2024-02-29");
        for bad in [
            "2023-02-29",
            "2024-13-01",
            "2024-00-10",
            "2024-1-01",
            "0000-01-01",
            "2024-01-32",
            "2024/01/01",
            "+024-01-01",
            "2024-01-0a",
        ] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
        assert_eq!(Date::new(2024, 4, 31), None);
        assert_eq!(Date::new(1900, 2, 29), None);
        assert!(Date::new(2000, 2, 29).is_some());
        let x = d("2026-11-20");
        assert_eq!((x.year(), x.month(), x.day()), (2026, 11, 20));
    }

    #[test]
    fn day_numbers_round_trip() {
        assert_eq!(d("1970-01-01").to_days(), 0);
        assert_eq!(d("2000-03-01").to_days(), 11_017);
        assert_eq!(d("0001-01-01").to_days(), -719_162);
        for s in ["0001-01-01", "1969-12-31", "2024-02-29", "9999-12-31"] {
            assert_eq!(Date::from_days(d(s).to_days()), Some(d(s)), "{s}");
        }
        assert_eq!(d("9999-12-31").add_days(1), None);
        assert_eq!(d("0001-01-01").add_days(-1), None);
        assert_eq!(d("2026-11-20").add_days(i64::MAX), None);
    }

    #[test]
    fn evaluates_expressions() {
        let today = d("2024-01-31");
        let cases = [
            ("today", "2024-01-31"),
            ("today+1d", "2024-02-01"),
            ("today-31d", "2023-12-31"),
            ("today+2w", "2024-02-14"),
            ("today+1m", "2024-02-29"),
            ("today-2m", "2023-11-30"),
            ("today+13m", "2025-02-28"),
            ("today-1y", "2023-01-31"),
            ("today+0d", "2024-01-31"),
        ];
        for (expr, want) in cases {
            assert_eq!(
                relative(expr, today).map(|x| x.to_string()),
                Ok(want.to_owned()),
                "{expr}"
            );
        }
        let leap = d("2024-02-29");
        assert_eq!(relative("today+1y", leap), Ok(d("2025-02-28")));
    }

    #[test]
    fn rejects_bad_expressions() {
        let today = d("2024-01-31");
        for bad in [
            "now",
            "today+",
            "today*1d",
            "today+1",
            "today+xd",
            "today+1h",
            "today+-1d",
            "today+100000d",
            "today-9999y",
            "today+ 1d",
        ] {
            assert!(relative(bad, today).is_err(), "{bad}");
        }
        assert!(d("9999-12-01").add_months(1).is_none());
    }

    #[test]
    fn an_offset_is_refused_alike_on_every_day() {
        // The largest offset each way still inside the years 1 to 9999 from both ends, per unit. In
        // days and weeks the highest count an offset may have stays inside them.
        for ok in [
            "today+99999d",
            "today-99999d",
            "today+99999w",
            "today-99999w",
            "today+93600m",
            "today-23628m",
            "today+7800y",
            "today-1969y",
        ] {
            for day in ["1970-01-01", "2026-12-31", "2199-12-31"] {
                assert!(relative(ok, d(day)).is_ok(), "{ok} on {day}");
            }
        }
        for bad in [
            "today+93601m",
            "today-23629m",
            "today+7801y",
            "today+8000y",
            "today-1970y",
        ] {
            for day in ["1970-01-01", "2026-12-31", "2199-12-31"] {
                assert_eq!(
                    relative(bad, d(day)),
                    Err(format!("{bad:?} falls outside the years 1 to 9999")),
                    "{day}"
                );
            }
        }
    }
}
