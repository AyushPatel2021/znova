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
    /// The field of each of `columns`.
    pub fields: Vec<&'a Field>,
    /// `ref_many` fields with their complete new target lists.
    pub links: Vec<(&'a Field, Vec<i64>)>,
    /// Every referenced id, checked readable before the write.
    pub refs: Vec<Refs<'a>>,
    /// New child records of `children` fields, given in a create body (docs/decisions.md 2.2).
    pub children: Vec<(&'a Field, Vec<Json>)>,
}

impl Changes<'_> {
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty() && self.links.is_empty() && self.children.is_empty()
    }

    /// The names of every field written.
    pub fn names(&self) -> std::collections::BTreeSet<String> {
        self.fields
            .iter()
            .chain(self.links.iter().map(|(f, _)| f))
            .chain(self.children.iter().map(|(f, _)| f))
            .map(|f| f.name.clone())
            .collect()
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
/// default must be present, and a `children` field may list new child records.
///
/// # Errors
/// `ZN-H402` shape, `ZN-H407` unknown field, `ZN-H408` not writable, `ZN-H409` bad value,
/// `ZN-H410` required, `ZN-H412` list too long.
pub fn read<'a>(
    model: &'a Model,
    values: Option<&Json>,
    creating: bool,
) -> Result<Changes<'a>, ApiError> {
    read_at(
        model,
        values,
        &Place {
            at: "/values",
            creating,
            nested: creating,
            filled: None,
        },
    )
}

/// Where a `values` object sits in the body and what it may hold.
pub struct Place<'p> {
    /// Its pointer.
    pub at: &'p str,
    pub creating: bool,
    /// Whether a `children` field may list new child records.
    pub nested: bool,
    /// A field the server fills (a child's inverse reference): giving it is an error, and it is not
    /// required.
    pub filled: Option<&'p str>,
}

/// [`read`] of a `values` object at `place`.
///
/// # Errors
/// As [`read`]; `ZN-H408` for the filled field.
pub fn read_at<'a>(
    model: &'a Model,
    values: Option<&Json>,
    place: &Place<'_>,
) -> Result<Changes<'a>, ApiError> {
    let creating = place.creating;
    let Some(map) = values.and_then(Json::as_object) else {
        return Err(ApiError::shape(
            place.at,
            "values must be an object of field names to values",
        ));
    };
    let mut out = Changes {
        columns: Vec::new(),
        values: Vec::new(),
        fields: Vec::new(),
        links: Vec::new(),
        refs: Vec::new(),
        children: Vec::new(),
    };
    for (name, json) in map {
        let at = format!("{}/{}", place.at, escape(name));
        if place.filled == Some(name.as_str()) {
            return Err(not_writable(
                at,
                format!("{name:?} points at the parent record and is filled by the server"),
            ));
        }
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
        if place.nested && !field.readonly && matches!(field.kind, FieldKind::Children { .. }) {
            out.children.push((field, new_children(json, &at)?));
            continue;
        }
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
                        positions: Vec::new(),
                    });
                }
                out.columns.push(column.clone());
                out.values.push(value);
                out.fields.push(field);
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
                    positions: first_positions(json, &targets),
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
                && f.default_function.is_none()
                && refusal(f).is_none()
                && f.column().is_some()
                && !map.contains_key(&f.name)
                && place.filled != Some(f.name.as_str())
        });
        if let Some(f) = missing {
            return Err(required(
                format!("{}/{}", place.at, escape(&f.name)),
                &f.name,
            ));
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

/// The new child records a create body gives a `children` field: a list of objects, each the values
/// of one child.
fn new_children(json: &Json, at: &str) -> Result<Vec<Json>, ApiError> {
    let Some(items) = json.as_array() else {
        return Err(ApiError::shape(
            at,
            "expected a list of new child records, each an object of field values",
        ));
    };
    if items.len() > MAX_IDS {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            code::LIST_TOO_LONG,
            format!(
                "the list holds {} records, more than {MAX_IDS}",
                items.len()
            ),
        )
        .at(at)
        .fix("create the rest through their own model"));
    }
    if let Some(i) = items.iter().position(|v| !v.is_object()) {
        return Err(ApiError::shape(
            format!("{at}/{i}"),
            "expected an object of field values",
        ));
    }
    Ok(items.clone())
}

/// Where each of `ids` first stands in the JSON list `json`.
fn first_positions(json: &Json, ids: &[i64]) -> Vec<usize> {
    let mut first: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    for (i, item) in json.as_array().into_iter().flatten().enumerate() {
        if let Some(id) = item.as_i64() {
            first.entry(id).or_insert(i);
        }
    }
    ids.iter()
        .enumerate()
        .map(|(k, id)| first.get(id).copied().unwrap_or(k))
        .collect()
}

#[cfg(test)]
mod tests;
