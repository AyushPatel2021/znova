//! How field values cross into and out of module logic (docs/decisions.md section 2.1, "Values in
//! logic"). One table for every channel that builds a batch or reads a result: computes, function
//! defaults, logic constraints and actions. `spec/vectors/encoding.json` holds the same table for the
//! SDK and is checked against [`encoding`] by the contract test.

use serde::Serialize;

use crate::manifest::FieldKind;

/// The form of one field's values in a batch column (and, written as JSON, in an action's write set).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    /// An array of strings, `null` for a null row: `string`, `text`, `rich_text`, `email`, `phone`,
    /// `url`, and `enum` (the key).
    Text,
    /// An array of canonical decimal strings (`-?(0|[1-9][0-9]*)(\.[0-9]+)?`), `null` for a null row:
    /// `decimal` and `money`. Exact; never a float. Returned values must fit the field (precision and
    /// scale) and are never rounded by the host.
    Decimal,
    /// An array of JSON texts, `null` for SQL null (a stored JSON `null` is the text `"null"`): `json`.
    /// In a write set the value itself.
    JsonText,
    /// A `Uint8Array` of 0 and 1 with a validity bitmap: `bool`. In a write set `true`/`false`.
    Bool,
    /// A `BigInt64Array` with a validity bitmap: `int`, a `ref` read as its target id, and the
    /// system columns `id`, `version`, `created_by`, `updated_by`. In JSON (write sets) a number when
    /// it is a safe integer, else a decimal string; in params always a decimal string.
    Int64,
    /// An `Int32Array` of days since 1970-01-01 with a validity bitmap: `date`.
    Days,
    /// A `Float64Array` of milliseconds since the Unix epoch (UTC), microseconds in the fraction, with
    /// a validity bitmap: `datetime`, `created_at`, `updated_at`. The host rounds returned values to
    /// the microsecond.
    EpochMillis,
    /// A nested batch `{ length, offsets, cols, valid }` whose child rows carry `id` plus the declared
    /// sub-paths: `ref_many` and `children` always, a `ref` when the call declares a path through it
    /// (zero child rows for a null reference). Never null; an empty relation owns no child rows.
    Nested,
    /// Not available to logic: `file` (files go through the files service).
    Unavailable,
}

/// How values of `kind` cross into logic when the call names the field itself (a `ref` with paths
/// through it crosses as [`Encoding::Nested`] instead).
#[must_use]
pub fn encoding(kind: &FieldKind) -> Encoding {
    match kind {
        FieldKind::String { .. }
        | FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url
        | FieldKind::Enum { .. } => Encoding::Text,
        FieldKind::Decimal { .. } | FieldKind::Money { .. } => Encoding::Decimal,
        FieldKind::Json => Encoding::JsonText,
        FieldKind::Bool => Encoding::Bool,
        FieldKind::Int | FieldKind::Ref { .. } => Encoding::Int64,
        FieldKind::Date => Encoding::Days,
        FieldKind::Datetime => Encoding::EpochMillis,
        FieldKind::RefMany { .. } | FieldKind::Children { .. } => Encoding::Nested,
        FieldKind::File { .. } => Encoding::Unavailable,
    }
}

/// How a system column crosses into logic; `None` for `tenant_id`, which logic never sees.
#[must_use]
pub fn system_encoding(column: &str) -> Option<Encoding> {
    match column {
        "id" | "version" | "created_by" | "updated_by" => Some(Encoding::Int64),
        "created_at" | "updated_at" => Some(Encoding::EpochMillis),
        _ => None,
    }
}

/// The decimal text logic receives and must return: `-?(0|[1-9][0-9]*)(\.[0-9]+)?`, ASCII digits,
/// no exponent, no leading zeros, no sign but `-`.
#[must_use]
pub fn is_logic_decimal(s: &str) -> bool {
    let body = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = match body.split_once('.') {
        Some((int, frac)) => (int, Some(frac)),
        None => (body, None),
    };
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit());
    digits(int) && (int == "0" || !int.starts_with('0')) && frac.is_none_or(digits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physical::SYSTEM_COLUMNS;

    #[test]
    fn every_system_column_but_the_tenant_has_an_encoding() {
        for column in SYSTEM_COLUMNS {
            assert_eq!(
                system_encoding(column).is_some(),
                column != "tenant_id",
                "{column}"
            );
        }
        assert_eq!(system_encoding("nope"), None);
    }

    #[test]
    fn decimals_are_never_floats_and_files_never_cross() {
        let money = FieldKind::Money {
            currency: "currency".into(),
        };
        assert_eq!(encoding(&money), Encoding::Decimal);
        let file = FieldKind::File {
            max_bytes: None,
            mime: Vec::new(),
            encodings: crate::manifest::Unbuilt::default(),
        };
        assert_eq!(encoding(&file), Encoding::Unavailable);
        assert_eq!(
            serde_json::to_value(Encoding::EpochMillis).ok(),
            Some(serde_json::json!("epoch_millis"))
        );
    }
}
