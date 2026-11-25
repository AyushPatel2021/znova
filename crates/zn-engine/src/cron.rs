//! Cron expressions of module schedules (docs/decisions.md "Jobs and schedules"): five fields, read in
//! UTC, and the next minute an expression fires. Our own small grammar, no dependency.
//!
//! `minute hour day-of-month month day-of-week`, separated by single spaces. Each field is a comma list
//! of items; an item is `*`, a number `n` or a range `a-b`, optionally followed by `/step`. Ranges:
//! minute 0-59, hour 0-23, day of month 1-31, month 1-12, day of week 0-7 (0 and 7 are Sunday). No
//! names, macros or `?`/`L`/`#`. As in the classic cron, when both day fields are restricted (neither
//! starts with `*`) a day matches either of them; otherwise both must match.

use std::fmt;

/// The longest expression accepted; real ones are a few dozen characters.
pub const MAX_LEN: usize = 100;

/// How far [`Cron::next_after`] looks ahead: eight years covers every leap day.
const HORIZON_DAYS: i64 = 8 * 366;

/// Why an expression is not a cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronError(pub String);

impl fmt::Display for CronError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CronError {}

/// A parsed cron expression. Each field is a bit set of the values it allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    /// Both day fields are restricted: a day matching either fires.
    either_day: bool,
}

#[derive(Clone, Copy)]
struct Spec {
    name: &'static str,
    min: u32,
    max: u32,
}

const FIELDS: [Spec; 5] = [
    Spec {
        name: "minute",
        min: 0,
        max: 59,
    },
    Spec {
        name: "hour",
        min: 0,
        max: 23,
    },
    Spec {
        name: "day of month",
        min: 1,
        max: 31,
    },
    Spec {
        name: "month",
        min: 1,
        max: 12,
    },
    Spec {
        name: "day of week",
        min: 0,
        max: 7,
    },
];

fn number(text: &str, spec: &Spec) -> Result<u32, CronError> {
    let bad = || {
        CronError(format!(
            "{:?} in the {} field is not a number from {} to {}",
            text, spec.name, spec.min, spec.max
        ))
    };
    if text.is_empty() || text.len() > 2 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let n: u32 = text.parse().map_err(|_| bad())?;
    if (spec.min..=spec.max).contains(&n) {
        Ok(n)
    } else {
        Err(bad())
    }
}

/// The bit set of one field, and whether it starts with `*`.
fn field(text: &str, spec: &Spec) -> Result<(u64, bool), CronError> {
    let mut bits = 0u64;
    for item in text.split(',') {
        let (range, step) = match item.split_once('/') {
            Some((r, s)) => {
                let step = number(s, &Spec { min: 1, ..*spec }).map_err(|_| {
                    CronError(format!(
                        "step {s:?} in the {} field is not a number from 1 to {}",
                        spec.name, spec.max
                    ))
                })?;
                (r, step)
            }
            None => (item, 1),
        };
        let (from, to) = if range == "*" {
            (spec.min, spec.max)
        } else if let Some((a, b)) = range.split_once('-') {
            let (a, b) = (number(a, spec)?, number(b, spec)?);
            if a > b {
                return Err(CronError(format!(
                    "range {range:?} in the {} field runs backwards",
                    spec.name
                )));
            }
            (a, b)
        } else if item.contains('/') {
            return Err(CronError(format!(
                "{item:?} in the {} field: a step follows * or a range a-b",
                spec.name
            )));
        } else {
            let n = number(range, spec)?;
            (n, n)
        };
        let mut v = from;
        while v <= to {
            bits |= 1 << v;
            v += step;
        }
    }
    Ok((bits, text.starts_with('*')))
}

/// Days since 1970-01-01 to (year, month 1-12, day 1-31), proleptic Gregorian.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

impl Cron {
    /// Parses an expression.
    ///
    /// # Errors
    /// What is wrong, naming the field.
    pub fn parse(text: &str) -> Result<Self, CronError> {
        if text.len() > MAX_LEN {
            return Err(CronError(format!(
                "the expression is longer than {MAX_LEN} characters"
            )));
        }
        let parts: Vec<&str> = text.split(' ').collect();
        if parts.len() != 5 || parts.iter().any(|p| p.is_empty()) {
            return Err(CronError(
                "write five fields separated by single spaces: minute hour day-of-month month \
                 day-of-week"
                    .to_owned(),
            ));
        }
        let mut sets = [(0u64, false); 5];
        for ((slot, part), spec) in sets.iter_mut().zip(&parts).zip(&FIELDS) {
            *slot = field(part, spec)?;
        }
        let [
            (minutes, _),
            (hours, _),
            (days, any_date),
            (months, _),
            (weekdays, any_weekday),
        ] = sets;
        // Day of week 7 is Sunday, like 0.
        let weekdays = (weekdays | (weekdays >> 7)) & 0x7f;
        let cron = Self {
            minutes,
            hours: u32::try_from(hours).unwrap_or(0),
            days: u32::try_from(days).unwrap_or(0),
            months: u16::try_from(months).unwrap_or(0),
            weekdays: u8::try_from(weekdays).unwrap_or(0),
            either_day: !any_date && !any_weekday,
        };
        if cron.next_after(0).is_none() {
            return Err(CronError(format!(
                "{text:?} never fires (no such day in {} years)",
                HORIZON_DAYS / 366
            )));
        }
        Ok(cron)
    }

