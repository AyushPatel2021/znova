//! The `values` of a create or update: which fields may be written, their values, the records they
//! point to, and the database errors a write can meet, mapped back onto those values.

use axum::http::StatusCode;
use serde_json::Value as Json;
use zn_engine::manifest::{Constraint, FieldKind};
use zn_engine::physical::{ObjectKind, object_name};
use zn_engine::registry::{DateFill, Field, Model, ModelRef, Param, Registry, Storage};
use zn_sql::query::Value;
use zn_sql::{DbError, Ident};

use super::MAX_IDS;
use super::attach::Attach;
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
    /// `ref_many` fields with their complete new target lists or the links added and removed.
    pub links: Vec<(&'a Field, Links)>,
    /// Every referenced id, checked readable before the write.
    pub refs: Vec<Refs<'a>>,
    /// New child records of `children` fields, given in a create body (docs/decisions.md 2.2).
    pub children: Vec<(&'a Field, Vec<Json>)>,
    /// Every file id written to a `file` field, checked attachable inside the write
    /// ([`super::attach`]).
    pub files: Vec<Attach<'a>>,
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

    /// The series dates of `model` this update may fill ([`Model::date_fills`]), without those it
    /// writes itself.
    pub fn may_fill<'m>(&self, model: &'m Model) -> impl Iterator<Item = DateFill<'m>> {
        let written = move |name: &str| {
            let at = self.fields.iter().position(|f| f.name == name)?;
            match self.values.get(at) {
                Some(Some(Value::Text(key))) => Some(key.as_str()),
                _ => None,
            }
        };
        model
            .date_fills(written)
            .filter(move |fill| !self.fields.iter().any(|f| f.name == fill.date.name))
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
            // A handle a release has not moved to a reference yet (a rolling deploy) takes no write.
            FieldKind::File { .. }
                if !field
                    .column()
                    .is_some_and(zn_engine::physical::is_file_reference) =>
            {
                Some("is a file whose storage this release has not moved yet")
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
        files: Vec::new(),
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
        if field.sequence.is_some() {
            // A number is given only on a create, by a caller who manages sequences (`ZN-H810`,
            // checked by the write), and never changes (docs/decisions.md 7.17).
            if !creating {
                return Err(super::sequence::immutable(name, at));
            }
        } else if let Some(why) = refusal(field) {
            return Err(not_writable(at, format!("{name:?} {why}")));
        }
        match &field.storage {
            Storage::Column(column) => {
                let value = from_json(field, json, &at)?;
                if value.is_none() && field.required {
                    return Err(required(at, name));
                }
                match (&field.kind, &value) {
                    (FieldKind::Ref { .. }, Some(Value::Int(id))) => out.refs.push(Refs {
                        field,
                        pointer: at,
                        ids: vec![*id],
                        positions: Vec::new(),
                    }),
                    (FieldKind::File { .. }, Some(Value::Int(id))) => out.files.push(Attach {
                        field,
                        pointer: at,
                        id: *id,
                    }),
                    _ => {}
                }
                out.columns.push(column.clone());
                out.values.push(value);
                out.fields.push(field);
            }
            Storage::Link(_) => {
                let (change, refs) = links(field, json, &at, creating)?;
                out.refs.extend(refs);
                out.links.push((field, change));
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

/// A failed write as an answer, but for a broken unique rule, which [`broken_rule`] finds and
/// answers first (`Writer::write_error`): a `23505` here is another index's.
#[must_use]
pub fn db_error(e: &DbError, model: &Model, deleting: bool) -> ApiError {
    // A money refusal names the field its index points at (docs/decisions.md 7.20 part 4).
    if let DbError::Money { at, .. } = e {
        let field = at.and_then(|at| zn_engine::money::fitted(model, at));
        return ApiError::money(e, field.map(|f| format!("/values/{}", escape(&f.name))));
    }
    let conflict = |c, m: String| ApiError::new(StatusCode::CONFLICT, c, m);
    match e.sqlstate() {
        Some("23505") => {
            if !matches!(e, DbError::Query { .. }) {
                return ApiError::db(e);
            }
            conflict(
                code::UNIQUE,
                "another record already has these values".into(),
            )
        }
        Some("23001" | "23503") if deleting => referenced(),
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

/// What a write does to one `ref_many` field's links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Links {
    /// The complete new list (`"tags": [1, 2]`, at most [`MAX_IDS`]): the links not in it that the
    /// caller can read are removed, the ones it cannot read stay.
    Set(Vec<i64>),
    /// Links added and removed (`"tags": {"add": [3], "remove": [1]}`, each list at most
    /// [`MAX_IDS`]); every other link stays. The form that writes a record holding more links than
    /// one list may name, and the only safe one for a list read with `more` (cut).
    Delta { add: Vec<i64>, remove: Vec<i64> },
}

impl Links {
    /// The targets of a new record: a create holds only [`Links::Set`] ([`read_at`] turns an
    /// `add` into it).
    pub fn targets(&self) -> &[i64] {
        debug_assert!(
            matches!(self, Self::Set(_)),
            "a create holds the whole set of its links, never a delta"
        );
        match self {
            Self::Set(ids) | Self::Delta { add: ids, .. } => ids,
        }
    }
}

/// A `ref_many` value at `at`: `null` or a list of ids (the whole set), or `{"add": [...],
/// "remove": [...]}` (a delta; on a create only `add`, which is the whole set of a new record);
/// with the ids it names, each checked readable before the write (a link to remove too, so a
/// write cannot probe for records out of reach).
///
/// # Errors
/// `ZN-H402` a delta with another key, with neither list, naming an id in both lists, or a
/// `remove` on a create; `ZN-H409` an id that is not one; `ZN-H412` a list above [`MAX_IDS`].
fn links<'a>(
    field: &'a Field,
    json: &Json,
    at: &str,
    creating: bool,
) -> Result<(Links, Vec<Refs<'a>>), ApiError> {
    let refs = |pointer: String, list: &Json, ids: &[i64]| Refs {
        field,
        pointer,
        positions: first_positions(list, ids),
        ids: ids.to_vec(),
    };
    let Some(map) = json.as_object() else {
        let targets = if json.is_null() {
            Vec::new()
        } else {
            ids(json, at, MAX_IDS)?
        };
        let named = refs(at.to_owned(), json, &targets);
        return Ok((Links::Set(targets), vec![named]));
    };
    if let Some(key) = map.keys().find(|k| !matches!(k.as_str(), "add" | "remove")) {
        return Err(ApiError::shape(
            format!("{at}/{}", escape(key)),
            "a change of links holds only add and remove, each a list of record ids",
        ));
    }
    let mut named = Vec::new();
    let mut list = |key: &str| -> Result<Vec<i64>, ApiError> {
        let Some(json) = map.get(key) else {
            return Ok(Vec::new());
        };
        let pointer = format!("{at}/{key}");
        let ids = ids(json, &pointer, MAX_IDS)?;
        named.push(refs(pointer, json, &ids));
        Ok(ids)
    };
    let (add, remove) = (list("add")?, list("remove")?);
    if add.is_empty() && remove.is_empty() {
        return Err(ApiError::shape(
            at,
            "a change of links needs add or remove, a list of record ids",
        ));
    }
    if creating && !remove.is_empty() {
        return Err(ApiError::shape(
            format!("{at}/remove"),
            "a new record has no links to remove",
        ));
    }
    if let Some(i) = remove.iter().position(|id| add.contains(id)) {
        let sent = map
            .get("remove")
            .and_then(|json| first_positions(json, &remove).get(i).copied())
            .unwrap_or(i);
        return Err(ApiError::shape(
            format!("{at}/remove/{sent}"),
            "a record is both added and removed",
        ));
    }
    let change = if creating {
        Links::Set(add)
    } else {
        Links::Delta { add, remove }
    };
    Ok((change, named))
}

// ── Unique conflicts per row (docs/decisions.md 3) ──

/// One unique rule of the probe: its model's rows and how to name it.
struct ProbedRule<'r> {
    model: &'r Model,
    name: &'r str,
    fields: &'r [String],
    message: &'r str,
    /// The probed rows: where each stands in the request and which fields it gave.
    rows: Vec<&'r super::apply::Created>,
}

impl ProbedRule<'_> {
    /// The fields of the rule the request gave for row `i`, and the pointer to the first of them;
    /// with none, the row itself where the request gave one (an action's rows are its logic's).
    fn named(&self, i: usize, given: &Given) -> Option<(Vec<&str>, Option<String>)> {
        let row = self.rows.get(i)?;
        let action = matches!(given, Given::Args(_));
        let at = |field: &str| {
            if action {
                given.at(self.model, field)
            } else {
                let sent = row.given.iter().any(|f| f == field);
                sent.then(|| format!("{}/{}", row.at, escape(field)))
            }
        };
        let mut fields = Vec::new();
        let mut pointer = None;
        for field in self.fields {
            if let Some(found) = at(field) {
                fields.push(field.as_str());
                pointer.get_or_insert(found);
            }
        }
        let pointer = pointer.or_else(|| (!action).then(|| row.at.clone()));
        Some((fields, pointer))
    }
}

/// `e` (a failed create's `409 ZN-H416`, already rolled back) with `conflicts`: every created row
/// that collides on a unique rule, with an existing record or an earlier row of the same write.
/// One statement on a point reader; never the other record's id or any value, and no field but
/// those the request gave (`given`). When no row can be blamed (the colliding record went away
/// meanwhile) the list is empty and the fix says to try again. Any other error, or no created row
/// (a rule broken in the settle: the rows here lack the values it wrote), is passed on unchanged.
pub async fn conflicts(
    state: &crate::state::AppState,
    tenant: zn_sql::query::TenantId,
    created: Vec<super::apply::Created>,
    given: &Given,
    mut e: ApiError,
) -> ApiError {
    if e.code != code::UNIQUE || created.is_empty() {
        return e;
    }
    let registry = state.registry();
    let mut probed = Vec::new();
    let mut rules = Vec::new();
    let mut models: Vec<_> = Vec::new();
    for c in &created {
        if !models.contains(&c.model) {
            models.push(c.model);
        }
    }
    for handle in models {
        let Some(model) = registry.get(handle) else {
            continue;
        };
        let rows: Vec<_> = created.iter().filter(|c| c.model == handle).collect();
        for constraint in &model.constraints {
            let Constraint::Unique {
                name,
                fields,
                message,
            } = constraint
            else {
                continue;
            };
            let columns: Option<Vec<Ident>> = fields
                .iter()
                .map(|f| model.field(f).and_then(Field::column).cloned())
                .collect();
            let Some(columns) = columns else {
                continue;
            };
            rules.push(zn_sql::collisions::RuleRows {
                table: model.table.clone(),
                columns,
                rows: rows
                    .iter()
                    .map(|r| {
                        fields
                            .iter()
                            .map(|f| r.values.get(f).cloned().flatten())
                            .collect()
                    })
                    .collect(),
            });
            probed.push(ProbedRule {
                model,
                name,
                fields,
                message,
                rows: rows.clone(),
            });
        }
    }
    if rules.is_empty() {
        return e;
    }
    let probe = zn_sql::collisions::Probe { tenant, rules };
    let found = match state.db().collisions(&probe).await {
        Ok(found) => found,
        Err(err) => {
            tracing::warn!(code = err.code(), "the unique conflict probe failed");
            return e;
        }
    };
    let mut list = Vec::with_capacity(found.len());
    for c in found {
        let Some(rule) = probed.get(c.rule) else {
            continue;
        };
        let Some((fields, pointer)) = rule.named(c.row, given) else {
            continue;
        };
        let with = match c.with {
            zn_sql::collisions::With::Existing => Json::from("existing"),
            zn_sql::collisions::With::Row(i) => rule
                .rows
                .get(i)
                .map_or(Json::Null, |r| Json::from(r.at.as_str())),
        };
        if list.is_empty() {
            e.message = rule.message.to_owned();
            e.pointer.clone_from(&pointer);
        }
        let mut row = serde_json::json!({ "rule": rule.name, "fields": fields, "with": with });
        if let Some(pointer) = pointer {
            row["pointer"] = Json::from(pointer);
        }
        list.push(row);
    }
    if list.is_empty() {
        e = e.fix("try again: the record holding these values may have changed meanwhile");
    }
    e.extra = Some(Box::new(("conflicts", Json::Array(list))));
    e
}

// ── Which rule a write broke, and what its answer names | #1089 ──

/// A rule of a model the database refused a write for.
#[derive(Debug)]
pub(crate) struct BrokenRule<'m> {
    /// The model the rule stands on: in a settle, or under a delete that empties references, often
    /// another one than the written.
    pub model: &'m Model,
    pub fields: &'m [String],
    pub message: &'m str,
}

/// The unique rule whose index refused a statement (`23505`), of any installed model; `None` for
/// another error or another index (a primary key, a link table's). Every path of a write asks
/// here: the op's own statement, the settle.
#[must_use]
pub(crate) fn broken_rule<'m>(e: &DbError, registry: &'m Registry) -> Option<BrokenRule<'m>> {
    let DbError::Query {
        sqlstate: Some(sqlstate),
        constraint: Some(constraint),
        ..
    } = e
    else {
        return None;
    };
    if sqlstate != "23505" {
        return None;
    }
    let rule = |model: &'m Model| {
        model.constraints.iter().find_map(|c| match c {
            Constraint::Unique {
                name,
                fields,
                message,
            } => {
                let physical = object_name(&model.table, name, ObjectKind::Unique).ok()?;
                (constraint == physical.as_str()).then_some(BrokenRule {
                    model,
                    fields,
                    message,
                })
            }
            Constraint::Check { .. } | Constraint::Logic { .. } | Constraint::Caller { .. } => None,
        })
    };
    registry.models().iter().find_map(rule)
}

