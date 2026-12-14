//! Applies an action's write set through the normal write path as the caller (docs/decisions.md 2.2):
//! ops in order, inside the action's transaction. Each op is checked against the caller's access on
//! its model; it may target only models of the action's module and of the modules it depends on; it
//! may set a `readonly` field only when the action's module declared that field, never a computed
//! field, a system column, a file or `children`. Values are in logic's JSON form (2.1) and checked
//! like an API write; `{ "tmp": "<label>" }` names a record an earlier `create` of the same set made.
//! An action that declares `writes` may set only those fields on records of its own model (creates and
//! deletes, and records of other models, are not covered by `writes`).
//! A breach of these rules is `logic.contract`.

use std::collections::HashMap;

use serde_json::{Map, Value as Json, json};
use zn_engine::compile::Scope;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, Model, Operation, Registry, Storage};
use zn_logic::LogicFault;
use zn_runtime::{IdRef, Labels, LogicCode, LogicError, WriteOp, WriteSet};
use zn_sql::query::Value;

use super::apply::{Writer, fault};
use super::changes::{Changes, Links};
use super::fields::SYSTEM;
use super::scope;
use crate::error::ApiError;

/// What the action wrote, in op order.
#[derive(Debug, Default)]
pub struct Applied {
    pub created: Vec<(String, i64)>,
    pub updated: Vec<(String, i64)>,
    pub deleted: Vec<(String, i64)>,
}

impl Applied {
    pub fn json(&self) -> Json {
        let list = |l: &[(String, i64)]| {
            l.iter()
                .map(|(m, id)| json!({ "model": m, "id": id }))
                .collect::<Vec<_>>()
        };
        json!({
            "created": list(&self.created),
            "updated": list(&self.updated),
            "deleted": list(&self.deleted),
        })
    }
}

/// Which action is writing, for the rules on its ops.
pub struct Origin<'a> {
    /// The module whose bundle ran the action (the model's owner).
    pub module: &'a str,
    pub function: &'a str,
    /// The action's model and its declared `writes`; `None` declares nothing (an empty list is refused
    /// by `zn check`, and here it would allow no field, never any).
    pub writes: (&'a str, Option<&'a [String]>),
}

fn breach(o: &Origin<'_>, op: usize, message: impl Into<String>) -> ApiError {
    fault(LogicFault::Logic {
        module: o.module.to_owned(),
        function: o.function.to_owned(),
        error: LogicError::new(LogicCode::Contract, format!("op {op}: {}", message.into())),
    })
}

/// Applies `set`; returns what it wrote and the records whose scope the handler checks before commit.
///
/// # Errors
/// `logic.contract` for an op breaking the rules, the caller's access errors, write errors.
pub async fn apply<'s>(
    w: &mut Writer<'s>,
    o: &Origin<'_>,
    set: &WriteSet,
    checks: &mut Vec<(&'s Model, Scope, i64)>,
) -> Result<Applied, ApiError> {
    let labels = set.labels();
    let mut made: HashMap<String, i64> = HashMap::new();
    let mut applied = Applied::default();
    let state = w.state;
    for (i, op) in set.ops.iter().enumerate() {
        let model_id = match op {
            WriteOp::Create { model, .. }
            | WriteOp::Update { model, .. }
            | WriteOp::Delete { model, .. } => model,
            // Mail definitions are in the manifest; the host that queues the send comes with mail N1.
            WriteOp::SendMail { mail, .. } => {
                return Err(breach(
                    o,
                    i,
                    format!("sends mail {mail:?}, but this server does not send mail yet"),
                ));
            }
        };
        let Some(model) = state.registry().model(model_id) else {
            return Err(breach(
                o,
                i,
                format!("{model_id:?} is not an installed model"),
            ));
        };
        if !state.registry().sees(o.module, &model.origin.module) {
            return Err(breach(
                o,
                i,
                format!(
                    "{model_id:?} belongs to {:?}, which {:?} does not depend on",
                    model.origin.module, o.module
                ),
            ));
        }
        let ctx = Op {
            o,
            i,
            labels: &labels,
            made: &made,
        };
        match op {
            WriteOp::Create { tmp, values, .. } => {
                let changes = ctx.changes(w, model, values, true).await?;
                let s = scope(state, w.caller, model, Operation::Create, None)?;
                let ids = w
                    .create(
                        model,
                        vec![super::apply::Draft::of(
                            &changes,
                            format!("/ops/{i}/values"),
                        )],
                    )
                    .await?;
                let Some(&id) = ids.first() else {
                    return Err(ApiError::internal("insert returned no id"));
                };
                if let Some(label) = tmp {
                    made.insert(label.clone(), id);
                }
                checks.push((model, s, id));
                applied.created.push((model.id.clone(), id));
            }
            WriteOp::Update { id, values, .. } => {
                let (own, writes) = o.writes;
                if model.id == own
                    && let Some(writes) = writes
                    && let Some(name) = values.keys().find(|k| !writes.contains(k))
                {
                    return Err(ctx.breach(format!(
                        "sets {name:?}, which the action's writes do not list"
                    )));
                }
                let id = ctx.target(id)?;
                let changes = ctx.changes(w, model, values, false).await?;
                let s = scope(state, w.caller, model, Operation::Update, None)?;
                w.update(model, &s, id, None, changes).await?;
                checks.push((model, s, id));
                applied.updated.push((model.id.clone(), id));
            }
            WriteOp::Delete { id, .. } => {
                let id = ctx.target(id)?;
                let s = scope(state, w.caller, model, Operation::Delete, None)?;
                if !w.delete(model, &s, id).await? {
                    return Err(ApiError::no_record(id));
                }
                applied.deleted.push((model.id.clone(), id));
            }
            WriteOp::SendMail { .. } => {} // refused above
        }
    }
    Ok(applied)
}

