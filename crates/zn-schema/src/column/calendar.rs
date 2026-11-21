//! Checks for date and timestamp defaults, so Postgres never refuses one at apply time.

/// `YYYY-MM-DD` naming a real calendar day from year 1 to 9999 (leap years included).
pub(crate) fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let (Some(year), Some(month), Some(day)) =
        (number(&b[0..4]), number(&b[5..7]), number(&b[8..10]))
    else {
        return false;
    };
    year >= 1 && (1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month)
}

/// Full RFC 3339: a date, `T` (or a space), `HH:MM:SS`, optional fraction, then `Z` or `+HH:MM` /
/// `-HH:MM`. A timestamp without an offset is refused: its meaning would depend on the server.
pub(crate) fn is_rfc3339(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 20
        || !s.is_char_boundary(10)
        || !is_date(&s[..10])
        || !matches!(b[10], b'T' | b't' | b' ')
    {
        return false;
    }
    if !is_clock(&b[11..19]) {
        return false;
    }
    let mut rest = &b[19..];
    if let Some(fraction) = rest.strip_prefix(b".") {
        let digits = fraction.iter().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return false;
        }
        rest = &fraction[digits..];
    }
    match rest {
        [b'Z' | b'z'] => true,
        [b'+' | b'-', offset @ ..] => {
            offset.len() == 5 && offset[2] == b':' && hours_minutes(offset)
        }
        _ => false,
    }
}

/// `HH:MM:SS`; second 60 is a leap second.
fn is_clock(b: &[u8]) -> bool {
    b.len() == 8
        && b[2] == b':'
        && b[5] == b':'
        && hours_minutes(&b[..5])
        && number(&b[6..8]).is_some_and(|s| s <= 60)
}

/// `HH:MM` with hours 0 to 23 and minutes 0 to 59.
fn hours_minutes(b: &[u8]) -> bool {
    number(&b[0..2]).is_some_and(|h| h <= 23) && number(&b[3..5]).is_some_and(|m| m <= 59)
}

fn number(digits: &[u8]) -> Option<u32> {
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(digits.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0')))
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::{is_date, is_rfc3339};

    #[test]
    fn dates_are_real_calendar_days() {
        for good in [
            "2026-12-31",
            "2024-02-29",
            "2000-02-29",
            "0001-01-01",
            "2026-04-30",
        ] {
            assert!(is_date(good), "{good}");
        }
        for bad in [
            "2026-02-29",
            "1900-02-29",
            "2026-04-31",
            "2026-13-01",
            "2026-00-10",
            "2026-10-00",
            "0000-01-01",
            "2026-1-01",
            "2026/01/01",
            "2026-0a-01",
            "26-01-01",
        ] {
            assert!(!is_date(bad), "{bad}");
        }
    }

    #[test]
    fn timestamps_need_a_full_time_and_an_offset() {
        for good in [
            "2026-02-28T10:00:00Z",
            "2026-02-28t10:00:00z",
            "2026-02-28 23:59:60+01:00",
            "2026-02-28T10:00:00.123456-05:30",
        ] {
            assert!(is_rfc3339(good), "{good}");
        }
        for bad in [
            "2026-02-28",
            "2026-02-28T10:00:00",
            "2026-02-28T10:00Z",
            "2026-02-28X10:00:00Z",
            "2026-02-30T10:00:00Z",
            "2026-02-28T24:00:00Z",
            "2026-02-28T10:60:00Z",
            "2026-02-28T10:00:61Z",
            "2026-02-28T10:00:00.Z",
            "2026-02-28T10:00:00+0100",
            "2026-02-28T10:00:00+24:00",
            "2026-02-28T10:00:00+01:60",
            "2026-02-28T10:00:00ZZ",
            "2026-02-2éT10:00:00Z",
        ] {
            assert!(!is_rfc3339(bad), "{bad}");
        }
    }
}
