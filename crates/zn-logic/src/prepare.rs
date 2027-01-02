//! A create's logic before the insert (docs/decisions.md 2.2): function defaults, then the series
//! dates the insert would fill ([`fill_dates`]), then stored computes, over every row created
//! together. A function default gives a row its value only where the row omitted the field (an
//! explicit null stays null); computes run in dependency order on the values the rows will be
//! inserted with, a `ref` path read through the row it names, which the create holds from that read
//! on ([`Loader::new_rows`]) or, when its settle will write that row, from before the first read
//! ([`hold_named`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Value as Json, json};
use zn_engine::compile::ROOT_ALIAS;
use zn_engine::registry::{Field, Model, ModelRef, Registry};
use zn_runtime::{Batch, Call, Expect, Output};
use zn_sql::Tx;
use zn_sql::query::{Col, Cond, Dir, OrderBy, RowLock, Select, TableRef, Value};

use crate::effects::{ident, returned, specs};
use crate::error::LogicFault;
use crate::load::{Loader, NewRow, Tree, Trusted};
use crate::plan::{Group, Plan, names_rows};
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

/// Fills `rows` of `model` with their function defaults, the series dates their computes read and
/// their stored computes. `today` keeps the tenant's day once read, for the other creates of the
/// same transaction.
///
/// # Errors
/// A logic failure (frames mapped), a returned value that does not fit its field (`logic.contract`),
/// or a database error reading what a `ref` path names.
pub async fn prepare(
    c: &Create<'_>,
    model: &Model,
    rows: &mut [NewRow],
    today: &mut Option<Value>,
) -> Result<(), LogicFault> {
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
    fill_dates(c, model, rows, today).await?;
    hold_named(c, model, rows).await?;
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

/// Gives each of `rows` that draws a number at its insert, and has no series date yet, the tenant's
/// today as that date, where a stored compute of `model` reads it: the insert fills a null date itself
/// (docs/decisions.md 7.17 part 2), after the computes ran. After the function defaults, so one of the
/// date or of the `when` field wins. The day is read once per transaction (`today`), by the expression
/// the insert fills with, and only when a row needs it: a model whose computes read no series date sends
/// nothing.
async fn fill_dates(
    c: &Create<'_>,
    model: &Model,
    rows: &mut [NewRow],
    today: &mut Option<Value>,
) -> Result<(), LogicFault> {
    for field in model.fields() {
        let Some(date) = field.sequence_date() else {
            continue;
        };
        let read = c
            .plan
            .computes(model.handle())
            .iter()
            .any(|g| g.depends.iter().any(|d| d == date));
        if !read {
            continue;
        }
        for row in rows.iter_mut().filter(|row| undated(field, date, row)) {
            let day = if let Some(day) = today {
                day.clone()
            } else {
                let day = c.tx.today().await.map_err(LogicFault::db(
                    "reading the tenant's today for a series date",
                ))?;
                today.insert(day).clone()
            };
            row.values.insert(date.to_owned(), Some(day));
        }
    }
    Ok(())
}

/// Whether `row` draws a number of `field` at its insert (it gives none) and leaves the series date
/// `date` null.
fn undated(field: &Field, date: &str, row: &NewRow) -> bool {
    let held = |name: &str| row.values.get(name).and_then(Option::as_ref);
    held(&field.name).is_none()
        && held(date).is_none()
        && field.sequence_draws(|when| match held(when) {
            Some(Value::Text(key)) => Some(key.as_str()),
            _ => None,
        })
}

// ── Records a create names and its settle writes | docs/decisions.md 2.2 "Values read through references", #998 ──

/// Locks the records `rows` of `model` name, when the settle after the create may take one of them alone
/// ([`Plan::taken_alone`]); nothing is sent otherwise. Two creates that held such a record by key only
/// would each wait for the other there, so they queue here instead.
///
/// One round trip, a statement per model named: first every other record, `FOR KEY SHARE` as the
/// insert's key check takes it, then those taken alone, `FOR UPDATE`, each by model and then id. The
/// shares come first because a change of a shared record holds it and then wants the records above the
/// rows that name it. A reference a compute fills later is locked where it is first read.
async fn hold_named(c: &Create<'_>, model: &Model, rows: &[NewRow]) -> Result<(), LogicFault> {
    let alone = if crate::zz("no-first-lock") {
        &[]
    } else {
        c.plan.taken_alone(model.handle())
    };
    if alone.is_empty() {
        return Ok(());
    }
    let mut named: BTreeMap<(bool, ModelRef), BTreeSet<i64>> = BTreeMap::new();
    for field in model.fields().iter().filter(|f| names_rows(&f.kind)) {
        let Some(target) = field.target else {
            continue;
        };
        let ids = named.entry((alone.contains(&target), target)).or_default();
        for row in rows {
            if let Some(Some(Value::Int(id))) = row.values.get(&field.name) {
                ids.insert(*id);
            }
            ids.extend(row.links.get(&field.name).into_iter().flatten());
        }
    }
    named.retain(|_, ids| !ids.is_empty());
    if !named.keys().any(|(alone, _)| *alone) {
        return Ok(());
    }
    let id = Col {
        alias: ident(ROOT_ALIAS)?,
        column: ident("id")?,
    };
    let mut locks = Vec::with_capacity(named.len());
    for ((alone, target), ids) in named {
        let target = c.registry.get(target).ok_or_else(|| LogicFault::Value {
            model: model.id.clone(),
            field: String::new(),
            message: "a model handle from another registry".into(),
        })?;
        let lock = if alone {
            RowLock::Update
        } else {
            RowLock::KeyShare
        };
        locks.push((
            Select {
                tenant: c.tx.tenant(),
                from: TableRef {
                    table: target.table.clone(),
                    alias: id.alias.clone(),
                },
                columns: vec![id.clone()],
                filter: Cond::In {
                    col: id.clone(),
                    values: ids.into_iter().map(Value::Int).collect(),
                    negated: false,
                },
                order: vec![OrderBy {
                    col: id.clone(),
                    dir: Dir::Asc,
                    nulls_first: false,
                }],
                limit: None,
                offset: None,
            },
            lock,
        ));
    }
    c.tx.lock_rows(&locks).await.map_err(LogicFault::db(format!(
        "holding what a new {} names",
        model.id
    )))
}
