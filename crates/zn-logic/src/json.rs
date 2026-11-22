//! Field values in the JSON form of logic (docs/decisions.md 2.1, the "In JSON" column): what an
//! action's write set holds and what `params.args` carries. Strings for text kinds, enum keys and
//! decimals; the value itself for `json`; `true`/`false`; ids and `int` as a number when it is a safe
//! integer, else decimal text; dates as integer days since 1970-01-01; datetimes as epoch
//! milliseconds. Values read back are checked like an API write (the same rules as computes).

use serde_json::Value as Json;
use zn_engine::manifest::FieldKind;
use zn_sql::query::Value;

use crate::calendar;
use crate::values::{holds_nul, text};

/// The largest integer a JavaScript number holds exactly.
const MAX_SAFE: i64 = (1 << 53) - 1;

/// An int8 as logic sees it in JSON: a number when it is a safe integer, else its decimal text.
#[must_use]
pub fn int(i: i64) -> Json {
    if (-MAX_SAFE..=MAX_SAFE).contains(&i) {
        Json::from(i)
    } else {
        Json::String(i.to_string())
    }
}

/// An int8 given as a whole number or its decimal text (`-?[0-9]+`, no leading `+`).
#[must_use]
pub fn int_of(json: &Json) -> Option<i64> {
    match json {
        Json::Number(n) => n.as_i64(),
        Json::String(s) => {
            let digits = s.strip_prefix('-').unwrap_or(s);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                s.parse().ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// A stored value of a field of `kind` in logic's JSON form; `null` for none.
#[must_use]
pub fn to_json(kind: &FieldKind, value: Option<&Value>) -> Json {
    let Some(value) = value else {
        return Json::Null;
    };
    match (kind, value) {
        (_, Value::Bool(b)) => Json::Bool(*b),
        (_, Value::Int(i)) => int(*i),
        (_, Value::Float(x)) => serde_json::Number::from_f64(*x).map_or(Json::Null, Json::Number),
        (FieldKind::Date, Value::Date(d)) => calendar::parse_date(d).map_or(Json::Null, Json::from),
        (FieldKind::Datetime, Value::Timestamp(t)) => calendar::parse_instant(t)
            .and_then(|m| serde_json::Number::from_f64(calendar::millis_of(m)))
            .map_or(Json::Null, Json::Number),
        (_, Value::Text(s) | Value::Decimal(s) | Value::Date(s) | Value::Timestamp(s)) => {
            Json::String(s.clone())
        }
        (_, Value::Json(j)) => j.clone(),
    }
}

/// The value logic gave in JSON for a column field of `kind`; `null` is `None`. A `ref` takes a stored
/// id here; temporary labels are resolved by the caller first.
///
/// # Errors
/// Why the value does not fit the field.
pub fn from_json(kind: &FieldKind, json: &Json) -> Result<Option<Value>, String> {
    if json.is_null() {
        return Ok(None);
    }
    let value = match kind {
        FieldKind::String { .. }
        | FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url
        | FieldKind::Enum { .. }
        | FieldKind::Decimal { .. }
        | FieldKind::Money { .. } => {
            let s = json.as_str().ok_or("expected a string")?;
            text(kind, s)?
        }
        FieldKind::Json => {
            if holds_nul(json) {
                return Err("holds a NUL character".to_owned());
            }
            Value::Json(json.clone())
        }
        FieldKind::Bool => Value::Bool(json.as_bool().ok_or("expected true or false")?),
        FieldKind::Int => Value::Int(int_of(json).ok_or("expected a whole number")?),
        FieldKind::Ref { .. } => match int_of(json) {
            Some(id) if id > 0 => Value::Int(id),
            _ => return Err("expected a record id".to_owned()),
        },
        FieldKind::Date => {
            let days = json
                .as_i64()
                .and_then(|d| i32::try_from(d).ok())
                .ok_or("expected whole days since 1970-01-01")?;
            Value::Date(calendar::format_date(days).ok_or("the date is outside years 1 to 9999")?)
        }
        FieldKind::Datetime => {
            let millis = json.as_f64().ok_or("expected epoch milliseconds")?;
            let instant = calendar::micros_of(millis).and_then(calendar::format_instant);
            Value::Timestamp(instant.ok_or("the instant is not finite or outside years 1 to 9999")?)
        }
        FieldKind::RefMany { .. } | FieldKind::Children { .. } | FieldKind::File { .. } => {
            return Err("has no single value".to_owned());
        }
    };
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zn_engine::manifest::EnumValue;

    use super::*;

    fn kind(json: Json) -> FieldKind {
        serde_json::from_value(json).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn ids_are_numbers_until_unsafe() {
        assert_eq!(int(7), json!(7));
        assert_eq!(int(MAX_SAFE), json!(MAX_SAFE));
        assert_eq!(int(MAX_SAFE + 1), json!("9007199254740992"));
        assert_eq!(int(-MAX_SAFE - 1), json!("-9007199254740992"));
        assert_eq!(int_of(&json!("9007199254740992")), Some(MAX_SAFE + 1));
        assert_eq!(int_of(&json!("-3")), Some(-3));
        for bad in [
            json!(""),
            json!("-"),
            json!("+3"),
            json!("1.5"),
            json!(1.5),
            json!(true),
        ] {
            assert_eq!(int_of(&bad), None, "{bad}");
        }
    }

    #[test]
    fn values_round_trip_through_logic_json() {
        let cases = [
            (
                json!({"kind": "date"}),
                Value::Date("2000-03-01".into()),
                json!(11_017),
            ),
            (
                json!({"kind": "datetime"}),
                Value::Timestamp("1970-01-01T00:00:01.5Z".into()),
                json!(1500.0),
            ),
            (json!({"kind": "int"}), Value::Int(5), json!(5)),
            (json!({"kind": "bool"}), Value::Bool(true), json!(true)),
            (
                json!({"kind": "decimal", "precision": 8, "scale": 2}),
                Value::Decimal("1.50".into()),
                json!("1.50"),
            ),
            (
                json!({"kind": "json"}),
                Value::Json(json!({"a": [1]})),
                json!({"a": [1]}),
            ),
            (
                json!({"kind": "ref", "target": "a:b"}),
                Value::Int(3),
                json!(3),
            ),
            (json!({"kind": "text"}), Value::Text("x".into()), json!("x")),
        ];
        for (k, value, form) in cases {
            let k = kind(k);
            assert_eq!(to_json(&k, Some(&value)), form, "{k:?}");
            let back = from_json(&k, &form).map(|v| v.map(|v| to_json(&k, Some(&v))));
            assert_eq!(back, Ok(Some(form)), "{k:?}");
        }
        assert_eq!(to_json(&FieldKind::Int, None), Json::Null);
        assert_eq!(from_json(&FieldKind::Int, &Json::Null), Ok(None));
    }

    #[test]
    fn values_are_checked_like_an_api_write() {
        let status = FieldKind::Enum {
            values: vec![EnumValue {
                key: "draft".into(),
                label: "Draft".into(),
            }],
        };
        assert!(from_json(&status, &json!("gone")).is_err());
        assert!(from_json(&status, &json!(1)).is_err());
        let money = kind(json!({"kind": "decimal", "precision": 4, "scale": 2}));
        assert!(from_json(&money, &json!("1.234")).is_err());
        assert!(from_json(&money, &json!("123.4")).is_err());
        assert!(from_json(&money, &json!(1.5)).is_err());
        assert!(from_json(&kind(json!({"kind": "string", "max": 2})), &json!("abc")).is_err());
        assert!(from_json(&FieldKind::Bool, &json!(1)).is_err());
        assert!(from_json(&FieldKind::Int, &json!("x")).is_err());
        assert!(from_json(&kind(json!({"kind": "ref", "target": "a:b"})), &json!(0)).is_err());
        assert!(from_json(&FieldKind::Date, &json!("2000-01-01")).is_err());
        assert!(from_json(&FieldKind::Date, &json!(9_000_000)).is_err());
        assert!(from_json(&FieldKind::Datetime, &json!("x")).is_err());
        assert!(from_json(&FieldKind::Datetime, &json!(1e300)).is_err());
        assert!(from_json(&FieldKind::Json, &json!({"a\u{0}": 1})).is_err());
        assert!(from_json(&FieldKind::Json, &json!(["\u{0}"])).is_err());
        assert!(from_json(&FieldKind::Text, &json!("a\u{0}")).is_err());
        let many = kind(json!({"kind": "ref_many", "target": "a:b"}));
        assert!(from_json(&many, &json!([1])).is_err());
        assert_eq!(
            to_json(&FieldKind::Date, Some(&Value::Date("bad".into()))),
            Json::Null
        );
        assert_eq!(
            to_json(&FieldKind::Text, Some(&Value::Float(1.5))),
            json!(1.5)
        );
    }
}