    fn day_matches(&self, days: i64) -> bool {
        let (_, _, dom) = civil(days);
        let dow = u32::try_from((days + 4).rem_euclid(7)).unwrap_or(0);
        let on_date = self.days & (1 << dom) != 0;
        let on_weekday = self.weekdays & (1 << dow) != 0;
        if self.either_day {
            on_date || on_weekday
        } else {
            on_date && on_weekday
        }
    }

    /// The first minute after `after` (epoch seconds, UTC) the expression fires, in epoch seconds;
    /// `None` when it does not fire within eight years.
    #[must_use]
    pub fn next_after(&self, after: i64) -> Option<i64> {
        let start = after.div_euclid(60) + 1;
        let first_day = start.div_euclid(1440);
        for day in first_day..first_day + HORIZON_DAYS {
            let (_, month, _) = civil(day);
            if self.months & (1 << month) == 0 || !self.day_matches(day) {
                continue;
            }
            let from = if day == first_day {
                start.rem_euclid(1440)
            } else {
                0
            };
            for minute_of_day in from..1440 {
                let (h, m) = (minute_of_day / 60, minute_of_day % 60);
                if self.hours & (1 << h) != 0 && self.minutes & (1 << m) != 0 {
                    return Some((day * 1440 + minute_of_day) * 60);
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Epoch seconds of a UTC date and time.
    fn at(y: i64, mo: i64, d: i64, h: i64, mi: i64) -> i64 {
        let (y, mo) = if mo <= 2 { (y - 1, mo + 12) } else { (y, mo) };
        let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * (mo - 3) + 2) / 5 + d - 719_469;
        (days * 1440 + h * 60 + mi) * 60
    }

    fn next(expr: &str, after: i64) -> Option<i64> {
        Cron::parse(expr).ok().and_then(|c| c.next_after(after))
    }

    #[test]
    fn the_calendar_round_trips() {
        assert_eq!(at(1970, 1, 1, 0, 0), 0);
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(at(2024, 2, 29, 0, 0) / 86_400), (2024, 2, 29));
        assert_eq!(civil(at(2000, 3, 1, 0, 0) / 86_400), (2000, 3, 1));
        assert_eq!(civil(-1), (1969, 12, 31));
    }

    #[test]
    fn fields_fire_at_their_next_minute() {
        let t = at(2026, 11, 22, 10, 30);
        assert_eq!(next("* * * * *", t), Some(t + 60), "strictly after");
        assert_eq!(next("* * * * *", t + 59), Some(t + 60));
        assert_eq!(next("0 2 * * *", t), Some(at(2026, 11, 23, 2, 0)));
        assert_eq!(next("45 10 * * *", t), Some(at(2026, 11, 22, 10, 45)));
        assert_eq!(next("*/15 * * * *", t), Some(at(2026, 11, 22, 10, 45)));
        assert_eq!(next("0 0 1 1 *", t), Some(at(2027, 1, 1, 0, 0)));
        assert_eq!(next("0 9-17/4 * * *", t), Some(at(2026, 11, 22, 13, 0)));
        assert_eq!(next("5,10 0 * 12 *", t), Some(at(2026, 12, 1, 0, 5)));
        // 2026-11-22 is a Sunday; 1 is Monday, 7 and 0 both Sunday.
        assert_eq!(next("0 8 * * 1", t), Some(at(2026, 11, 23, 8, 0)));
        assert_eq!(next("0 12 * * 7", t), Some(at(2026, 11, 22, 12, 0)));
        assert_eq!(next("0 12 * * 0", t), next("0 12 * * 7", t));
        assert_eq!(next("0 0 29 2 *", t), Some(at(2028, 2, 29, 0, 0)));
    }

    #[test]
    fn both_day_fields_restricted_means_either() {
        let t = at(2026, 11, 22, 10, 30);
        // The 25th, or any Monday: Monday the 23rd comes first.
        assert_eq!(next("0 0 25 * 1", t), Some(at(2026, 11, 23, 0, 0)));
        // A star in one field makes the other decide alone.
        assert_eq!(next("0 0 25 * *", t), Some(at(2026, 11, 25, 0, 0)));
        assert_eq!(next("0 0 * * 1", t), Some(at(2026, 11, 23, 0, 0)));
        assert_eq!(
            next("0 0 */2 * 1", t),
            Some(at(2026, 11, 23, 0, 0)),
            "star-led"
        );
    }

    #[test]
    fn malformed_expressions_say_why() {
        let why = |e: &str| Cron::parse(e).err().map_or_else(String::new, |e| e.0);
        assert!(why("* * * *").contains("five fields"));
        assert!(why("*  * * * *").contains("five fields"));
        assert!(why("60 * * * *").contains("minute"));
        assert!(why("* 24 * * *").contains("hour"));
        assert!(why("* * 0 * *").contains("day of month"));
        assert!(why("* * * 13 *").contains("month"));
        assert!(why("* * * * 8").contains("day of week"));
        assert!(why("*/0 * * * *").contains("step"));
        assert!(why("5/2 * * * *").contains("a step follows"));
        assert!(why("10-5 * * * *").contains("backwards"));
        assert!(why("a * * * *").contains("not a number"));
        assert!(why("+1 * * * *").contains("not a number"));
        assert!(why("1,,2 * * * *").contains("not a number"));
        assert!(why("0 0 31 2 *").contains("never fires"));
        assert!(why(&"1,".repeat(60)).contains("longer"));
        assert!(Cron::parse("0 0 30 2 1").is_ok(), "Mondays still fire");
    }
}
