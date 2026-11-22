//! The `values` of a create or update: which fields may be written, their values, the records they
//! point to, and the database errors a write can meet, mapped back onto those values.

use axum::http::StatusCode;
use serde_json::Value as Json;
use zn_engine::manifest::{Constraint, FieldKind};
use zn_engine::physical::{ObjectKind, object_name};
use zn_engine::registry::{Field, Model, Storage};
use zn_sql::query::Value;
use zn_sql::{DbError, Ident};

use super::MAX_IDS;
use super::body::escape;
use super::fields::SYSTEM;
use super::links::Refs;
use super::values::{from_json, ids};
use crate::error::{ApiError, code};

/// What a write sets.
pub struct Changes<'a> {
    pub columns: Vec<Ident>,
    pub values: Vec<Option<Value>>,
    /// `ref_many` fields with their complete new target lists.
    pub links: Vec<(&'a Field, Vec<i64>)>,
    /// Every referenced id, checked readable before the write.
    pub refs: Vec<Refs<'a>>,
}

impl Changes<'_> {
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty() && self.links.is_empty()
    }
}

fn not_writable(pointer: String, message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, code::NOT_WRITABLE, message).at(pointer)
}

fn required(pointer: String, name: &str) -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        code::REQUIRED,
        format!("{name:?} is required"),
    )
    .at(pointer)
}

/// Why a field cannot be written, or `None` when it can.
fn refusal(field: &Field) -> Option<&'static str> {
    if field.compute.is_some() {
        Some("is computed")
    } else if field.readonly {
        Some("is read-only")
    } else {
        match field.kind {
            FieldKind::Children { .. } => {
                Some("lists the records pointing here; write those records instead")
            }
            // ponytail: file uploads arrive with zn-files.
            FieldKind::File { .. } => {
                Some("is a file; files are uploaded through the files endpoint")
            }
            _ => None,
        }
    }
}

/// Reads `values` (an object at `/values`) for `model`. When `creating`, a required field without a
/// default must be present.
///
/// # Errors
/// `ZN-H402` shape, `ZN-H407` unknown field, `ZN-H408` not writable, `ZN-H409` bad value,
/// `ZN-H410` required, `ZN-H412` list too long.
pub fn read<'a>(
    model: &'a Model,
    values: Option<&Json>,
    creating: bool,
) -> Result<Changes<'a>, ApiError> {
    let Some(map) = values.and_then(Json::as_object) else {
        return Err(ApiError::shape(
            "/values",
            "values must be an object of field names to values",
        ));
    };
    let mut out = Changes {
        columns: Vec::new(),
        values: Vec::new(),
        links: Vec::new(),
        refs: Vec::new(),
    };
    for (name, json) in map {
        let at = format!("/values/{}", escape(name));
        if SYSTEM.contains(&name.as_str()) {
            return Err(not_writable(
                at,
                format!("{name:?} is set by the framework"),
            ));
        }
        let Some(field) = model.field(name) else {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                code::UNKNOWN_FIELD,
                format!("{:?} has no field {name:?}", model.id),
            )
            .at(at));
        };
        if let Some(why) = refusal(field) {
            return Err(not_writable(at, format!("{name:?} {why}")));
        }
        match &field.storage {
            Storage::Column(column) => {
                let value = from_json(field, json, &at)?;
                if value.is_none() && field.required {
                    return Err(required(at, name));
                }
                if let (FieldKind::Ref { .. }, Some(Value::Int(id))) = (&field.kind, &value) {
                    out.refs.push(Refs {
                        field,
                        pointer: at,
                        ids: vec![*id],
                    });
                }
                out.columns.push(column.clone());
                out.values.push(value);
            }
            Storage::Link(_) => {
                let targets = if json.is_null() {
                    Vec::new()
                } else {
                    ids(json, &at, MAX_IDS)?
                };
                out.refs.push(Refs {
                    field,
                    pointer: at,
                    ids: targets.clone(),
                });
                out.links.push((field, targets));
            }
            Storage::Virtual => return Err(not_writable(at, format!("{name:?} stores nothing"))),
        }
    }
    if creating {
        let missing = model.fields().iter().find(|f| {
            f.required
                && f.default.is_none()
                && refusal(f).is_none()
                && f.column().is_some()
                && !map.contains_key(&f.name)
        });
        if let Some(f) = missing {
            return Err(required(format!("/values/{}", escape(&f.name)), &f.name));
        }
    }
    Ok(out)
}

/// A failed write as an answer: constraint violations point at the values that caused them.
#[must_use]
pub fn db_error(e: &DbError, model: &Model, deleting: bool) -> ApiError {
    let conflict = |c, m: String| ApiError::new(StatusCode::CONFLICT, c, m);
    match e.sqlstate() {
        Some("23505") => {
            let DbError::Query { constraint, .. } = e else {
                return ApiError::db(e);
            };
            let hit = model.constraints.iter().find_map(|c| match c {
                Constraint::Unique {
                    name,
                    fields,
                    message,
                } => {
                    let physical = object_name(&model.table, name, ObjectKind::Unique).ok()?;
                    (constraint.as_deref() == Some(physical.as_str())).then_some((fields, message))
                }
                Constraint::Check { .. } | Constraint::Logic { .. } => None,
            });
            match hit {
                Some((fields, message)) => {
                    let mut err = conflict(code::UNIQUE, message.clone());
                    if let Some(first) = fields.first() {
                        err = err.at(format!("/values/{}", escape(first)));
                    }
                    err
                }
                None => conflict(
                    code::UNIQUE,
                    "another record already has these values".into(),
                ),
            }
        }
        Some("23001" | "23503") if deleting => conflict(
            code::REFERENCED,
            "other records still refer to this record".into(),
        )
        .fix("remove or change those references first"),
        Some("23503") => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            code::NO_REFERENCE,
            "a referenced record is not found",
        ),
        Some("23502") => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            code::REQUIRED,
            "a required value is missing",
        ),
        Some(s) if s == "23514" || s.starts_with("22") => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            code::BAD_VALUE,
            "a value does not fit its field",
        ),
        _ => ApiError::db(e),
    }
}

#[cfg(test)]
mod tests;
