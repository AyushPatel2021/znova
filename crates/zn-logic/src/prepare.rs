//! A create's logic before the insert (docs/decisions.md 2.2): function defaults, then stored
//! computes, over every row created together. A function default gives a row its value only where
//! the row omitted the field (an explicit null stays null); computes run in dependency order on the
//! values the rows will be inserted with, a `ref` path read through the row it names.

use std::sync::Arc;

use serde_json::{Value as Json, json};
use zn_engine::registry::{Model, Registry};
use zn_runtime::{Batch, Call, Expect, Output};
use zn_sql::Tx;

use crate::effects::{returned, specs};
use crate::error::LogicFault;
use crate::load::{Loader, NewRow, Tree, Trusted};
use crate::plan::{Group, Plan};
use crate::runtime::Runtime;

/// What a create's logic needs besides the rows.
pub struct Create<'a> {
    pub tx: &'a Tx,
    pub registry: &'a Registry,
    pub plan: &'a Plan,
    pub runtime: &'a Arc<Runtime>,
    /// The caller's params, for function defaults.
    pub params: &'a Json,
    /// Whether the create meets the delete jobs of its tenant: its computes read the records of a
    /// job past its point of no return as gone, as the settle after it does
    /// ([`crate::Effects::meets_jobs`], [`crate::Loader::hidden`]); a new row's constraint would
    /// otherwise pass on a compute that still counted the tree. Requests, actions and schedules set
    /// it; the install never.
    pub jobs: bool,
}

async fn columns(
    c: &Create<'_>,
    group: &Group,
    model: &Model,
    batch: Batch,
    params: Json,
) -> Result<Batch, LogicFault> {
    let call = Call::new(
        &group.function,
        batch,
        Expect::Columns(specs(group, model)?),
    )
    .params(params);
    match c.runtime.call(c.tx.tenant().0, &group.module, call).await? {
        Output::Columns(result) => Ok(result),
        _ => Err(LogicFault::Value {
            model: model.id.clone(),
            field: group.fields.first().cloned().unwrap_or_default(),
            message: "logic returned no columns".into(),
        }),
    }
}

/// Fills `rows` of `model` with their function defaults and stored computes.
///
/// # Errors
/// A logic failure (frames mapped), a returned value that does not fit its field (`logic.contract`),
/// or a database error reading what a `ref` path names.
pub async fn prepare(c: &Create<'_>, model: &Model, rows: &mut [NewRow]) -> Result<(), LogicFault> {
    if rows.is_empty() {
        return Ok(());
    }
    for group in c.plan.defaults(model.handle()) {
        let result = columns(c, group, model, Batch::new(rows.len()), c.params.clone()).await?;
        for (i, row) in rows.iter_mut().enumerate() {
            for (name, value) in returned(group, model, &result, i)? {
                row.values.entry(name).or_insert(value);
            }
        }
    }
    for group in c.plan.computes(model.handle()) {
        let tree = Tree::of(group.depends.iter().map(String::as_str));
        let loader = Loader {
            tx: c.tx,
            registry: c.registry,
            visible: &Trusted,
            input_bytes: c.runtime.input_bytes(),
            hidden: c.jobs,
        };
        let batch = loader.new_rows(model, rows, &tree).await?;
        let result = columns(c, group, model, batch, json!({})).await?;
        for (i, row) in rows.iter_mut().enumerate() {
            for (name, value) in returned(group, model, &result, i)? {
                row.values.insert(name, value);
            }
        }
    }
    Ok(())
}
