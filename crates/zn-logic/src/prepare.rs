//! A create's logic before the insert (docs/decisions.md 2.2): function defaults, then the series
//! dates the insert would fill ([`fill_dates`]), then stored computes, over every row created
//! together. A function default gives a row its value only where the row omitted the field (an
//! explicit null stays null); computes run in dependency order on the values the rows will be
//! inserted with, a `ref` path read through the row it names.

use std::sync::Arc;

use serde_json::{Value as Json, json};
use zn_engine::registry::{Field, Model, Registry};
use zn_runtime::{Batch, Call, Expect, Output};
use zn_sql::Tx;
use zn_sql::query::Value;

use crate::effects::{returned, specs};
use crate::empty::{Unfilled, required};
use crate::error::LogicFault;
use crate::load::{Empty, Loader, NewRow, Tree, Trusted, others};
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

/// Fills `rows` of `model` with their function defaults, the series dates their computes read and
/// their stored computes. `today` keeps the tenant's day once read, for the other creates of the
/// same transaction. A row whose compute reads a required field of a record it names, where that
/// record holds no value, is not computed: its optional computes stay empty, and the answer names
/// each by the index of its group in [`Plan::computes`], for [`crate::Effects::created_without`].
///
/// # Errors
/// [`LogicFault::Unfilled`] when such a compute is required. A logic failure (frames mapped), a returned value that does not fit its field (`logic.contract`),
/// or a database error reading what a `ref` path names.
pub async fn prepare(
    c: &Create<'_>,
    model: &Model,
    rows: &mut [NewRow],
    today: &mut Option<Value>,
) -> Result<Vec<(usize, Empty)>, LogicFault> {
    let mut left = Vec::new();
    if rows.is_empty() {
        return Ok(left);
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
    for (at, group) in c.plan.computes(model.handle()).iter().enumerate() {
        let tree = Tree::of(group.depends.iter().map(String::as_str));
        let loader = Loader {
            tx: c.tx,
            registry: c.registry,
            visible: &Trusted,
            input_bytes: c.runtime.input_bytes(),
            hidden: c.jobs,
        };
        let (mut batch, mut empty) = loader.new_rows(model, rows, &tree).await?;
        let mut computed: Vec<usize> = (0..rows.len()).collect();
        while let Some(first) = empty.first() {
            if let Some((field, _)) = required(model, group).first() {
                return Err(LogicFault::Unfilled(Box::new(Unfilled {
                    model: model.id.clone(),
                    field: (*field).to_owned(),
                    id: None,
                    input: Empty {
                        row: computed.get(first.row).copied().unwrap_or(first.row),
                        ..first.clone()
                    },
                })));
            }
            let rest: Vec<usize> = others(&computed, &empty).copied().collect();
            for found in empty {
                let Some(row) = computed.get(found.row).copied() else {
                    continue;
                };
                if let Some(new) = rows.get_mut(row) {
                    let fields = group.fields.iter();
                    new.values.extend(fields.map(|f| (f.clone(), None)));
                }
                left.push((at, Empty { row, ..found }));
            }
            computed = rest;
            if computed.is_empty() {
                break;
            }
            // The others are loaded again together, on this path only.
            let some: Vec<NewRow> = computed
                .iter()
                .filter_map(|&i| rows.get(i).cloned())
                .collect();
            (batch, empty) = loader.new_rows(model, &some, &tree).await?;
        }
        if computed.is_empty() {
            continue;
        }
        let result = columns(c, group, model, batch, json!({})).await?;
        for (i, &row) in computed.iter().enumerate() {
            let Some(row) = rows.get_mut(row) else {
                continue;
            };
            for (name, value) in returned(group, model, &result, i)? {
                row.values.insert(name, value);
            }
        }
    }
    Ok(left)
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
