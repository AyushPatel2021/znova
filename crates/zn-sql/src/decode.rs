//! Turning result columns back into [`Value`]s.
//!
//! Results arrive in the binary format. Exact types become the same strings [`Value`] uses on the way
//! in: `numeric` as its canonical decimal text (`-12.3400`, the scale kept), `date` as `YYYY-MM-DD`,
//! `timestamptz` as RFC 3339 in UTC (`2026-11-20T09:30:00.25Z`, fraction trimmed). A value with no
//! such form (NaN or infinite numeric, infinite dates, years before 1 or after 9999) is a decode error
//! rather than a string that would not read back.

mod records;

use std::error::Error;
use std::fmt::Write as _;

use tokio_postgres::types::{FromSql, Type};

use crate::query::Value;

pub(crate) use records::{Field, Records, elements, fields, record};

type BoxError = Box<dyn Error + Sync + Send>;

/// One decoded result cell; `None` is SQL NULL.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Cell(pub(crate) Option<Value>);

/// Types a result column may have.
const SUPPORTED: &[Type] = &[
    Type::BOOL,
    Type::INT2,
    Type::INT4,
    Type::INT8,
    Type::FLOAT4,
    Type::FLOAT8,
    Type::TEXT,
    Type::VARCHAR,
    Type::BPCHAR,
    Type::NAME,
    Type::NUMERIC,
    Type::DATE,
    Type::TIMESTAMPTZ,
    Type::JSON,
    Type::JSONB,
];

impl<'a> FromSql<'a> for Cell {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, BoxError> {
        decode(ty, raw).map(|v| Self(Some(v)))
    }

    fn from_sql_null(_: &Type) -> Result<Self, BoxError> {
        Ok(Self(None))
    }

    fn accepts(ty: &Type) -> bool {
        SUPPORTED.contains(ty)
    }
}

/// One result cell's bytes as they came, of any type: `None` for SQL NULL. Its length is the cell's
/// share of the row's wire size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Raw<'a>(pub(crate) Option<&'a [u8]>);

impl<'a> FromSql<'a> for Raw<'a> {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, BoxError> {
        Ok(Self(Some(raw)))
    }

    fn from_sql_null(_: &Type) -> Result<Self, BoxError> {
        Ok(Self(None))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

impl Raw<'_> {
    /// The cell's bytes (0 for NULL).
    pub(crate) fn len(self) -> usize {
        self.0.map_or(0, <[u8]>::len)
    }
}

fn fixed<const N: usize>(raw: &[u8]) -> Result<[u8; N], BoxError> {
    raw.try_into()
        .map_err(|_| format!("expected {N} bytes, got {}", raw.len()).into())
}

pub(crate) fn decode(ty: &Type, raw: &[u8]) -> Result<Value, BoxError> {
    Ok(match *ty {
        Type::BOOL => Value::Bool(fixed::<1>(raw)?[0] != 0),
        Type::INT2 => Value::Int(i16::from_be_bytes(fixed(raw)?).into()),
        Type::INT4 => Value::Int(i32::from_be_bytes(fixed(raw)?).into()),
        Type::INT8 => Value::Int(i64::from_be_bytes(fixed(raw)?)),
        Type::FLOAT4 => Value::Float(f32::from_be_bytes(fixed(raw)?).into()),
        Type::FLOAT8 => Value::Float(f64::from_be_bytes(fixed(raw)?)),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => {
            Value::Text(std::str::from_utf8(raw)?.to_owned())
        }
        Type::NUMERIC => Value::Decimal(numeric(raw)?),
        Type::DATE => Value::Date(date(i32::from_be_bytes(fixed(raw)?))?),
        Type::TIMESTAMPTZ => Value::Timestamp(timestamp(i64::from_be_bytes(fixed(raw)?))?),
        Type::JSON => Value::Json(serde_json::from_slice(raw)?),
        Type::JSONB => match raw.split_first() {
            Some((1, body)) => Value::Json(serde_json::from_slice(body)?),
            _ => return Err("unknown jsonb format version".into()),
        },
        _ => return Err(format!("unsupported type {}", ty.name()).into()),
    })
}

