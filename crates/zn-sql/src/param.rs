//! Binding [`Value`]s as statement parameters.
//!
//! Every parameter is declared `text` and carries the value's text form; every placeholder in the
//! SQL has a fixed explicit cast (`$3::numeric`), so the server parses each value with the type's own
//! input function. That keeps decimals, dates and instants exact strings end to end and needs no
//! codecs of our own on the way in: the client's built-in `text` binding is all that is used.

use std::fmt::Write as _;

use crate::query::Value;

/// The kind of a value, which fixes its SQL cast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Bool,
    Int,
    Float,
    Text,
    Decimal,
    Date,
    Timestamp,
    Json,
}

impl Kind {
    pub(crate) fn of(v: &Value) -> Self {
        match v {
            Value::Bool(_) => Self::Bool,
            Value::Int(_) => Self::Int,
            Value::Float(_) => Self::Float,
            Value::Text(_) => Self::Text,
            Value::Decimal(_) => Self::Decimal,
            Value::Date(_) => Self::Date,
            Value::Timestamp(_) => Self::Timestamp,
            Value::Json(_) => Self::Json,
        }
    }

    /// The SQL type name used in casts.
    pub(crate) fn cast(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int => "int8",
            Self::Float => "float8",
            Self::Text => "text",
            Self::Decimal => "numeric",
            Self::Date => "date",
            Self::Timestamp => "timestamptz",
            Self::Json => "jsonb",
        }
    }
}

/// The text form Postgres parses for this value.
pub(crate) fn text(v: &Value) -> String {
    match v {
        Value::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        Value::Int(i) => i.to_string(),
        Value::Float(x) => float_text(*x),
        Value::Text(s) | Value::Decimal(s) | Value::Date(s) | Value::Timestamp(s) => s.clone(),
        Value::Json(j) => j.to_string(),
    }
}

fn float_text(x: f64) -> String {
    if x.is_nan() {
        "NaN".to_owned()
    } else if x.is_infinite() {
        if x > 0.0 { "Infinity" } else { "-Infinity" }.to_owned()
    } else {
        // Rust's shortest round-trip form, which float8 input reads back to the same value.
        x.to_string()
    }
}

/// An array literal (`{"1","2"}`) for values of one kind, every element quoted and escaped.
pub(crate) fn array_text<'a>(values: impl IntoIterator<Item = &'a Value>) -> String {
    let mut out = String::from("{");
    for (i, v) in values.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        for c in text(v).chars() {
            if c == '"' || c == '\\' {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
    }
    out.push('}');
    out
}

/// An `int8[]` literal for record ids. Integers need no quoting.
pub(crate) fn id_array_text(ids: &[i64]) -> String {
    let mut out = String::from("{");
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        // Writing to a String cannot fail.
        let _ = write!(out, "{id}");
    }
    out.push('}');
    out
}

/// The text forms of a statement's parameters, `None` for NULL, all bound as `text`.
pub(crate) fn texts(params: &[Option<Value>]) -> Vec<Option<String>> {
    params.iter().map(|p| p.as_ref().map(text)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_forms() {
        assert_eq!(text(&Value::Bool(true)), "true");
        assert_eq!(text(&Value::Bool(false)), "false");
        assert_eq!(text(&Value::Int(-42)), "-42");
        assert_eq!(text(&Value::Float(0.1)), "0.1");
        assert_eq!(text(&Value::Float(f64::NAN)), "NaN");
        assert_eq!(text(&Value::Float(f64::INFINITY)), "Infinity");
        assert_eq!(text(&Value::Float(f64::NEG_INFINITY)), "-Infinity");
        assert_eq!(text(&Value::Decimal("-1.50".into())), "-1.50");
        assert_eq!(
            text(&Value::Json(serde_json::json!({"a": [1]}))),
            r#"{"a":[1]}"#
        );
    }

    #[test]
    fn kinds_and_casts() {
        let all = [
            (Value::Bool(true), "bool"),
            (Value::Int(1), "int8"),
            (Value::Float(1.0), "float8"),
            (Value::Text(String::new()), "text"),
            (Value::Decimal("1".into()), "numeric"),
            (Value::Date("2026-01-01".into()), "date"),
            (
                Value::Timestamp("2026-01-01T00:00:00Z".into()),
                "timestamptz",
            ),
            (Value::Json(serde_json::Value::Null), "jsonb"),
        ];
        for (v, cast) in all {
            assert_eq!(Kind::of(&v).cast(), cast);
        }
    }

    #[test]
    fn array_literals_quote_and_escape() {
        let vals = [
            Value::Text(r#"a"b\c"#.into()),
            Value::Text("x,y}".into()),
            Value::Text("NULL".into()),
        ];
        assert_eq!(array_text(&vals), r#"{"a\"b\\c","x,y}","NULL"}"#);
        assert_eq!(array_text(&[] as &[Value]), "{}");
        assert_eq!(id_array_text(&[1, -2, 3]), "{1,-2,3}");
        assert_eq!(id_array_text(&[]), "{}");
    }

    #[test]
    fn params_are_text_or_null() {
        assert_eq!(
            texts(&[Some(Value::Int(7)), None, Some(Value::Bool(true))]),
            vec![Some("7".to_owned()), None, Some("true".to_owned())]
        );
    }
}
