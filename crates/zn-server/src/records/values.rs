//! Field values between JSON and the query model. Decimals, money, dates and instants travel as
//! strings both ways (`docs/decisions.md` section 3), so no precision is lost in JSON numbers.

use axum::http::StatusCode;
use serde_json::Value as Json;
use zn_engine::compile::parse_date;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::Field;
use zn_sql::ddl::Decimal;
use zn_sql::query::Value;

use crate::error::{ApiError, code};

/// A stored value as JSON; NULL is `null`.
#[must_use]
pub fn to_json(value: Option<Value>) -> Json {
    match value {
        None => Json::Null,
        Some(Value::Bool(b)) => Json::Bool(b),
        Some(Value::Int(i)) => Json::from(i),
        Some(Value::Float(x)) => serde_json::Number::from_f64(x).map_or(Json::Null, Json::Number),
        Some(Value::Text(s) | Value::Decimal(s) | Value::Date(s) | Value::Timestamp(s)) => {
            Json::String(s)
        }
        Some(Value::Json(j)) => j,
    }
}

fn bad(pointer: &str, message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, code::BAD_VALUE, message).at(pointer)
}

fn text<'a>(json: &'a Json, pointer: &str, what: &str) -> Result<&'a str, ApiError> {
    let s = json
        .as_str()
        .ok_or_else(|| bad(pointer, format!("expected {what} as a string")))?;
    if s.contains('\0') {
        return Err(bad(pointer, "text cannot hold a NUL character"));
    }
    Ok(s)
}

/// `YYYY-MM-DDTHH:MM:SS[.fraction](Z|+HH:MM|-HH:MM)`, an existing date and time.
#[must_use]
pub fn is_rfc3339(s: &str) -> bool {
    let b = s.as_bytes();
    let two = |i: usize, max: u8| -> bool {
        matches!((b.get(i), b.get(i + 1)), (Some(x @ b'0'..=b'9'), Some(y @ b'0'..=b'9'))
            if (x - b'0') * 10 + (y - b'0') <= max)
    };
    if b.len() < 20 || s.get(..10).and_then(parse_date).is_none() || b[10] != b'T' {
        return false;
    }
    if !(two(11, 23) && b[13] == b':' && two(14, 59) && b[16] == b':' && two(17, 59)) {
        return false;
    }
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        let digits = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || digits > 9 {
            return false;
        }
        i += 1 + digits;
    }
    match b.get(i) {
        Some(b'Z') => i + 1 == b.len(),
        Some(b'+' | b'-') => {
            i + 6 == b.len() && two(i + 1, 23) && b[i + 3] == b':' && two(i + 4, 59)
        }
        _ => false,
    }
}

fn decimal(json: &Json, pointer: &str, digits: Option<(u8, u8)>) -> Result<Value, ApiError> {
    let s = text(json, pointer, "a decimal")?;
    let d = Decimal::new(s)
        .ok_or_else(|| bad(pointer, "expected a plain decimal such as \"-12.50\""))?;
    if let Some((precision, scale)) = digits {
        let whole = usize::from(precision.saturating_sub(scale));
        if d.integer_digits() > whole || d.fraction_digits() > usize::from(scale) {
            return Err(bad(
                pointer,
                format!("expected at most {whole} digits before the point and {scale} after it"),
            ));
        }
    }
    Ok(Value::Decimal(s.to_owned()))
}

/// The value of a column field from JSON; `null` is `None`. Required-ness is checked by the caller.
///
/// # Errors
/// `422 ZN-H409` at `pointer` when the value does not fit the field's kind.
pub fn from_json(field: &Field, json: &Json, pointer: &str) -> Result<Option<Value>, ApiError> {
    kind_from_json(&field.kind, &field.name, json, pointer)
}

