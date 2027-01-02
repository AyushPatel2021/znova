//! Caller checks on the write path (docs/decisions.md 2.2 "Caller checks"): which checks a write
//! runs on each row ([`on_create`], [`on_update`], [`on_filled`]), one read of the first failing
//! row per check inside the write's transaction ([`Failing`]), and the answer `422 ZN-H950`.
//!
//! - *When.* Every created row runs every caller check of its model; an updated row runs those
//!   whose filter reads a field the op names (even with the value it holds), a series date the
//!   write filled on that row (docs/decisions.md 7.17 part 2; one it already had is not judged) or
//!   one the write path sets on every update (`version`, `updated_at`, `updated_by`), through
//!   [`Constraint::caller_runs`]. A model without caller checks allocates nothing.
//! - *Meaning.* Each filter is compiled by the rules' [`Compiler::filter`] under the caller's
//!   context (a run as a role compiles with [`zn_engine::compile::Ctx::role_run`]: no user, every
//!   company), allowing polarity, and a row fails when the result is not true. A check compiling to
//!   `TRUE` passes every row and sends nothing; one that does not compile (which `zn check` refuses)
//!   is a `500`, never a pass.
//! - *Answer.* The failing row at the lowest position in the request, then the first check in the
//!   model's constraint order: the check's message, a pointer at its place and `field`, and the
//!   member `caller_check` naming the model, the check, the field and the op or label. Never a
//!   record id, so no readability read is needed.

use axum::http::StatusCode;
use serde_json::{Map, Value as Json, json};
use zn_engine::compile::{Compiler, Scope};
use zn_engine::manifest::Constraint;
use zn_engine::registry::Model;
use zn_sql::query::{Cond, Failing, FailingCheck};

use super::body::escape;
use super::changes::Changes;
use super::root;
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::state::AppState;

/// Where a written row's values stand in the request, for a failure's pointer and its op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spot<'a> {
    /// A record API create's or update's own `values`.
    Values,
    /// The `index`th new child record of the `children` field `field` of a create.
    Child { field: &'a str, index: usize },
    /// Op `index` of a write set (an action's or a schedule's), a create labelled `label`.
    Op {
        index: usize,
        label: Option<&'a str>,
    },
}

/// A written row whose scope the write path checks ([`super::apply::Writer::check_scopes`]), with
/// the caller checks the write runs on it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Written<'a> {
    pub model: &'a Model,
    /// The caller's scope of the operation that wrote it.
    pub scope: &'a Scope,
    pub id: i64,
    /// Its position in the request: the lowest failing one answers.
    pub at: u32,
    pub spot: Spot<'a>,
    /// The indexes in `model.constraints` of the caller checks the write runs on it, in order.
    pub fires: &'a [usize],
}

/// A row a write set wrote, owned until the scope checks: [`Judged::written`] borrows it.
#[derive(Debug)]
pub(crate) struct Judged<'s> {
    pub model: &'s Model,
    pub scope: Scope,
    pub id: i64,
    /// The op of the set that wrote it.
    pub op: usize,
    /// The create's `tmp` label, kept only when a caller check runs on the row.
    pub label: Option<String>,
    pub fires: Vec<usize>,
}

impl Judged<'_> {
    /// This row as the scope checks take it.
    pub fn written(&self) -> Written<'_> {
        Written {
            model: self.model,
            scope: &self.scope,
            id: self.id,
            at: u32::try_from(self.op).unwrap_or(u32::MAX),
            spot: Spot::Op {
                index: self.op,
                label: self.label.as_deref(),
            },
            fires: &self.fires,
        }
    }
}

/// Whether `model` declares a caller check (no allocation).
fn has_callers(model: &Model) -> bool {
    model
        .constraints
        .iter()
        .any(|c| matches!(c, Constraint::Caller { .. }))
}

