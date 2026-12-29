//! Binding [`Value`]s as statement parameters.
//!
//! Every parameter carries the value's text form, sent in the text format; every placeholder in the
//! SQL has a fixed explicit cast (`$3::numeric`), and the parameter is declared with the type of that
//! cast ([`declared`]), so the server parses each value once, at Bind, with the type's own input
//! function. That keeps decimals, dates and instants exact strings end to end and needs no codecs of
//! our own on the way in. Declared `text`, as every parameter was before, the cast was a coercion
//! through the input function, which for `date`, `timestamp`, `timestamptz` and every array is
//! STABLE and so ran again for each row a Filter tested, and kept partitions from being pruned while
//! planning (docs/decisions.md 3 "Values travel as text parameters with declared types", #824). A
//! placeholder whose casts the scan cannot read for sure stays `text`, the old binding.

use std::error::Error;
use std::fmt::Write as _;

// `to_sql_checked!` and `ToSql::to_sql` name the driver's own buffer type, which tokio-postgres
// exports only from its `private` module (it is `bytes::BytesMut`; no direct dependency on `bytes`).
use tokio_postgres::types::private::BytesMut;
use tokio_postgres::types::{Format, IsNull, ToSql, Type, to_sql_checked};

use crate::query::Value;

/// The kind of a value, which fixes its SQL cast. Public so a bulk insert declares each column's
/// kind (`crate::bulk::BulkModel::kinds`): a column NULL in every row keeps its type, and the text
/// depends only on the shape (docs/decisions.md 7.26 part 6, DD3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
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

/// The text forms of a statement's parameters, `None` for NULL, each sent in the text format with
/// the type [`typed`] declares.
#[must_use]
#[doc(hidden)]
pub fn texts(params: &[Option<Value>]) -> Vec<Option<Bound>> {
    params
        .iter()
        .map(|p| p.as_ref().map(|v| Bound(text(v))))
        .collect()
}

// ── declared parameter types | docs/decisions.md 3 "Values travel as text parameters with declared types" (#824) ──

/// A parameter's text form, sent in the text format whatever type the statement declares for it:
/// text is valid input for every type, parsed by the server with the declared type's input function,
/// exactly as the cast in the SQL did. Never shown: its `Debug` names no value (rule 19).
#[doc(hidden)]
pub struct Bound(String);

impl std::fmt::Debug for Bound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Bound(..)")
    }
}