/// One op being applied.
struct Op<'a> {
    o: &'a Origin<'a>,
    i: usize,
    labels: &'a Labels,
    made: &'a HashMap<String, i64>,
}

impl Op<'_> {
    fn breach(&self, message: impl Into<String>) -> ApiError {
        breach(self.o, self.i, message)
    }

    /// The id an `IdRef` names.
    fn target(&self, id: &IdRef) -> Result<i64, ApiError> {
        match id {
            IdRef::Id(i) => Ok(*i),
            IdRef::Tmp(label) => self
                .made
                .get(label)
                .copied()
                .ok_or_else(|| self.breach(format!("label {label:?} names no record yet"))),
        }
    }

    /// The stored id `value` names where a record of `target` is expected, and whether a `tmp` label
    /// named it (a record this set created, so the caller's own).
    fn id(&self, value: &Json, target: &str) -> Result<(i64, bool), ApiError> {
        let id = self
            .labels
            .id(self.i, value, target)
            .map_err(|e| self.breach(e.message))?;
        Ok((self.target(&id)?, matches!(id, IdRef::Tmp(_))))
    }

    /// The op's `values` as changes of `model`, checked like an API write in logic's JSON form.
    async fn changes<'m>(
        &self,
        w: &Writer<'_>,
        model: &'m Model,
        values: &Map<String, Json>,
        creating: bool,
    ) -> Result<Changes<'m>, ApiError> {
        let mut out = Changes {
            columns: Vec::new(),
            values: Vec::new(),
            fields: Vec::new(),
            links: Vec::new(),
            refs: Vec::new(),
            children: Vec::new(),
        };
        let registry = w.state.registry();
        if !creating && values.is_empty() {
            return Err(self.breach("an update with no values"));
        }
        for (name, json) in values {
            let field = self.writable(registry, model, name)?;
            let target = field.target.and_then(|t| registry.get(t));
            match (&field.kind, &field.storage) {
                (FieldKind::Ref { .. }, Storage::Column(c)) => {
                    let value = if json.is_null() {
                        None
                    } else {
                        let t =
                            target.ok_or_else(|| self.breach("a reference without a target"))?;
                        let (id, labelled) = self.id(json, &t.id)?;
                        if !labelled {
                            readable(w, field, &[id]).await?;
                        }
                        Some(Value::Int(id))
                    };
                    out.columns.push(c.clone());
                    out.values.push(value);
                    out.fields.push(field);
                }
                (_, Storage::Column(c)) => {
                    let value = zn_logic::json::from_json(&field.kind, json)
                        .map_err(|m| self.breach(format!("{}.{name}: {m}", model.id)))?;
                    out.columns.push(c.clone());
                    out.values.push(value);
                    out.fields.push(field);
                }
                (FieldKind::RefMany { .. }, Storage::Link(_)) => {
                    let t = target.ok_or_else(|| self.breach("a reference without a target"))?;
                    let items = match json {
                        Json::Null => Vec::new(),
                        Json::Array(items) => items.clone(),
                        _ => return Err(self.breach(format!("{name}: expected a list of ids"))),
                    };
                    let mut ids = Vec::with_capacity(items.len());
                    let mut stored = Vec::new();
                    for item in &items {
                        let (id, labelled) = self.id(item, &t.id)?;
                        if !ids.contains(&id) {
                            ids.push(id);
                            if !labelled {
                                stored.push(id);
                            }
                        }
                    }
                    readable(w, field, &stored).await?;
                    out.links.push((field, Links::Set(ids)));
                }
                _ => return Err(self.breach(format!("{name}: cannot be written"))),
            }
        }
        if creating
            && let Some(f) = model.fields().iter().find(|f| {
                f.required
                    && f.default.is_none()
                    && f.default_function.is_none()
                    && f.compute.is_none()
                    && f.column().is_some()
                    && !values.contains_key(&f.name)
            })
        {
            return Err(self.breach(format!("{}.{} is required", model.id, f.name)));
        }
        Ok(out)
    }

    /// The field `name` of `model` when the action may write it.
    fn writable<'m>(
        &self,
        registry: &Registry,
        model: &'m Model,
        name: &str,
    ) -> Result<&'m Field, ApiError> {
        if SYSTEM.contains(&name) {
            return Err(self.breach(format!("{name:?} is set by the framework")));
        }
        let Some(field) = model.field(name) else {
            return Err(self.breach(format!("{:?} has no field {name:?}", model.id)));
        };
        let why = if !registry.sees(self.o.module, &field.origin.module) {
            Some("is declared by a module the action's module does not depend on")
        } else if field.compute.is_some() {
            Some("is computed")
        } else if field.secret {
            Some("is secret")
        } else if field.readonly && field.origin.module != self.o.module {
            Some("is read-only and declared by another module")
        } else {
            match field.kind {
                FieldKind::Children { .. } => Some("lists records pointing here"),
                FieldKind::File { .. } => Some("is a file"),
                _ => None,
            }
        };
        match why {
            Some(why) => Err(self.breach(format!("{}.{name} {why}", model.id))),
            None => Ok(field),
        }
    }
}

/// Fails unless the caller may read every one of the stored `ids` the field points at: a write can
/// neither point at nor probe for records out of reach. Ids a `tmp` label named are left out: the
/// set created them, and the scope check after the write covers them.
async fn readable(w: &Writer<'_>, field: &Field, ids: &[i64]) -> Result<(), ApiError> {
    let Some(target) = field.target else {
        return Ok(());
    };
    let seen = w.readable(target, ids).await?;
    match ids.iter().find(|id| !seen.contains(id)) {
        Some(id) => Err(ApiError::no_record(*id)),
        None => Ok(()),
    }
}