/// The caller checks a created row of `model` runs: all of them, in constraint order.
pub(crate) fn on_create(model: &Model) -> Vec<usize> {
    if !has_callers(model) {
        return Vec::new();
    }
    fires(model, true, &[])
}

/// The caller checks an update of a row of `model` setting `changes` runs: those whose filter
/// reads a field the update names, or one the write path sets on every update. Those that read a
/// series date the write fills join once it is written ([`on_filled`]).
pub(crate) fn on_update(model: &Model, changes: &Changes<'_>) -> Vec<usize> {
    if !has_callers(model) {
        return Vec::new();
    }
    let sets: Vec<&str> = changes
        .fields
        .iter()
        .chain(changes.links.iter().map(|(f, _)| f))
        .map(|f| f.name.as_str())
        .collect();
    fires(model, false, &sets)
}

/// Adds to `runs`, the caller checks an update of a row of `model` runs, those whose filter reads one
/// of the series dates `filled` the write gave that row ([`super::apply::Writer::update`]): in
/// constraint order, each once.
pub(crate) fn on_filled(model: &Model, runs: &mut Vec<usize>, filled: &[&str]) {
    if filled.is_empty() || !has_callers(model) {
        return;
    }
    runs.extend(fires(model, false, filled));
    runs.sort_unstable();
    runs.dedup();
}

fn fires(model: &Model, create: bool, sets: &[&str]) -> Vec<usize> {
    model
        .constraints
        .iter()
        .enumerate()
        .filter(|(_, c)| c.caller_runs(create, sets))
        .map(|(i, _)| i)
        .collect()
}

/// One caller check of a call: its model, its index in the model's constraints, and the rows it
/// judges with their positions.
struct Judging<'a> {
    model: &'a Model,
    index: usize,
    rows: Vec<(i64, u32)>,
}

/// What [`failing`] sends and how to read its answer back.
pub(crate) struct Statement<'a> {
    pub query: Failing,
    /// The check of each branch of `query`, in order.
    judging: Vec<Judging<'a>>,
}

/// The read of the first failing row of each caller check `written` runs, or `None` when none
/// runs or every one compiles to `TRUE`: then nothing is sent. Sends nothing.
///
/// # Errors
/// `500` for a check that does not compile (which `zn check` refuses).
pub(crate) fn failing<'a>(
    state: &AppState,
    caller: &Caller,
    written: &[Written<'a>],
) -> Result<Option<Statement<'a>>, ApiError> {
    let mut judging: Vec<Judging<'a>> = Vec::new();
    for w in written {
        for &index in w.fires {
            let row = (w.id, w.at);
            match judging
                .iter_mut()
                .find(|j| j.index == index && j.model.handle() == w.model.handle())
            {
                Some(j) => j.rows.push(row),
                None => judging.push(Judging {
                    model: w.model,
                    index,
                    rows: vec![row],
                }),
            }
        }
    }
    if judging.is_empty() {
        return Ok(None);
    }
    let mut checks = Vec::with_capacity(judging.len());
    let mut kept = Vec::with_capacity(judging.len());
    for mut j in judging {
        let Some(Constraint::Caller { name, filter, .. }) = j.model.constraints.get(j.index) else {
            return Err(ApiError::internal(
                "a caller check index names no caller check",
            ));
        };
        let pass = Compiler::new(state.registry(), &caller.ctx)
            .filter(j.model.handle(), filter, &j.model.origin.module)
            .map_err(|errors| {
                ApiError::internal(&format!(
                    "the caller check {}.{name} does not compile: {errors:?}",
                    j.model.id
                ))
            })?;
        if pass == Cond::True {
            continue;
        }
        checks.push(FailingCheck {
            from: root(j.model)?,
            rows: std::mem::take(&mut j.rows),
            pass,
        });
        kept.push(j);
    }
    if checks.is_empty() {
        return Ok(None);
    }
    Ok(Some(Statement {
        query: Failing {
            tenant: caller.tenant(),
            checks,
        },
        judging: kept,
    }))
}

