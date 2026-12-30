//! How a field is stored: its column type, its default as a DDL literal, and the system columns.

use serde_json::Value;
use zn_engine::manifest::{Field, FieldKind};
use zn_engine::physical::SYSTEM_COLUMNS;
use zn_sql::Ident;
use zn_sql::ddl::{
    Column, ColumnType, Decimal, DefaultExpr, Generated, Identity, Json, Literal, SqlText,
    TableColumn,
};

mod calendar;

use calendar::{is_date, is_rfc3339};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Storage<'a> {
    /// Children and non-stored computes: nothing in the database.
    None,
    Column(ColumnType),
    /// `ref_many`: a link table to `target`.
    Link {
        target: &'a str,
    },
}

pub(crate) fn storage(field: &Field) -> Storage<'_> {
    if field.compute.as_ref().is_some_and(|c| !c.store) {
        return Storage::None;
    }
    let ty = match &field.kind {
        FieldKind::Children { .. } => return Storage::None,
        FieldKind::RefMany { target } => return Storage::Link { target },
        FieldKind::String { .. }
        | FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url
        | FieldKind::Enum { .. } => ColumnType::Text,
        FieldKind::Bool => ColumnType::Boolean,
        // A file field references its `zn_file` row (decisions 7.8 "A file field is a reference").
        FieldKind::Int | FieldKind::Ref { .. } | FieldKind::File { .. } => ColumnType::Bigint,
        FieldKind::Decimal { precision, scale } => {
            ColumnType::Numeric(Some((u16::from(*precision), u16::from(*scale))))
        }
        FieldKind::Money { .. } => ColumnType::Numeric(None),
        FieldKind::Date => ColumnType::Date,
        FieldKind::Datetime => ColumnType::Timestamptz,
        FieldKind::Json => ColumnType::Jsonb,
    };
    Storage::Column(ty)
}

/// `Err` with the reason when precision or scale are outside what Postgres stores (the manifest's
/// `u8` precision is always below the Postgres maximum of 1000).
pub(crate) fn decimal_range(kind: &FieldKind) -> Result<(), String> {
    match kind {
        FieldKind::Decimal { precision, scale } if *precision == 0 || scale > precision => Err(
            format!("decimal({precision}, {scale}) needs precision >= 1 and scale <= precision"),
        ),
        _ => Ok(()),
    }
}

/// The field's default as a literal for its column; `Ok(None)` when it has none.
///
/// # Errors
/// The reason the default does not fit the kind.
pub(crate) fn default_literal(field: &Field) -> Result<Option<Literal>, String> {
    let Some(value) = field.default.as_ref().filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let text = |v: &Value| {
        v.as_str()
            .ok_or_else(|| format!("default {v} must be a string"))
            .and_then(|s| SqlText::new(s).ok_or_else(|| "default contains NUL".to_owned()))
    };
    let literal = match &field.kind {
        FieldKind::String { max } => {
            let s = text(value)?;
            if let Some(max) = max {
                let chars = s.as_str().chars().count();
                if chars > usize::try_from(*max).unwrap_or(usize::MAX) {
                    return Err(format!(
                        "default is {chars} characters, longer than max {max}"
                    ));
                }
            }
            Literal::Text(s)
        }
        FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url => Literal::Text(text(value)?),
        FieldKind::Enum { values } => {
            let s = text(value)?;
            if !values.iter().any(|v| v.key == s.as_str()) {
                let keys: Vec<&str> = values.iter().map(|v| v.key.as_str()).collect();
                return Err(format!(
                    "default {:?} is not one of {}",
                    s.as_str(),
                    keys.join(", ")
                ));
            }
            Literal::Text(s)
        }
        FieldKind::Date => {
            let s = text(value)?;
            if !is_date(s.as_str()) {
                return Err(format!(
                    "default {:?} is not a YYYY-MM-DD calendar date",
                    s.as_str()
                ));
            }
            Literal::Text(s)
        }
        FieldKind::Datetime => {
            let s = text(value)?;
            if !is_rfc3339(s.as_str()) {
                return Err(format!(
                    "default {:?} is not an RFC 3339 timestamp with an offset, like 2026-01-31T09:00:00Z",
                    s.as_str()
                ));
            }
            Literal::Text(s)
        }
        FieldKind::Bool => Literal::Bool(
            value
                .as_bool()
                .ok_or_else(|| format!("default {value} must be true or false"))?,
        ),
        FieldKind::Int => Literal::Int(
            value
                .as_i64()
                .ok_or_else(|| format!("default {value} must be a 64-bit integer"))?,
        ),
        FieldKind::Decimal { precision, scale } => {
            let d = decimal(value)?;
            let int_max = usize::from(precision.saturating_sub(*scale));
            if d.integer_digits() > int_max || d.fraction_digits() > usize::from(*scale) {
                return Err(format!(
                    "default {} does not fit decimal({precision}, {scale})",
                    d.as_str()
                ));
            }
            Literal::Decimal(d)
        }
        FieldKind::Money { .. } => Literal::Decimal(decimal(value)?),
        FieldKind::Json => {
            Literal::Json(Json::new(value).ok_or_else(|| "default contains NUL".to_owned())?)
        }
        FieldKind::Ref { .. }
        | FieldKind::RefMany { .. }
        | FieldKind::Children { .. }
        | FieldKind::File { .. } => {
            return Err("this kind cannot have a default".into());
        }
    };
    Ok(Some(literal))
}

fn decimal(value: &Value) -> Result<Decimal, String> {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return Err(format!("default {value} must be a decimal string")),
    };
    Decimal::new(&text)
        .ok_or_else(|| format!("default {text:?} is not a plain decimal like -12.50"))
}

/// The columns every model table starts with, in [`SYSTEM_COLUMNS`] order; `id` is an identity
/// backed by `sequence`.
///
/// # Errors
/// A system column without a definition here, or an invalid name: both are framework bugs, which a
/// test rules out.
pub(crate) fn system_columns(
    sequence: Ident,
    generated: Generated,
) -> Result<Vec<TableColumn>, String> {
    let mut sequence = Some(sequence);
    SYSTEM_COLUMNS
        .iter()
        .map(|name| {
            let ident = Ident::new(name).map_err(|e| format!("system column {name}: {e}"))?;
            let plain = |ty, not_null, default| {
                TableColumn::Plain(Column {
                    name: ident.clone(),
                    ty,
                    not_null,
                    default,
                })
            };
            Ok(match *name {
                "tenant_id" => plain(ColumnType::Bigint, true, None),
                "id" => TableColumn::Identity(Identity {
                    column: ident.clone(),
                    sequence: sequence.take().ok_or("system column id appears twice")?,
                    start: 1,
                    generated,
                }),
                "version" => plain(
                    ColumnType::Bigint,
                    true,
                    Some(DefaultExpr::Value(Literal::Int(1))),
                ),
                "created_at" | "updated_at" => {
                    plain(ColumnType::Timestamptz, true, Some(DefaultExpr::Now))
                }
                "created_by" | "updated_by" => plain(ColumnType::Bigint, false, None),
                other => return Err(format!("system column {other} has no definition")),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