impl BrokenRule<'_> {
    /// `409 ZN-H416` with the rule's own message, pointing at its first field the request gave.
    #[must_use]
    pub(crate) fn answer(&self, given: &Given) -> ApiError {
        let answer = ApiError::new(StatusCode::CONFLICT, code::UNIQUE, self.message);
        match self.fields.iter().find_map(|f| given.at(self.model, f)) {
            Some(at) => answer.at(at),
            None => answer,
        }
    }
}

/// The answer to a settle the database refused with `e`, when a value it wrote broke a rule.
/// `None` for another error, and for a schedule's page: its job tries the database's answer again.
#[must_use]
pub(crate) fn settle_refused(e: &DbError, registry: &Registry, given: &Given) -> Option<ApiError> {
    if matches!(given, Given::Page) {
        return None;
    }
    broken_rule(e, registry).map(|rule| rule.answer(given))
}

/// What the request gave, so the answer to a broken rule names only fields the request gave.
#[derive(Debug, Default)]
pub(crate) enum Given {
    /// No value (a delete).
    #[default]
    Nothing,
    /// No request: a schedule's page.
    Page,
    /// The fields of one record of `model`, at `/values`.
    Values {
        model: ModelRef,
        fields: Vec<String>,
    },
    /// The parameters of an action it gave an argument for, at `/args`.
    Args(Vec<Param>),
}

