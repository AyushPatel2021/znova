//! Binding [`Value`]s as statement parameters.
//!
//! Every parameter is sent in the text format and every placeholder in the SQL carries an explicit cast
//! (`$3::numeric`), so the server parses each value with the type's own input function. That keeps
//! decimals, dates and instants exact strings end to end and needs no binary codecs on the way in.

use std::error::Error;
use std::fmt::Write as _;

use tokio_postgres::types::private::BytesMut;
use tokio_postgres::types::{Format, IsNull, ToSql, Type, to_sql_checked};

use crate::query::Value;

/// The kind of a value, which fixes its SQL cast and parameter type.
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

    fn param_type(self) -> Type {
        match self {
            Self::Bool => Type::BOOL,
            Self::Int => Type::INT8,
            Self::Float => Type::FLOAT8,
            Self::Text => Type::TEXT,
            Self::Decimal => Type::NUMERIC,
            Self::Date => Type::DATE,
            Self::Timestamp => Type::TIMESTAMPTZ,
            Self::Json => Type::JSONB,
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

/// A parameter on the wire: the value's text form, or NULL.
#[derive(Debug)]
pub(crate) struct Param(Option<String>);

impl Param {
    /// The parameter and the type declared for it in the Parse message. NULL is declared `text`; the
    /// cast in the SQL gives it its real type.
    pub(crate) fn bind(v: Option<&Value>) -> (Self, Type) {
        match v {
            Some(v) => (Self(Some(text(v))), Kind::of(v).param_type()),
            None => (Self(None), Type::TEXT),
        }
    }
}

impl ToSql for Param {
    fn to_sql(&self, _: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn Error + Sync + Send>> {
        match &self.0 {
            Some(s) => {
                out.extend_from_slice(s.as_bytes());
                Ok(IsNull::No)
            }
            None => Ok(IsNull::Yes),
        }
    }

    /// Text input accepts every type, which is the point: the server's parser does the conversion.
    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }

    to_sql_checked!();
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
            (Value::Bool(true), "bool", Type::BOOL),
            (Value::Int(1), "int8", Type::INT8),
            (Value::Float(1.0), "float8", Type::FLOAT8),
            (Value::Text(String::new()), "text", Type::TEXT),
            (Value::Decimal("1".into()), "numeric", Type::NUMERIC),
            (Value::Date("2026-01-01".into()), "date", Type::DATE),
            (
                Value::Timestamp("2026-01-01T00:00:00Z".into()),
                "timestamptz",
                Type::TIMESTAMPTZ,
            ),
            (Value::Json(serde_json::Value::Null), "jsonb", Type::JSONB),
        ];
        for (v, cast, ty) in all {
            assert_eq!(Kind::of(&v).cast(), cast);
            assert_eq!(Param::bind(Some(&v)).1, ty);
        }
        assert_eq!(Param::bind(None).1, Type::TEXT);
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
    fn params_encode_as_text_or_null() {
        let mut buf = BytesMut::new();
        let (p, ty) = Param::bind(Some(&Value::Int(7)));
        assert!(matches!(p.encode_format(&ty), Format::Text));
        assert!(Param::accepts(&Type::POINT));
        assert!(matches!(p.to_sql(&ty, &mut buf), Ok(IsNull::No)));
        assert_eq!(&buf[..], b"7");
        let (n, ty) = Param::bind(None);
        assert!(matches!(n.to_sql(&ty, &mut buf), Ok(IsNull::Yes)));
        assert!(matches!(n.to_sql_checked(&ty, &mut buf), Ok(IsNull::Yes)));
    }
}
