//! Shipped values (`docs/structure.md` section 3): the record API's create encoding read into
//! stored values, checked like an API write and like zn-build's data check
//! (`packages/sdk/src/data-check.ts`; decimals as strings, ISO dates, ISO date-times with an
//! offset, enum keys, safe integers), and `$key` references.

use serde_json::Value as Json;
use zn_engine::manifest::FieldKind;
use zn_logic::calendar;
use zn_sql::query::Value;

/// The largest integer a JavaScript number holds exactly: an `int` beyond it would not survive logic.
const MAX_SAFE: i64 = (1 << 53) - 1;

/// A reference to a shipped record: `{"$key": "<module>.<key>"}`; the target model is the field's.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyRef {
    pub module: String,
    pub key: String,
}

/// One shipped value of a field, references not resolved yet.
#[derive(Debug, Clone, PartialEq)]
pub enum Shipped {
    /// A column field's stored value; `None` for null.
    Column(Option<Value>),
    /// A `ref`; `None` for null.
    Ref(Option<KeyRef>),
    /// A `ref_many`'s targets.
    Links(Vec<KeyRef>),
}

/// Whether `s` is `snake_case`: a lowercase letter, then lowercase letters, digits and `_`.
#[must_use]
pub fn snake(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A `{"$key": "<module>.<key>"}` reference.
///
/// # Errors
/// What is wrong with it, in words.
pub fn key_ref(json: &Json) -> Result<KeyRef, String> {
    let shape = || r#"a reference is {"$key": "<module>.<key>"}"#.to_owned();
    let Some(map) = json.as_object().filter(|m| m.len() == 1) else {
        return Err(shape());
    };
    let Some(text) = map.get("$key").and_then(Json::as_str) else {
        return Err(shape());
    };
    match text.split_once('.') {
        Some((module, key)) if snake(module) && snake(key) => Ok(KeyRef {
            module: module.to_owned(),
            key: key.to_owned(),
        }),
        _ => Err(shape()),
    }
}

/// The shipped value of a field of `kind` from `json`; `visible` are the modules a reference may
/// name (the shipping module and its `depends`).
///
/// # Errors
/// What is wrong with the value, in words.
pub fn shipped(kind: &FieldKind, json: &Json, visible: &[&str]) -> Result<Shipped, String> {
    let reference = |item: &Json| -> Result<KeyRef, String> {
        let r = key_ref(item)?;
        if visible.contains(&r.module.as_str()) {
            Ok(r)
        } else {
            Err(format!(
                "{}.{} names neither this module nor one in its depends",
                r.module, r.key
            ))
        }
    };
    match kind {
        FieldKind::Ref { .. } if json.is_null() => Ok(Shipped::Ref(None)),
        FieldKind::Ref { .. } => reference(json).map(|r| Shipped::Ref(Some(r))),
        FieldKind::RefMany { .. } if json.is_null() => Ok(Shipped::Links(vec![])),
        FieldKind::RefMany { .. } => match json.as_array() {
            Some(items) => items
                .iter()
                .map(reference)
                .collect::<Result<_, _>>()
                .map(Shipped::Links),
            None => Err("a list of references".to_owned()),
        },
        _ => column(kind, json).map(Shipped::Column),
    }
}

/// The stored value of a column field of `kind` from `json`; `None` for null.
///
/// # Errors
/// What is wrong with the value, in words; `children`, `file` and relations are not column values.
pub fn column(kind: &FieldKind, json: &Json) -> Result<Option<Value>, String> {
    if json.is_null() {
        return Ok(None);
    }
    let text = || {
        json.as_str()
            .filter(|s| !s.contains('\0'))
            .ok_or_else(|| "a string without NUL characters".to_owned())
    };
    let value = match kind {
        FieldKind::String { max } => {
            let s = text()?;
            if let Some(max) = max
                && s.chars().count() > usize::try_from(*max).unwrap_or(usize::MAX)
            {
                return Err(format!("longer than {max} characters"));
            }
            Value::Text(s.to_owned())
        }
        FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url => Value::Text(text()?.to_owned()),
        FieldKind::Enum { values } => {
            let s = text()?;
            if !values.iter().any(|v| v.key == s) {
                let keys: Vec<&str> = values.iter().map(|v| v.key.as_str()).collect();
                return Err(format!("one of {}", keys.join(", ")));
            }
            Value::Text(s.to_owned())
        }
        FieldKind::Bool => Value::Bool(json.as_bool().ok_or("true or false")?),
        FieldKind::Int => Value::Int(
            json.as_i64()
                .filter(|i| (-MAX_SAFE..=MAX_SAFE).contains(i))
                .ok_or("a whole number")?,
        ),
        FieldKind::Decimal { precision, scale } => {
            let s = json.as_str().ok_or("a decimal string")?;
            decimal(s, Some((*precision, *scale)))?;
            Value::Decimal(s.to_owned())
        }
        FieldKind::Money { .. } => {
            let s = json.as_str().ok_or("a decimal string")?;
            decimal(s, None)?;
            Value::Decimal(s.to_owned())
        }
        FieldKind::Date => {
            let s = json.as_str().filter(|s| calendar::parse_date(s).is_some());
            Value::Date(s.ok_or("an ISO date")?.to_owned())
        }
        FieldKind::Datetime => {
            let micros = json.as_str().and_then(instant);
            let text = micros.and_then(calendar::format_instant);
            Value::Timestamp(text.ok_or("an ISO date-time with an offset")?)
        }
        FieldKind::Json => {
            if holds_nul(json) {
                return Err("JSON without NUL characters".to_owned());
            }
            Value::Json(json.clone())
        }
        FieldKind::Ref { .. } | FieldKind::RefMany { .. } => {
            return Err("a reference is not a column value".to_owned());
        }
        FieldKind::Children { .. } | FieldKind::File { .. } => {
            return Err("children and file fields are not written by data files".to_owned());
        }
    };
    Ok(Some(value))
}

/// `-?(0|[1-9][0-9]*)(.[0-9]+)?`, with at most `scale` fraction digits and `precision - scale`
/// integer digits when given (a lone `0` before the point counts none, as Postgres `numeric` does).
fn decimal(s: &str, digits: Option<(u8, u8)>) -> Result<(), String> {
    let body = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let all_digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    let int_ok = all_digits(int) && (int == "0" || !int.starts_with('0'));
    if !int_ok || frac.is_some_and(|f| !all_digits(f)) {
        return Err("a decimal string".to_owned());
    }
    if let Some((precision, scale)) = digits {
        let int_digits = if int == "0" { 0 } else { int.len() };
        let frac_digits = frac.map_or(0, str::len);
        if frac_digits > usize::from(scale)
            || int_digits > usize::from(precision.saturating_sub(scale))
        {
            return Err(format!("{s} does not fit decimal({precision}, {scale})"));
        }
    }
    Ok(())
}

/// Microseconds since the epoch of `YYYY-MM-DDTHH:MM[:SS[.ffffff]]` followed by `Z` or `+HH:MM` /
/// `-HH:MM`; `None` for anything else.
fn instant(s: &str) -> Option<i64> {
    let (local, offset_minutes) = if let Some(local) = s.strip_suffix('Z') {
        (local, 0)
    } else {
        let at = s.len().checked_sub(6)?;
        let (local, zone) = (s.get(..at)?, s.get(at..)?);
        let sign = match zone.as_bytes().first() {
            Some(b'+') => 1,
            Some(b'-') => -1,
            _ => return None,
        };
        let (h, m) = zone.get(1..)?.split_once(':')?;
        let two = |t: &str| -> Option<i64> {
            (t.len() == 2 && t.bytes().all(|b| b.is_ascii_digit()))
                .then(|| t.parse().ok())
                .flatten()
        };
        let (h, m) = (two(h)?, two(m)?);
        if h > 23 || m > 59 {
            return None;
        }
        (local, sign * (h * 60 + m))
    };
    let (date, clock) = local.split_once('T')?;
    // `HH:MM` gains `:00`; seconds and fractions pass through to the UTC parser.
    let clock = if clock.len() == 5 {
        format!("{clock}:00")
    } else {
        clock.to_owned()
    };
    let utc = calendar::parse_instant(&format!("{date}T{clock}Z"))?;
    utc.checked_sub(offset_minutes.checked_mul(60_000_000)?)
}

fn holds_nul(json: &Json) -> bool {
    match json {
        Json::String(s) => s.contains('\0'),
        Json::Array(items) => items.iter().any(holds_nul),
        Json::Object(map) => map.iter().any(|(k, v)| k.contains('\0') || holds_nul(v)),
        Json::Null | Json::Bool(_) | Json::Number(_) => false,
    }
}

#[cfg(test)]
mod tests;