impl ToSql for Bound {
    fn to_sql(
        &self,
        _ty: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn Error + Sync + Send>> {
        out.extend_from_slice(self.0.as_bytes());
        Ok(IsNull::No)
    }

    fn accepts(_ty: &Type) -> bool {
        true
    }

    fn encode_format(&self, _ty: &Type) -> Format {
        Format::Text
    }

    to_sql_checked!();
}

/// The parameters of `sql` as the client binds them: each text form (`None` for NULL) with the type
/// [`declared`] reads from `sql`. One pass over `sql`, no allocation beside the vector returned.
#[must_use]
#[doc(hidden)]
pub fn typed<'a>(texts: &'a [Option<Bound>], sql: &str) -> Vec<(&'a (dyn ToSql + Sync), Type)> {
    let mut refs: Vec<(&'a (dyn ToSql + Sync), Type)> = texts
        .iter()
        .map(|t| (t as &(dyn ToSql + Sync), Type::UNKNOWN))
        .collect();
    declare(sql, &mut refs, |r| &mut r.1);
    refs
}

/// The parameters of `texts` for a prepared statement, which carries its declared types itself: no
/// scan of the SQL.
#[must_use]
#[doc(hidden)]
pub fn untyped(texts: &[Option<Bound>]) -> Vec<&(dyn ToSql + Sync)> {
    texts.iter().map(|t| t as &(dyn ToSql + Sync)).collect()
}

/// Writes into `types` (one per parameter of `sql`, in order) the type each parameter is declared
/// with: the type of its cast (`$3::date` declares `date`, `$4::int8[]` `int8[]`) when every
/// occurrence of the placeholder carries the same cast of [`CASTS`] (optionally followed by `[]`),
/// else `text`, the old binding: a placeholder used bare, cast twice differently, cast to a type
/// outside the list or written another way (`numeric(12,2)`, `timestamp with time zone`,
/// `pg_catalog.date`), or never used. Quoted literals and identifiers are skipped; a dollar quote, an
/// `E'` string or a comment makes every parameter `text` (none of our statements binds one there, and
/// text is always correct). A `$0` or a placeholder past `types` is ignored. Linear in `sql`; no
/// allocation.
#[doc(hidden)]
pub fn declared(sql: &str, types: &mut [Type]) {
    declare(sql, types, |t| t);
}

/// The cast words a parameter may be declared with, every cast zn-sql writes today, and their types
/// and array types.
pub(crate) const CASTS: [(&str, Type, Type); 11] = [
    ("bool", Type::BOOL, Type::BOOL_ARRAY),
    ("int4", Type::INT4, Type::INT4_ARRAY),
    ("int8", Type::INT8, Type::INT8_ARRAY),
    ("float8", Type::FLOAT8, Type::FLOAT8_ARRAY),
    ("numeric", Type::NUMERIC, Type::NUMERIC_ARRAY),
    ("text", Type::TEXT, Type::TEXT_ARRAY),
    ("jsonb", Type::JSONB, Type::JSONB_ARRAY),
    ("bytea", Type::BYTEA, Type::BYTEA_ARRAY),
    ("date", Type::DATE, Type::DATE_ARRAY),
    ("timestamp", Type::TIMESTAMP, Type::TIMESTAMP_ARRAY),
    ("timestamptz", Type::TIMESTAMPTZ, Type::TIMESTAMPTZ_ARRAY),
];

/// [`declared`] over any slots holding a type (`slot` reaches it). During the pass a slot holds
/// `UNKNOWN` until its placeholder is seen and `VOID` once it must stay text; both end as `TEXT`.
fn declare<T>(sql: &str, slots: &mut [T], slot: impl Fn(&mut T) -> &mut Type) {
    for s in slots.iter_mut() {
        *slot(s) = Type::UNKNOWN;
    }
    let ok = scan(sql.as_bytes(), |n, ty| {
        let Some(s) = n.checked_sub(1).and_then(|i| slots.get_mut(i)) else {
            return;
        };
        let at = slot(s);
        *at = match ty {
            Some(ty) if *at == Type::UNKNOWN || *at == ty => ty,
            _ => Type::VOID,
        };
    });
    for s in slots.iter_mut() {
        let at = slot(s);
        if !ok || *at == Type::UNKNOWN || *at == Type::VOID {
            *at = Type::TEXT;
        }
    }
}

/// Calls `seen` with each placeholder's number and its cast's type (`None`: bare, or a cast it
/// cannot read for sure); `false` when it met a dollar quote, an `E'` string or a comment.
fn scan(b: &[u8], mut seen: impl FnMut(usize, Option<Type>)) -> bool {
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        match c {
            b'\'' => {
                if i > 0 && matches!(b[i - 1], b'E' | b'e') && (i < 2 || !ident(b[i - 2])) {
                    return false;
                }
                i = skip_quoted(b, i, b'\'');
            }
            b'"' => i = skip_quoted(b, i, b'"'),
            b'-' if b.get(i + 1) == Some(&b'-') => return false,
            b'/' if b.get(i + 1) == Some(&b'*') => return false,
            b'$' => {
                if i > 0 && ident(b[i - 1]) {
                    // Part of an identifier (`a$1`), never a placeholder.
                    i += 1;
                    continue;
                }
                let digits = b[i + 1..].iter().take_while(|d| d.is_ascii_digit()).count();
                if digits == 0 {
                    return false;
                }
                let end = i + 1 + digits;
                let n = b[i + 1..end].iter().try_fold(0_usize, |n, d| {
                    n.checked_mul(10)?.checked_add(usize::from(d - b'0'))
                });
                let (ty, next) = cast(b, end);
                if let Some(n) = n {
                    seen(n, ty);
                }
                i = next;
            }
            _ => i += 1,
        }
    }
    true
}

