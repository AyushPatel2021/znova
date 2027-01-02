//! Which fields a read returns, and turning rows into JSON records.
//!
//! Every record carries its system fields (`id`, `version`, `created_at`, `updated_at`, `created_by`,
//! `updated_by`). Without a `fields` list a read returns every readable stored column field; a read
//! of one record ([`Defaults::WithLinks`]) also its `ref_many` ids, a read of many
//! ([`Defaults::Columns`]) only when asked for (the answer budget, `docs/decisions.md` section 3);
//! `children` only when asked for. A field the caller may not read (`zn_engine::rights`: a secret
//! one, a `ref_many` or `children` field into a model it cannot read) is never returned, and asking
//! for it is the same error as asking for an unknown field. `children.field` (`lines.quantity`) asks
//! for the child rows themselves, with their system fields and the stored fields named, instead of
//! their ids.
//!
//! The selection follows the model's field order, whatever order `fields` names them in, so every
//! order of one set renders one SQL text (one prepared statement, audit2 B1); the answer's keys are
//! in byte order anyway.

use std::collections::{HashMap, HashSet};

use axum::http::StatusCode;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, Model, ModelRef, Storage};
use zn_engine::rights::FieldRights;
use zn_sql::Row;
use zn_sql::query::Col;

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
    /// `ref_many` and `children` fields, read with the records.
    pub related: Vec<Related<'a>>,
    /// `ref` columns, by index into `columns`, with their target: cleared where unreadable.
    pub refs: Vec<(usize, ModelRef)>,
    /// `file` columns that reference `zn_file`, by index into `columns`: written as the file's
    /// metadata (docs/decisions.md 7.8 "A file field is a reference").
    pub files: Vec<usize>,
}

impl<'a> Selection<'a> {
    /// Adds the column field `f` stored in `c`.
    fn push(&mut self, f: &'a Field, c: &zn_sql::Ident) -> Result<(), ApiError> {
        if let (FieldKind::Ref { .. }, Some(target)) = (&f.kind, f.target) {
            self.refs.push((self.columns.len(), target));
        }
        // A handle a release has not moved yet (a rolling deploy) reads as its own value.
        if matches!(f.kind, FieldKind::File { .. }) && zn_engine::physical::is_file_reference(c) {
            self.files.push(self.columns.len());
        }
        self.names.push(&f.name);
        self.columns.push(col(c)?);
        Ok(())
    }
}

/// What a read without a `fields` list returns besides the system and stored column fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Defaults {
    /// Nothing else: `search` and `read`, where every `ref_many` would multiply the answer by its
    /// related rows per record.
    Columns,
    /// Every readable `ref_many` too: one record (`GET .../records/{id}`, a write's answer).
    WithLinks,
}

/// A `ref_many` or `children` field a read returns.
#[derive(Debug)]
pub struct Related<'a> {
    pub field: &'a Field,
    /// `children` only: the selection of the child rows when sub-fields were asked for; without one
    /// the field reads as the related ids.
    pub rows: Option<Selection<'a>>,
}

fn unknown(pointer: String, model: &Model, name: &str) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        code::UNKNOWN_FIELD,
        format!("{:?} has no readable field {name:?}", model.id),
    )
    .at(pointer)
}

/// The selection of `rights`' model for `requested` (pointers `/fields/<i>`), or the default
/// `defaults` names.
///
/// # Errors
/// `400 ZN-H407` for an unknown, unreadable or computed-on-read field, and for a sub-field that is
/// not a stored field of a `children` field's model.
pub fn select<'a>(
    rights: &FieldRights<'a, '_>,
    requested: Option<&[&'a str]>,
    defaults: Defaults,
) -> Result<Selection<'a>, ApiError> {
    let model = rights.model();
    let mut out = Selection {
        names: Vec::new(),
        columns: Vec::new(),
        related: Vec::new(),
        refs: Vec::new(),
        files: Vec::new(),
    };
    for name in SYSTEM {
        out.names.push(name);
        out.columns.push(sys(name)?);
    }
    let Some(requested) = requested else {
        for f in rights.model().fields() {
            match &f.storage {
                Storage::Column(c) => out.push(f, c)?,
                Storage::Link(_) if defaults == Defaults::WithLinks => out.related.push(Related {
                    field: f,
                    rows: None,
                }),
                // A read of many leaves its links out unless named (the answer budget).
                // ponytail: computes on read run once the logic runtime lands.
                Storage::Link(_) | Storage::Virtual => {}
            }
        }
        return Ok(out);
    };
    // Sub-fields asked for per `children` field: (pointer, name) in request order.
    let mut subs: HashMap<&str, Vec<(String, &'a str)>> = HashMap::new();
    // The fields asked for, checked in request order (pointers as sent).
    let mut wanted: HashSet<&str> = HashSet::new();
    for (i, &name) in requested.iter().enumerate() {
        let at = format!("/fields/{i}");
        if SYSTEM.contains(&name) {
            continue;
        }
        let (name, sub) = match name.split_once('.') {
            Some((head, tail)) => (head, Some(tail)),
            None => (name, None),
        };
        let Some(f) = rights.field(name) else {
            return Err(unknown(at, model, name));
        };
        if let Some(tail) = sub {
            if !matches!(f.kind, FieldKind::Children { .. }) {
                return Err(unknown(at, model, requested[i])
                    .fix("only a children field has sub-fields; ask for the field itself"));
            }
            subs.entry(&f.name).or_default().push((at.clone(), tail));
        }
        if let (Storage::Virtual, kind) = (&f.storage, &f.kind)
            && !matches!(kind, FieldKind::Children { .. })
        {
            return Err(unknown(at, model, name).fix("this field is computed on read, which is not available yet; store the compute to read it"));
        }
        wanted.insert(f.name.as_str());
    }
    // In the model's field order: one text per set of fields.
    for f in model
        .fields()
        .iter()
        .filter(|f| wanted.contains(&f.name.as_str()))
    {
        match &f.storage {
            Storage::Column(c) => out.push(f, c)?,
            Storage::Link(_) | Storage::Virtual => out.related.push(Related {
                field: f,
                rows: None,
            }),
        }
    }
    for r in &mut out.related {
        if let Some(asked) = subs.remove(r.field.name.as_str()) {
            r.rows = Some(child_rows(rights, r.field, &asked)?);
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

/// The selection of a `children` field's rows: its system fields and the `asked` stored fields of
/// the child model (pointers as given).
fn child_rows<'a>(
    rights: &FieldRights<'a, '_>,
    field: &Field,
    asked: &[(String, &'a str)],
) -> Result<Selection<'a>, ApiError> {
    let Some(rights) = rights.through(field) else {
        return Err(ApiError::internal(&format!("{} has no target", field.name)));
    };
    for (at, name) in asked {
        let stored = rights
            .model()
            .field(name)
            .is_some_and(|f| f.column().is_some());
        if !stored && !SYSTEM.contains(name) {
            return Err(unknown(at.clone(), rights.model(), name).fix(
                "a child row returns its stored fields; read related fields of it by its id",
            ));
        }
    }
    let names: Vec<&'a str> = asked.iter().map(|(_, n)| *n).collect();
    select(&rights, Some(&names), Defaults::Columns)
}

#[cfg(test)]
mod tests;