/// Binary `numeric`: ndigits, weight, sign, dscale (each 16 bit), then base-10000 digits, most
/// significant first. The value is the sum of `digit[i] * 10000^(weight - i)`.
fn numeric(raw: &[u8]) -> Result<String, BoxError> {
    let word = |i: usize| -> Result<u16, BoxError> {
        let b = raw.get(2 * i..2 * i + 2).ok_or("numeric is truncated")?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    };
    let ndigits = usize::from(word(0)?);
    let weight = i64::from(word(1)?.cast_signed());
    let sign = word(2)?;
    let dscale = usize::from(word(3)?);
    match sign {
        0x0000 | 0x4000 => {}
        0xC000 => return Err("numeric NaN has no decimal form".into()),
        _ => return Err("infinite numeric has no decimal form".into()),
    }
    if raw.len() != 8 + 2 * ndigits {
        return Err("numeric length does not match its digit count".into());
    }
    let digits = (0..ndigits)
        .map(|i| word(4 + i))
        .collect::<Result<Vec<_>, _>>()?;
    if digits.iter().any(|d| *d > 9999) {
        return Err("numeric digit out of range".into());
    }
    // Digit group at position `p` (power 10000^p) or 0 when it is not stored.
    let group = |p: i64| -> u16 {
        usize::try_from(weight - p)
            .ok()
            .and_then(|i| digits.get(i).copied())
            .unwrap_or(0)
    };
    let mut out = String::new();
    if sign == 0x4000 && !digits.is_empty() {
        out.push('-');
    }
    if weight < 0 {
        out.push('0');
    } else {
        let _ = write!(out, "{}", group(weight));
        for p in (0..weight).rev() {
            let _ = write!(out, "{:04}", group(p));
        }
    }
    if dscale > 0 {
        out.push('.');
        let mut frac = String::with_capacity(dscale + 4);
        let mut p = -1;
        while frac.len() < dscale {
            let _ = write!(frac, "{:04}", group(p));
            p -= 1;
        }
        frac.truncate(dscale);
        out.push_str(&frac);
    }
    Ok(out)
}

/// Days from 1970-01-01 to 2000-01-01, the Postgres epoch.
const PG_EPOCH_DAYS: i64 = 10_957;

/// Civil date from days since 1970-01-01 (proleptic Gregorian).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn ymd(days_since_pg_epoch: i64) -> Result<String, BoxError> {
    let (y, m, d) = civil(days_since_pg_epoch + PG_EPOCH_DAYS);
    if !(1..=9999).contains(&y) {
        return Err("dates outside years 1 to 9999 have no four-digit ISO form".into());
    }
    Ok(format!("{y:04}-{m:02}-{d:02}"))
}

fn date(days: i32) -> Result<String, BoxError> {
    if days == i32::MAX || days == i32::MIN {
        return Err("infinite date has no ISO form".into());
    }
    ymd(days.into())
}

/// Microseconds in a day.
const DAY: i64 = 86_400_000_000;

