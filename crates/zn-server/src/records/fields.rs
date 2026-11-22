//! Which fields a read returns, and turning rows into JSON records.
//!
//! Every record carries its system fields (`id`, `version`, `created_at`, `updated_at`, `created_by`,
//! `updated_by`). Without a `fields` list a read returns every readable stored field, `ref_many` ids
//! included; `children` only when asked for. Secret fields are never returned, and asking for one is
//! the same error as asking for an unknown field.

use std::collections::HashMap;

use axum::http::StatusCode;
use serde_json::{Map, Value as Json};
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, Model, ModelRef, Storage};
use zn_sql::Row;
use zn_sql::query::Col;

use super::values::to_json;
use super::{col, sys};
use crate::error::{ApiError, code};

/// System columns every record carries, in output order; `id` first.
pub const SYSTEM: [&str; 6] = [
    "id",
    "version",
    "created_at",
    "updated_at",
    "created_by",
    "updated_by",
];

/// What one read selects.
#[derive(Debug)]
pub struct Selection<'a> {
    /// Output names, in select-list order: the system columns, then column fields.
    pub names: Vec<&'a str>,
    pub columns: Vec<Col>,
    /// `ref_many` and `children` fields, loaded per record after the main read.
    pub related: Vec<&'a Field>,
    /// `ref` columns, by index into `columns`, with their target: cleared where unreadable.
    pub refs: Vec<(usize, ModelRef)>,
}

impl<'a> Selection<'a> {
    /// Adds the column field `f` stored in `c`.
    fn push(&mut self, f: &'a Field, c: &zn_sql::Ident) -> Result<(), ApiError> {
        if let (FieldKind::Ref { .. }, Some(target)) = (&f.kind, f.target) {
            self.refs.push((self.columns.len(), target));
        }
        self.names.push(&f.name);
        self.columns.push(col(c)?);
        Ok(())
    }
}

fn unknown(pointer: String, model: &Model, name: &str) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        code::UNKNOWN_FIELD,
        format!("{:?} has no readable field {name:?}", model.id),
    )
    .at(pointer)
}

/// The selection for `requested` (pointers `/fields/<i>`), or the default.
///
/// # Errors
/// `400 ZN-H407` for an unknown, secret or computed-on-read field.
pub fn select<'a>(
    model: &'a Model,
    requested: Option<&[&'a str]>,
) -> Result<Selection<'a>, ApiError> {
    let mut out = Selection {
        names: Vec::new(),
        columns: Vec::new(),
        related: Vec::new(),
        refs: Vec::new(),
    };
    for name in SYSTEM {
        out.names.push(name);
        out.columns.push(sys(name)?);
    }
    let Some(requested) = requested else {
        for f in model.fields() {
            match &f.storage {
                _ if f.secret => {}
                Storage::Column(c) => out.push(f, c)?,
                Storage::Link(_) => out.related.push(f),
                // ponytail: computes on read run once the logic runtime lands.
                Storage::Virtual => {}
            }
        }
        return Ok(out);
    };
    for (i, &name) in requested.iter().enumerate() {
        let at = format!("/fields/{i}");
        if SYSTEM.contains(&name) {
            continue;
        }
        let Some(f) = model.field(name).filter(|f| !f.secret) else {
            return Err(unknown(at, model, name));
        };
        if out.names.contains(&name) || out.related.iter().any(|r| r.name == name) {
            continue;
        }
        match (&f.storage, &f.kind) {
            (Storage::Column(c), _) => out.push(f, c)?,
            (Storage::Link(_), _) | (Storage::Virtual, FieldKind::Children { .. }) => {
                out.related.push(f);
            }
            (Storage::Virtual, _) => {
                return Err(unknown(at, model, name).fix("this field is computed on read, which is not available yet; store the compute to read it"));
            }
        }
    }
    Ok(out)
}

/// The id in the first column of a row.
#[must_use]
pub fn row_id(row: &Row) -> Option<i64> {
    match row.first() {
        Some(Some(zn_sql::query::Value::Int(id))) => Some(*id),
        _ => None,
    }
}

/// Rows as JSON records, with the related ids of each record (`related[i]` for `sel.related[i]`).
#[must_use]
pub fn records(
    sel: &Selection<'_>,
    rows: Vec<Row>,
    related: &[HashMap<i64, Vec<i64>>],
) -> Vec<Json> {
    rows.into_iter()
        .map(|row| {
            let id = row_id(&row);
            let mut record = Map::new();
            for (name, value) in sel.names.iter().zip(row) {
                record.insert((*name).to_owned(), to_json(value));
            }
            for (field, ids) in sel.related.iter().zip(related) {
                let list = id.and_then(|id| ids.get(&id)).cloned().unwrap_or_default();
                record.insert(field.name.clone(), Json::from(list));
            }
            Json::Object(record)
        })
        .collect()
}

#[cfg(test)]
mod tests;