/// [`from_json`] for a value of `kind` named `name` (a field or an action argument).
///
/// # Errors
/// As [`from_json`].
pub fn kind_from_json(
    kind: &FieldKind,
    name: &str,
    json: &Json,
    pointer: &str,
) -> Result<Option<Value>, ApiError> {
    if json.is_null() {
        return Ok(None);
    }
    let value = match kind {
        FieldKind::String { max } => {
            let s = text(json, pointer, "text")?;
            if let Some(max) = max
                && s.chars().count() > usize::try_from(*max).unwrap_or(usize::MAX)
            {
                return Err(bad(pointer, format!("expected at most {max} characters")));
            }
            Value::Text(s.to_owned())
        }
        // ponytail: rich text is stored as sent; the HTML sanitizer lands with the client renderer.
        FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url => Value::Text(text(json, pointer, "text")?.to_owned()),
        FieldKind::Enum { values } => {
            let s = text(json, pointer, "an enum key")?;
            if !values.iter().any(|v| v.key == s) {
                let keys: Vec<&str> = values.iter().map(|v| v.key.as_str()).collect();
                return Err(bad(pointer, format!("{s:?} is not a key"))
                    .fix(format!("use one of: {}", keys.join(", "))));
            }
            Value::Text(s.to_owned())
        }
        FieldKind::Bool => Value::Bool(
            json.as_bool()
                .ok_or_else(|| bad(pointer, "expected true or false"))?,
        ),
        FieldKind::Int => Value::Int(
            json.as_i64()
                .ok_or_else(|| bad(pointer, "expected a whole number"))?,
        ),
        FieldKind::Ref { .. } => match json.as_i64() {
            Some(id) if id > 0 => Value::Int(id),
            _ => {
                return Err(bad(
                    pointer,
                    "expected a record id (a positive whole number)",
                ));
            }
        },
        FieldKind::File { .. } => match json.as_i64() {
            Some(id) if id > 0 => Value::Int(id),
            _ => {
                return Err(bad(
                    pointer,
                    "expected a file id (a positive whole number) from an upload",
                ));
            }
        },
        FieldKind::Decimal { precision, scale } => {
            decimal(json, pointer, Some((*precision, *scale)))?
        }
        FieldKind::Money { .. } => decimal(json, pointer, None)?,
        FieldKind::Date => {
            let s = text(json, pointer, "a date")?;
            if parse_date(s).is_none() {
                return Err(bad(pointer, "expected a date as YYYY-MM-DD"));
            }
            Value::Date(s.to_owned())
        }
        FieldKind::Datetime => {
            let s = text(json, pointer, "an instant")?;
            if !is_rfc3339(s) {
                return Err(bad(
                    pointer,
                    "expected an RFC 3339 instant such as 2026-01-31T09:30:00Z",
                ));
            }
            Value::Timestamp(s.to_owned())
        }
        FieldKind::Json => {
            if holds_nul(json) {
                return Err(bad(pointer, "JSON cannot hold a NUL character"));
            }
            Value::Json(json.clone())
        }
        FieldKind::RefMany { .. } | FieldKind::Children { .. } => {
            return Err(ApiError::internal(&format!("{name} has no column value")));
        }
    };
    Ok(Some(value))
}

/// Whether any string or object key inside `json` holds a NUL character, which `jsonb` refuses.
fn holds_nul(json: &Json) -> bool {
    match json {
        Json::String(s) => s.contains('\0'),
        Json::Array(items) => items.iter().any(holds_nul),
        Json::Object(map) => map.iter().any(|(k, v)| k.contains('\0') || holds_nul(v)),
        Json::Null | Json::Bool(_) | Json::Number(_) => false,
    }
}

/// A list of record ids: positive whole numbers, repeats dropped, at most `cap`.
///
/// # Errors
/// `400 ZN-H412` over the cap, `422 ZN-H409` not a list of ids.
pub fn ids(json: &Json, pointer: &str, cap: usize) -> Result<Vec<i64>, ApiError> {
    let Some(items) = json.as_array() else {
        return Err(bad(pointer, "expected a list of record ids"));
    };
    if items.len() > cap {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            code::LIST_TOO_LONG,
            format!("the list holds {} ids, more than {cap}", items.len()),
        )
        .at(pointer)
        .fix("split the request"));
    }
    let mut out: Vec<i64> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        match item.as_i64() {
            Some(id) if id > 0 => {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            _ => {
                return Err(bad(
                    &format!("{pointer}/{i}"),
                    "expected a record id (a positive whole number)",
                ));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