fn timestamp(micros: i64) -> Result<String, BoxError> {
    if micros == i64::MAX || micros == i64::MIN {
        return Err("infinite timestamp has no RFC 3339 form".into());
    }
    let mut out = ymd(micros.div_euclid(DAY))?;
    let in_day = micros.rem_euclid(DAY);
    let secs = in_day / 1_000_000;
    let frac = in_day % 1_000_000;
    let _ = write!(
        out,
        "T{:02}:{:02}:{:02}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    );
    if frac > 0 {
        let digits = format!("{frac:06}");
        out.push('.');
        out.push_str(digits.trim_end_matches('0'));
    }
    out.push('Z');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(ndigits: u16, weight: i16, sign: u16, dscale: u16, digits: &[u16]) -> Vec<u8> {
        let mut v = Vec::new();
        for w in [ndigits, weight.cast_unsigned(), sign, dscale]
            .iter()
            .chain(digits)
        {
            v.extend_from_slice(&w.to_be_bytes());
        }
        v
    }

    fn dec(raw: &[u8]) -> String {
        numeric(raw).unwrap_or_else(|e| format!("error: {e}"))
    }

    #[test]
    fn numerics() {
        assert_eq!(dec(&num(0, 0, 0, 0, &[])), "0");
        assert_eq!(dec(&num(0, 0, 0, 2, &[])), "0.00");
        assert_eq!(dec(&num(1, 0, 0, 0, &[42])), "42");
        assert_eq!(dec(&num(2, 1, 0x4000, 4, &[12, 3400])), "-123400.0000");
        assert_eq!(dec(&num(2, 0, 0x4000, 4, &[12, 3400])), "-12.3400");
        assert_eq!(dec(&num(1, 2, 0, 0, &[1])), "100000000");
        assert_eq!(dec(&num(1, -2, 0, 8, &[12])), "0.00000012");
        assert_eq!(dec(&num(1, -1, 0, 2, &[5000])), "0.50");
        assert_eq!(dec(&num(2, 0, 0, 3, &[1, 2345])), "1.234");
        assert!(dec(&num(0, 0, 0xC000, 0, &[])).contains("NaN"));
        assert!(dec(&num(0, 0, 0xD000, 0, &[])).contains("infinite"));
        assert!(dec(&num(2, 0, 0, 0, &[1])).contains("length"));
        assert!(dec(&num(1, 0, 0, 0, &[10_000])).contains("range"));
        assert!(dec(&[0, 1]).contains("truncated"));
    }

    #[test]
    fn dates() {
        assert_eq!(date(0).ok(), Some("2000-01-01".into()));
        assert_eq!(date(-1).ok(), Some("1999-12-31".into()));
        assert_eq!(date(60).ok(), Some("2000-03-01".into()));
        assert_eq!(date(-10_957).ok(), Some("1970-01-01".into()));
        assert_eq!(date(-730_119).ok(), Some("0001-01-01".into()));
        assert!(date(-730_120).is_err());
        assert_eq!(date(2_920_000).ok(), Some("9994-09-09".into()));
        // 9999-12-31 is the last day with a four-digit year.
        assert_eq!(date(2_921_939).ok(), Some("9999-12-31".into()));
        assert!(date(2_921_940).is_err());
        assert!(date(3_000_000).is_err());
        assert!(date(i32::MAX).is_err());
        assert!(date(i32::MIN).is_err());
    }

    #[test]
    fn timestamps() {
        assert_eq!(timestamp(0).ok(), Some("2000-01-01T00:00:00Z".into()));
        assert_eq!(
            timestamp(-1).ok(),
            Some("1999-12-31T23:59:59.999999Z".into())
        );
        assert_eq!(
            timestamp(90_061_250_000).ok(),
            Some("2000-01-02T01:01:01.25Z".into())
        );
        assert_eq!(
            timestamp(1_000).ok(),
            Some("2000-01-01T00:00:00.001Z".into())
        );
        assert!(timestamp(i64::MAX).is_err());
        assert!(timestamp(i64::MIN).is_err());
    }

    fn cell(ty: &Type, raw: &[u8]) -> Result<Value, String> {
        Cell::from_sql(ty, raw)
            .map_err(|e| e.to_string())
            .and_then(|c| c.0.ok_or_else(|| "null".to_owned()))
    }

    #[test]
    fn scalar_types() {
        assert_eq!(cell(&Type::BOOL, &[1]), Ok(Value::Bool(true)));
        assert_eq!(cell(&Type::BOOL, &[0]), Ok(Value::Bool(false)));
        assert_eq!(
            cell(&Type::INT2, &(-3i16).to_be_bytes()),
            Ok(Value::Int(-3))
        );
        assert_eq!(cell(&Type::INT4, &7i32.to_be_bytes()), Ok(Value::Int(7)));
        assert_eq!(
            cell(&Type::INT8, &i64::MAX.to_be_bytes()),
            Ok(Value::Int(i64::MAX))
        );
        assert_eq!(
            cell(&Type::FLOAT4, &1.5f32.to_be_bytes()),
            Ok(Value::Float(1.5))
        );
        assert_eq!(
            cell(&Type::FLOAT8, &0.1f64.to_be_bytes()),
            Ok(Value::Float(0.1))
        );
        for ty in [Type::TEXT, Type::VARCHAR, Type::BPCHAR, Type::NAME] {
            assert_eq!(cell(&ty, "é".as_bytes()), Ok(Value::Text("é".into())));
        }
        assert!(cell(&Type::TEXT, &[0xff]).is_err());
        assert_eq!(
            cell(&Type::JSON, b"[1]"),
            Ok(Value::Json(serde_json::json!([1])))
        );
        assert_eq!(
            cell(&Type::JSONB, b"\x01{}"),
            Ok(Value::Json(serde_json::json!({})))
        );
        assert!(cell(&Type::JSONB, b"\x02{}").is_err());
        assert!(cell(&Type::JSONB, b"").is_err());
        assert_eq!(
            cell(&Type::NUMERIC, &num(1, 0, 0, 0, &[5])),
            Ok(Value::Decimal("5".into()))
        );
        assert_eq!(
            cell(&Type::DATE, &0i32.to_be_bytes()),
            Ok(Value::Date("2000-01-01".into()))
        );
        assert_eq!(
            cell(&Type::TIMESTAMPTZ, &0i64.to_be_bytes()),
            Ok(Value::Timestamp("2000-01-01T00:00:00Z".into()))
        );
        assert!(cell(&Type::INT8, &[1, 2]).unwrap_err().contains("8 bytes"));
        assert!(
            cell(&Type::UUID, &[0; 16])
                .unwrap_err()
                .contains("unsupported")
        );
        assert!(Cell::accepts(&Type::JSONB));
        assert!(!Cell::accepts(&Type::TIMESTAMP));
        assert_eq!(Cell::from_sql_null(&Type::INT8).ok(), Some(Cell(None)));
    }
}
