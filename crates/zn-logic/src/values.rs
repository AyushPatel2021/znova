//! Field values between `zn-sql` [`Value`]s and logic batch columns, following
//! `zn_engine::encoding` (`docs/decisions.md` section 2.1, "Values in logic"), and the checks a
//! returned value must pass before it is written: the same rules as an API write for the kinds a
//! stored compute can return (string `max`, enum keys, decimal form and digits, JSON text, dates and
//! instants in range). The host never rounds, except instants to the microsecond.

use zn_engine::encoding::{Encoding, encoding, is_logic_decimal, system_encoding};
use zn_engine::manifest::FieldKind;
use zn_runtime::{Column, ColumnSpec, ColumnType, Values};
use zn_sql::query::Value;

use crate::calendar;

/// How a loaded value crosses: the field's encoding, or a system column's.
#[must_use]
pub fn encoding_of(kind: Option<&FieldKind>, name: &str) -> Encoding {
    match kind {
        Some(kind) => encoding(kind),
        None => system_encoding(name).unwrap_or(Encoding::Unavailable),
    }
}

/// The batch column of `rows` (one value per row, `None` for null) in `encoding`; `Err` names what
/// could not cross.
///
/// # Errors
/// A message naming what could not cross.
pub fn column(encoding: Encoding, rows: &[Option<Value>]) -> Result<Column, String> {
    let bad = |v: &Value| format!("a stored {v:?} does not cross as {encoding:?}");
    Ok(match encoding {
        Encoding::Text | Encoding::Decimal => Column::str_opt(
            rows.iter()
                .map(|v| match v {
                    None => Ok(None),
                    Some(Value::Text(s) | Value::Decimal(s)) => Ok(Some(s.clone())),
                    Some(other) => Err(bad(other)),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Encoding::JsonText => Column::str_opt(
            rows.iter()
                .map(|v| match v {
                    None => Ok(None),
                    Some(Value::Json(j)) => Ok(Some(j.to_string())),
                    Some(other) => Err(bad(other)),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Encoding::Bool => Column::bool_opt(
            rows.iter()
                .map(|v| match v {
                    None => Ok(None),
                    Some(Value::Bool(b)) => Ok(Some(*b)),
                    Some(other) => Err(bad(other)),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Encoding::Int64 => Column::i64_opt(
            rows.iter()
                .map(|v| match v {
                    None => Ok(None),
                    Some(Value::Int(i)) => Ok(Some(*i)),
                    Some(other) => Err(bad(other)),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Encoding::Days => Column::i32_opt(
            rows.iter()
                .map(|v| match v {
                    None => Ok(None),
                    Some(Value::Date(d)) => calendar::parse_date(d)
                        .map(Some)
                        .ok_or_else(|| bad(&Value::Date(d.clone()))),
                    Some(other) => Err(bad(other)),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Encoding::EpochMillis => Column::f64_opt(
            rows.iter()
                .map(|v| match v {
                    None => Ok(None),
                    Some(Value::Timestamp(t)) => calendar::parse_instant(t)
                        .map(|m| Some(calendar::millis_of(m)))
                        .ok_or_else(|| bad(&Value::Timestamp(t.clone()))),
                    Some(other) => Err(bad(other)),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Encoding::Nested | Encoding::Unavailable => {
            return Err(format!("{encoding:?} is not a plain column"));
        }
    })
}

/// The output column a stored compute of `kind` returns; `None` for a kind no compute may have.
#[must_use]
pub fn spec(name: &str, kind: &FieldKind, required: bool) -> Option<ColumnSpec> {
    let ty = match encoding(kind) {
        Encoding::Text | Encoding::Decimal | Encoding::JsonText => ColumnType::Str,
        Encoding::Bool => ColumnType::Bool,
        Encoding::Int64 => ColumnType::I64,
        Encoding::Days => ColumnType::I32,
        Encoding::EpochMillis => ColumnType::F64,
        Encoding::Nested | Encoding::Unavailable => return None,
    };
    Some(ColumnSpec {
        name: name.to_owned(),
        ty,
        nullable: !required,
    })
}

/// The value row `i` of a returned column holds for a field of `kind`, checked like an API write.
///
/// # Errors
/// A message saying why the value does not fit (the caller adds the model and field).
pub fn read(kind: &FieldKind, column: &Column, i: usize) -> Result<Option<Value>, String> {
    if !column.is_valid(i) {
        return Ok(None);
    }
    let value = match (column.values(), kind) {
        (Values::Str(v), _) => text(kind, v.get(i).ok_or("row out of range")?)?,
        (Values::Bool(v), FieldKind::Bool) => Value::Bool(*v.get(i).ok_or("row out of range")?),
        (Values::I64(v), FieldKind::Int) => Value::Int(*v.get(i).ok_or("row out of range")?),
        (Values::I64(v), FieldKind::Ref { .. }) => {
            let id = *v.get(i).ok_or("row out of range")?;
            if id <= 0 {
                return Err(format!("{id} is not a record id"));
            }
            Value::Int(id)
        }
        (Values::I32(v), FieldKind::Date) => {
            let days = *v.get(i).ok_or("row out of range")?;
            Value::Date(calendar::format_date(days).ok_or("the date is outside years 1 to 9999")?)
        }
        (Values::F64(v), FieldKind::Datetime) => {
            let millis = *v.get(i).ok_or("row out of range")?;
            let instant = calendar::micros_of(millis).and_then(calendar::format_instant);
            Value::Timestamp(instant.ok_or("the instant is not finite or outside years 1 to 9999")?)
        }
        _ => {
            return Err(format!(
                "a {:?} column does not fit the field",
                column.values().column_type()
            ));
        }
    };
    Ok(Some(value))
}

/// A string logic returned for a field of `kind`, checked like an API write.
pub(crate) fn text(kind: &FieldKind, s: &str) -> Result<Value, String> {
    match kind {
        FieldKind::String { max } => {
            if let Some(max) = max
                && s.chars().count() > usize::try_from(*max).unwrap_or(usize::MAX)
            {
                return Err(format!("longer than {max} characters"));
            }
            no_nul(s)?;
            Ok(Value::Text(s.to_owned()))
        }
        FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url => {
            no_nul(s)?;
            Ok(Value::Text(s.to_owned()))
        }
        FieldKind::Enum { values } => {
            if values.iter().any(|v| v.key == s) {
                Ok(Value::Text(s.to_owned()))
            } else {
                Err(format!("{s:?} is not one of its keys"))
            }
        }
        FieldKind::Decimal { precision, scale } => {
            decimal(s, Some((*precision, *scale)))?;
            Ok(Value::Decimal(s.to_owned()))
        }
        FieldKind::Money { .. } => {
            decimal(s, None)?;
            Ok(Value::Decimal(s.to_owned()))
        }
        FieldKind::Json => {
            let value: serde_json::Value =
                serde_json::from_str(s).map_err(|e| format!("not JSON text: {e}"))?;
            // Postgres `jsonb` refuses the NUL character in any string or key.
            if holds_nul(&value) {
                return Err("holds a NUL character".to_owned());
            }
            Ok(Value::Json(value))
        }
        _ => Err("a string column does not fit the field".to_owned()),
    }
}

fn no_nul(s: &str) -> Result<(), String> {
    if s.contains('\0') {
        Err("holds a NUL character".to_owned())
    } else {
        Ok(())
    }
}

/// A decimal in the logic form, with at most `scale` fraction digits and `precision - scale` integer
/// digits when the field has them.
fn decimal(s: &str, digits: Option<(u8, u8)>) -> Result<(), String> {
    if !is_logic_decimal(s) {
        return Err(format!("{s:?} is not a decimal (-?digits[.digits])"));
    }
    if let Some((precision, scale)) = digits {
        let body = s.trim_start_matches('-');
        let (int, frac) = body.split_once('.').unwrap_or((body, ""));
        if frac.len() > usize::from(scale) {
            return Err(format!("{s} has more than {scale} fraction digits"));
        }
        let int_digits = if int == "0" { 0 } else { int.len() };
        if int_digits > usize::from(precision.saturating_sub(scale)) {
            return Err(format!(
                "{s} does not fit precision {precision}, scale {scale}"
            ));
        }
    }
    Ok(())
}

/// Whether two stored values are the same, decimals compared by value (`1.50` is `1.5`).
#[must_use]
pub fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(Value::Decimal(x)), Some(Value::Decimal(y))) => canonical(x) == canonical(y),
        _ => a == b,
    }
}

fn canonical(s: &str) -> String {
    let (sign, body) = match s.strip_prefix('-') {
        Some(b) => ("-", b),
        None => ("", s),
    };
    let body = match body.split_once('.') {
        Some((int, frac)) => {
            let frac = frac.trim_end_matches('0');
            if frac.is_empty() {
                int.to_owned()
            } else {
                format!("{int}.{frac}")
            }
        }
        None => body.to_owned(),
    };
    if body == "0" {
        body
    } else {
        format!("{sign}{body}")
    }
}

/// Whether any string or object key inside `value` holds a NUL character, which `jsonb` refuses.
pub(crate) fn holds_nul(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(s) => s.contains('\0'),
        serde_json::Value::Array(items) => items.iter().any(holds_nul),
        serde_json::Value::Object(map) => map.iter().any(|(k, v)| k.contains('\0') || holds_nul(v)),
        _ => false,
    }
}

// ── Batch bytes while reading (RT-5) ──

/// Bytes `value` takes in a batch column of `encoding`, as the logic engine measures the batch
/// (`zn_runtime::Batch::byte_size`): a string its UTF-8 bytes plus 16 (a JSON value its compact
/// text), a fixed-width value its width, a null what its column's placeholder takes. The column's
/// name and validity bitmap are not counted (the whole batch is measured once it is built).
#[must_use]
pub fn batch_bytes(encoding: Encoding, value: Option<&Value>) -> u64 {
    const STR: u64 = 16;
    let len = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    match encoding {
        Encoding::Text | Encoding::Decimal => match value {
            Some(Value::Text(s) | Value::Decimal(s)) => STR.saturating_add(len(s.len())),
            _ => STR,
        },
        Encoding::JsonText => match value {
            Some(Value::Json(j)) => STR.saturating_add(json_len(j)),
            _ => STR,
        },
        Encoding::Bool => 1,
        Encoding::Int64 | Encoding::EpochMillis => 8,
        Encoding::Days => 4,
        Encoding::Nested | Encoding::Unavailable => 0,
    }
}

/// The bytes of `j` as compact JSON text, counted without building the text.
fn json_len(j: &serde_json::Value) -> u64 {
    struct Count(u64);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .saturating_add(u64::try_from(buf.len()).unwrap_or(u64::MAX));
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Writing into a counter cannot fail, and a JSON value always serializes.
    let _ = serde_json::to_writer(&mut count, j);
    count.0
}

#[cfg(test)]
mod tests;