/// The index past the quoted run opening at `open` (a doubled quote stays inside), or the end.
fn skip_quoted(b: &[u8], open: usize, quote: u8) -> usize {
    let mut i = open + 1;
    while let Some(&c) = b.get(i) {
        if c == quote {
            if b.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    b.len()
}

/// The type of the cast right after a placeholder ending at `at` (`::word` or `::word[]` of
/// [`CASTS`], followed by nothing that would extend the type name), and the index to go on from.
fn cast(b: &[u8], at: usize) -> (Option<Type>, usize) {
    if b.get(at..at + 2) != Some(b"::") {
        return (None, at);
    }
    let start = at + 2;
    let len = b[start..]
        .iter()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .count();
    let word = &b[start..start + len];
    let mut end = start + len;
    let array = b.get(end..end + 2) == Some(b"[]");
    if array {
        end += 2;
    }
    // Anything that continues the type name: an identifier character, a typmod, a schema, a
    // second dimension, or a following word (`timestamp with time zone`).
    let extended = match b.get(end) {
        Some(c) if c.is_ascii_alphanumeric() || *c == b'_' || *c >= 0x80 => true,
        Some(b'(' | b'.' | b'[' | b'"') => true,
        _ => {
            let rest = &b[end..];
            let spaces = rest.iter().take_while(|c| c.is_ascii_whitespace()).count();
            spaces > 0
                && (word_at(&rest[spaces..], b"with") || word_at(&rest[spaces..], b"without"))
        }
    };
    let ty = (!extended)
        .then(|| CASTS.iter().find(|(name, _, _)| name.as_bytes() == word))
        .flatten()
        .map(|(_, one, many)| if array { many.clone() } else { one.clone() });
    (ty, end)
}

/// Whether `b` starts with the word `w` (any case), not followed by an identifier character.
fn word_at(b: &[u8], w: &[u8]) -> bool {
    b.get(..w.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(w))
        && b.get(w.len())
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_' || *c >= 0x80))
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
        let bound = texts(&[Some(Value::Int(7)), None, Some(Value::Bool(true))]);
        let forms: Vec<Option<&str>> = bound
            .iter()
            .map(|b| b.as_ref().map(|b| b.0.as_str()))
            .collect();
        assert_eq!(forms, vec![Some("7"), None, Some("true")]);
    }

    // ── declared parameter types (#824) ──

    /// The types `sql` declares for `n` parameters.
    fn types(sql: &str, n: usize) -> Vec<Type> {
        let mut t = vec![Type::BOOL; n];
        declared(sql, &mut t);
        t
    }

    #[test]
    fn every_listed_cast_and_its_array_declares_its_type() {
        for (name, one, many) in &CASTS {
            assert_eq!(
                types(&format!("SELECT $1::{name}"), 1),
                std::slice::from_ref(one),
                "{name}"
            );
            assert_eq!(
                types(&format!("SELECT $1::{name}[]"), 1),
                std::slice::from_ref(many),
                "{name}[]"
            );
            assert_eq!(
                types(
                    &format!("SELECT x = ANY($1::{name}[]) AND y = $2::{name}"),
                    2
                ),
                [many.clone(), one.clone()],
                "{name} in a filter"
            );
        }
        assert_eq!(
            types("SELECT $1::timestamp, $2::timestamptz", 2),
            [Type::TIMESTAMP, Type::TIMESTAMPTZ]
        );
    }

    #[test]
    fn a_placeholder_of_many_digits_is_read_whole() {
        let mut sql = String::new();
        for i in 1..=12 {
            let _ = write!(sql, " ${i}::int4");
        }
        let want = vec![Type::INT4; 12];
        assert_eq!(types(&sql, 12), want);
        assert_eq!(types("SELECT $12::date", 12)[11], Type::DATE);
        assert_eq!(
            types("SELECT $12::date", 12)[0],
            Type::TEXT,
            "never used: text"
        );
    }

    #[test]
    fn a_cast_written_another_way_stays_text() {
        for sql in [
            "SELECT $1::timestamp with time zone",
            "SELECT $1::timestamp WITH TIME ZONE",
            "SELECT $1::timestamp without time zone",
            "SELECT $1::numeric(12,2)",
            "SELECT $1::timestamp(3)",
            "SELECT $1::interval",
            "SELECT $1::pg_catalog.date",
            "SELECT $1::date[][]",
            "SELECT $1::date[1]",
            "SELECT $1::DATE",
            "SELECT $1::int8x",
            "SELECT $1:: int8",
            "SELECT $1",
            "SELECT $1 + 1",
        ] {
            assert_eq!(types(sql, 1), [Type::TEXT], "{sql}");
        }
        // A word after the cast that is not a type name's continuation keeps the type.
        assert_eq!(
            types("SELECT $1::timestamp AT TIME ZONE 'UTC'", 1),
            [Type::TIMESTAMP]
        );
        assert_eq!(types("SELECT $1::int8 within", 1), [Type::INT8]);
        assert_eq!(types("WHERE a < $1::date)", 1), [Type::DATE]);
    }

    #[test]
    fn every_use_must_carry_the_same_cast() {
        assert_eq!(types("SELECT $1::date, $1::date", 1), [Type::DATE]);
        assert_eq!(types("SELECT $1::date, $1::timestamp", 1), [Type::TEXT]);
        assert_eq!(types("SELECT $1::date, $1", 1), [Type::TEXT]);
        assert_eq!(types("SELECT $1, $1::date", 1), [Type::TEXT]);
        assert_eq!(types("SELECT $1::text, $1::int8", 1), [Type::TEXT]);
        assert_eq!(types("SELECT $1::date, $1::date[]", 1), [Type::TEXT]);
    }

    #[test]
    fn a_type_is_declared_only_when_every_use_has_one_listed_cast() {
        // Every sequence of up to three uses of $1 and $2, each bare, cast to one of three listed
        // types or written another way: $n gets a type exactly when all its uses carry the same
        // listed cast.
        let forms: [(&str, Option<Type>); 5] = [
            ("", None),
            ("::int8", Some(Type::INT8)),
            ("::date", Some(Type::DATE)),
            ("::date[]", Some(Type::DATE_ARRAY)),
            ("::numeric(4,2)", None),
        ];
        let mut sequences: Vec<Vec<usize>> = vec![vec![]];
        for _ in 0..3 {
            let longer: Vec<Vec<usize>> = sequences
                .iter()
                .filter(|s| s.len() == sequences.iter().map(Vec::len).max().unwrap_or(0))
                .flat_map(|s| {
                    (0..forms.len()).map(move |f| {
                        let mut s = s.clone();
                        s.push(f);
                        s
                    })
                })
                .collect();
            sequences.extend(longer);
        }
        let expected = |uses: &[usize]| -> Type {
            let mut it = uses.iter().map(|&f| forms[f].1.clone());
            match it.next() {
                Some(Some(first)) if it.all(|t| t.as_ref() == Some(&first)) => first,
                _ => Type::TEXT,
            }
        };
        for one in &sequences {
            for two in sequences.iter().step_by(7) {
                let mut sql = String::from("SELECT 1");
                for (a, b) in one.iter().zip(two.iter().chain(std::iter::repeat(&0))) {
                    let _ = write!(sql, ", $1{}, '$2', $2{}", forms[*a].0, forms[*b].0);
                }
                let used_two: Vec<usize> = two.iter().take(one.len()).copied().collect();
                assert_eq!(
                    types(&sql, 2),
                    [expected(one), expected(&used_two)],
                    "{sql}"
                );
            }
        }
    }

    #[test]
    fn quoted_text_is_skipped_and_quotes_or_comments_it_cannot_read_make_every_parameter_text() {
        assert_eq!(types("SELECT 'it''s $1::date', $1::int8", 1), [Type::INT8]);
        assert_eq!(
            types(r#"SELECT "zn$e1", "a""$1", $1::date"#, 1),
            [Type::DATE]
        );
        assert_eq!(
            types("SELECT 'é $1 ü', $1::date", 1),
            [Type::DATE],
            "non-ASCII literal"
        );
        assert_eq!(types("SELECT 'unclosed $1::date", 1), [Type::TEXT]);
        for sql in [
            "SELECT $zn$ body $zn$, $1::date",
            "SELECT $1::date, $$x$$",
            "SELECT E'\\n', $1::date",
            "SELECT e'x', $1::date",
            "SELECT $1::date -- note",
            "SELECT $1::date /* note */",
        ] {
            assert_eq!(types(sql, 1), [Type::TEXT], "{sql}");
        }
        // A word ending in e before a quote is no E string: `type'...'` never appears in our SQL,
        // but `$1` after it is still read.
        assert_eq!(types("SELECT date '2026-01-01', $1::date", 1), [Type::DATE]);
        // `a$1` is part of an identifier.
        assert_eq!(types("SELECT a$1, $1::date", 1), [Type::DATE]);
    }

    #[test]
    fn placeholders_out_of_range_and_empty_sql_never_panic() {
        assert_eq!(types("SELECT $0::date, $1::int8", 1), [Type::INT8]);
        assert_eq!(types("SELECT $3::date, $1::int8", 1), [Type::INT8]);
        assert_eq!(
            types("SELECT $99999999999999999999999::date", 1),
            [Type::TEXT]
        );
        assert_eq!(types("", 2), [Type::TEXT, Type::TEXT]);
        assert_eq!(types("SELECT $1::date", 0), Vec::<Type>::new());
        assert_eq!(types("$", 1), [Type::TEXT]);
        assert_eq!(types("SELECT $1::", 1), [Type::TEXT]);
        assert_eq!(types("SELECT $1:", 1), [Type::TEXT]);
    }

    #[test]
    fn bound_values_go_as_text_for_every_type_and_null_as_null()
    -> Result<(), Box<dyn Error + Sync + Send>> {
        let bound = Bound("2026-01-31".to_owned());
        for (_, one, many) in &CASTS {
            for ty in [one, many] {
                assert!(matches!(bound.encode_format(ty), Format::Text), "{ty}");
                let mut out = BytesMut::new();
                assert!(matches!(bound.to_sql_checked(ty, &mut out)?, IsNull::No));
                assert_eq!(&out[..], b"2026-01-31");
            }
        }
        let null: Option<Bound> = None;
        let mut out = BytesMut::new();
        assert!(matches!(
            null.to_sql_checked(&Type::DATE, &mut out)?,
            IsNull::Yes
        ));
        assert!(out.is_empty());
        // Never shown: the canary is in no Debug form.
        let canary = Bound("canary-4f1d".to_owned());
        assert!(!format!("{canary:?} {:?}", Some(&canary)).contains("canary-4f1d"));
        Ok(())
    }

    #[test]
    fn the_binder_declares_from_the_sql_and_a_prepared_statement_needs_no_scan() {
        let bound = texts(&[
            Some(Value::Date("2026-01-31".into())),
            None,
            Some(Value::Int(3)),
        ]);
        let refs = typed(
            &bound,
            "SELECT $1::date, $2::timestamptz, $3::int8, $1::date",
        );
        let declared: Vec<Type> = refs.iter().map(|(_, t)| t.clone()).collect();
        assert_eq!(declared, [Type::DATE, Type::TIMESTAMPTZ, Type::INT8]);
        assert_eq!(untyped(&bound).len(), 3);
    }
}