impl Statement<'_> {
    /// `422 ZN-H950` for the failing row at the lowest position, then the first check in its
    /// model's constraint order, from the answer `found` of [`zn_sql::Tx::failing`]; `None` when
    /// every row passed. `written` maps a position back to its place in the request.
    pub(crate) fn refusal(
        &self,
        found: &[(usize, u32)],
        written: &[Written<'_>],
    ) -> Option<ApiError> {
        let (j, at) = found
            .iter()
            .filter_map(|&(k, at)| self.judging.get(k).map(|j| (j, at)))
            .min_by_key(|(j, at)| (*at, j.index))?;
        let spot = written.iter().find(|w| w.at == at).map(|w| w.spot);
        Some(refusal(j.model, j.index, spot))
    }
}

/// `422 ZN-H950`: the message of check `index` of `model`, a pointer at its place in the request
/// (`spot`) and its `field`, and the member `caller_check`.
fn refusal(model: &Model, index: usize, spot: Option<Spot<'_>>) -> ApiError {
    let Some(Constraint::Caller {
        name,
        message,
        field,
        ..
    }) = model.constraints.get(index)
    else {
        return ApiError::internal("a caller check index names no caller check");
    };
    let mut member = Map::new();
    member.insert("model".to_owned(), json!(model.id));
    member.insert("check".to_owned(), json!(name));
    if let Some(field) = field {
        member.insert("field".to_owned(), json!(field));
    }
    let place = match spot {
        Some(Spot::Values) | None => "/values".to_owned(),
        Some(Spot::Child { field, index }) => format!("/values/{}/{index}", escape(field)),
        Some(Spot::Op { index, label }) => {
            member.insert("op".to_owned(), json!(index));
            if let Some(label) = label {
                member.insert("label".to_owned(), json!(label));
            }
            format!("/ops/{index}/values")
        }
    };
    let pointer = match field {
        Some(field) => format!("{place}/{}", escape(field)),
        None => place,
    };
    let mut e = ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        code::CALLER_CHECK,
        message,
    )
    .at(pointer);
    e.extra = Some(Box::new(("caller_check", Json::Object(member))));
    e
}

// ── The meaning vectors' seam (`tests/callers.rs`) ──

/// Whether record `id` of `model` passes `filter` as a caller check judged under `ctx`, by the
/// write path's own compile and statement, in a transaction of its own that is rolled back: the
/// seam the meaning vectors of `spec/vectors/checks.json` run through on a real row. Never a route
/// and never a write.
///
/// # Errors
/// `500` for an unknown model or a filter that does not compile; database errors.
#[doc(hidden)]
pub async fn judge(
    state: &AppState,
    ctx: &zn_engine::compile::Ctx,
    model: &str,
    filter: &zn_engine::filter::Filter,
    id: i64,
) -> Result<bool, ApiError> {
    let Some(model) = state.registry().model(model) else {
        return Err(ApiError::internal(&format!("no model {model:?}")));
    };
    let pass = Compiler::new(state.registry(), ctx)
        .filter(model.handle(), filter, &model.origin.module)
        .map_err(|errors| ApiError::internal(&format!("does not compile: {errors:?}")))?;
    let tenant = zn_sql::query::TenantId(ctx.tenant());
    let tx = state.db().begin(tenant).await?;
    let found = tx
        .failing(&Failing {
            tenant,
            checks: vec![FailingCheck {
                from: root(model)?,
                rows: vec![(id, 0)],
                pass,
            }],
        })
        .await;
    // Read only: nothing to keep. A rollback the server is not told of (`ZN-S321`) closes the
    // connection, which rolls back as well, as dropping the transaction would: either way nothing
    // of it stays, so its answer is not needed.
    let _ = tx.rollback().await;
    Ok(found?.is_empty())
}

#[cfg(test)]
mod tests;