impl Given {
    /// The fields `changes` write on a record of `model`.
    pub(crate) fn values(model: &Model, changes: &Changes<'_>) -> Self {
        Self::Values {
            model: model.handle(),
            fields: changes.fields.iter().map(|f| f.name.clone()).collect(),
        }
    }

    /// The parameters among `params` that the body's `args` name.
    pub(crate) fn args(params: &[Param], args: Option<&Json>) -> Self {
        let sent = |p: &&Param| args.is_some_and(|a| a.get(&p.name).is_some());
        Self::Args(params.iter().filter(sent).cloned().collect())
    }

    /// Where the request gave `field` of `model`. An action's own parameter stands for a field of
    /// its name, kind and target: what its logic wrote is the logic's, not the request's.
    fn at(&self, model: &Model, field: &str) -> Option<String> {
        match self {
            Self::Nothing | Self::Page => None,
            Self::Values { model: m, fields } => (*m == model.handle()
                && fields.iter().any(|f| f == field))
            .then(|| format!("/values/{}", escape(field))),
            Self::Args(params) => {
                let field = model.field(field)?;
                let kind = std::mem::discriminant(&field.kind);
                params
                    .iter()
                    .any(|p| {
                        p.name == field.name
                            && std::mem::discriminant(&p.kind) == kind
                            && p.target == field.target
                    })
                    .then(|| format!("/args/{}", escape(&field.name)))
            }
        }
    }
}

/// `409 ZN-H417`: something else holds the record a delete names, a reference that restricts it or a
/// locked record the delete would change (docs/decisions.md 2.2 "Locked records"). One answer for both,
/// naming neither: the caller may not know the other record.
pub(super) fn referenced() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        code::REFERENCED,
        "other records still refer to this record",
    )
    .fix("remove or change those references first")
}

#[cfg(test)]
mod tests;
