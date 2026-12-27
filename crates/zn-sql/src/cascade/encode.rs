//! The `jsonb` encoding of a delete job's check-pass values (`zn_cascade_value.vals`), the only
//! way values reach it, so the overlay read (`zn_sql::render::overlay_select`) casts each back
//! exactly (docs/decisions.md 2.2 "Deletes too big for one request", part 3b):
//!
//! - `Bool` is JSON `true` or `false`;
//! - `Int` is a JSON string of its digits, so no float touches an `int8` and 2^53 + 1 survives;
//! - `Float` is a JSON number (serde's shortest round-trip form, which `float8in` reads back
//!   exactly), except `NaN`, `Infinity`, `-Infinity` and `-0`, which are strings: JSON has no
//!   number for the first three, and a `jsonb` number is a `numeric`, which has no negative zero;
//! - `Decimal`, `Date`, `Timestamp` (RFC 3339 with its offset, so the session time zone plays no
//!   part) and `Text` are strings, as zn-sql already holds them;
//! - `Json` is wrapped, `[value]`, which the read takes element 0 of: a JSON `null` value then
//!   reads back as JSON `null`, apart from SQL `NULL`;
//! - SQL `NULL` is JSON `null` with the key present, which the read takes as `NULL` for every
//!   type (`->>` of it, and `nullif` before the `jsonb` element). An absent key means "read the
//!   live column".

use serde_json::{Map, Number, Value as Json};

use crate::ident::Ident;
use crate::query::Value;

/// One value as the overlay holds it (see the module text); `None` is SQL `NULL`.
#[must_use]
pub fn encode(value: Option<&Value>) -> Json {
    match value {
        None => Json::Null,
        Some(Value::Bool(b)) => Json::Bool(*b),
        Some(Value::Int(i)) => Json::String(i.to_string()),
        Some(Value::Float(f)) => float(*f),
        Some(Value::Text(s) | Value::Decimal(s) | Value::Date(s) | Value::Timestamp(s)) => {
            Json::String(s.clone())
        }
        Some(Value::Json(j)) => Json::Array(vec![j.clone()]),
    }
}

/// A float: a number, or the text `float8in` reads for the values a `jsonb` number cannot be.
fn float(f: f64) -> Json {
    let text = |s: &str| Json::String(s.to_owned());
    if f.is_nan() {
        text("NaN")
    } else if f.is_infinite() {
        text(if f.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        })
    } else if f.to_bits() == (-0.0_f64).to_bits() {
        text("-0")
    } else {
        // Finite, so a number always exists; the text form is what `float8in` reads anyway.
        Number::from_f64(f).map_or_else(|| Json::String(f.to_string()), Json::Number)
    }
}

/// The `vals` object of a row: each column's value under its name. A name given twice keeps its
/// last value.
pub fn vals<'a>(cells: impl IntoIterator<Item = (&'a Ident, Option<&'a Value>)>) -> Json {
    Json::Object(
        cells
            .into_iter()
            .map(|(column, value)| (column.as_str().to_owned(), encode(value)))
            .collect::<Map<String, Json>>(),
    )
}

#[cfg(test)]
mod tests;
