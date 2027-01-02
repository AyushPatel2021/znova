//! Locked records: the rows a model's `immutable_when` matches refuse updates and deletes
//! (docs/decisions.md 2.2 "Locked records").
//!
//! - Every update and delete of a record goes through [`Writer`], whose filters carry "not locked"
//!   ([`Writer::unlocked`]) in the statements it sends anyway: the read before the write and the
//!   write itself. No statement is added to a write that succeeds.
//! - What decides is the record as it stands before this write's first write of it, so the change
//!   that locks a record passes, and so do the later ops of the same write set on it. A record the
//!   write created is its own too.
//! - A refused record answers `409 ZN-H449` only to a caller who may read it, inside the scope of
//!   the write; any other answers like a missing one, after the same statements.
//! - A delete that would delete a locked record of another model with its own, or empty a reference
//!   of one, answers `409 ZN-H417` ([`Writer::reached_locks`]).
//!
//! What follows a record's inputs (stored computes, re-fitted amounts, the number drawn at the
//! commit) is not judged: it never goes through these filters.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use axum::http::StatusCode;
use zn_engine::compile::Compiler;
use zn_engine::registry::{Model, ModelRef, Operation};
use zn_logic::plan::{Plan, Target, Watch};
use zn_logic::{Kept, delete_reaches};
use zn_sql::Ident;
use zn_sql::query::{Cond, Select, Value};

use super::apply::{Ran, Writer, fault, reads_any};
use super::ops::Reads;
use super::{id_is, related_scope, root, sys};
use crate::error::{ApiError, code};

/// What one write knows of locked records.
#[derive(Default)]
pub(super) struct Locks {
    /// Each model's compiled condition, built once per write; only models that declare one.
    conditions: Mutex<HashMap<ModelRef, Cond>>,
    /// The records this write created or wrote, of those models only: the lock no longer judges
    /// them.
    own: HashSet<(ModelRef, i64)>,
}

impl Locks {
    /// The records `ids` of `model` are this write's own from now on.
    pub fn wrote(&mut self, model: &Model, ids: &[i64]) {
        if model.capabilities.immutable_when.is_some() {
            self.own.extend(ids.iter().map(|&id| (model.handle(), id)));
        }
    }

    /// Those of `ids` of `model` the lock judges, and those it does not.
    fn split(&self, model: ModelRef, ids: &[i64]) -> (Vec<i64>, Vec<i64>) {
        ids.iter()
            .copied()
            .partition(|id| !self.own.contains(&(model, *id)))
    }

    /// The rows a delete may not reach: those `reached` locks, without this write's own.
    pub fn kept<'k>(&'k self, reached: &'k ReachedLocks) -> Kept<'k> {
        Kept {
            conditions: &reached.conditions,
            own: &self.own,
        }
    }
}

/// The locks a delete meets past the records it names ([`Writer::reached_locks`]).
#[derive(Default)]
pub(super) struct ReachedLocks {
    /// The compiled condition of each model the delete reaches that declares one.
    conditions: BTreeMap<ModelRef, Cond>,
    /// Whether an earlier delete of a run may empty a reference of a row a later one is judged by
    /// ([`zn_logic::Reached::twice`]).
    twice: bool,
}

impl Writer<'_> {
    /// That none of the records `ids` of `model` is locked, on the model's root row: `TRUE` when
    /// the model declares no `immutable_when` or this write wrote them all before. A condition that
    /// is unknown for a row (a null compared) does not lock it.
    ///
    /// # Errors
    /// `500` for a condition that does not compile, which `zn check` refuses: a record is never
    /// written unjudged.
    pub(super) fn unlocked(&self, model: &Model, ids: &[i64]) -> Result<Cond, ApiError> {
        if model.capabilities.immutable_when.is_none() {
            return Ok(Cond::True);
        }
        let (judged, own) = self.locks.split(model.handle(), ids);
        if judged.is_empty() {
            return Ok(Cond::True);
        }
        let free = Cond::Not(Box::new(self.lock_condition(model)?));
        if own.is_empty() {
            return Ok(free);
        }
        Ok(Cond::Or(vec![
            Cond::In {
                col: sys("id")?,
                values: own.into_iter().map(Value::Int).collect(),
                negated: (std::env::var("ZZ_MUT").as_deref() == Ok("own-negated")),
            },
            free,
        ]))
    }

    /// The compiled `immutable_when` of `model` (`FALSE` without one), as its declaring module wrote
    /// it: with no user or no company a condition on them locks.
    fn lock_condition(&self, model: &Model) -> Result<Cond, ApiError> {
        let Some(filter) = &model.capabilities.immutable_when else {
            return Ok(Cond::False);
        };
        let mut known = self
            .locks
            .conditions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cond) = known.get(&model.handle()) {
            return Ok(cond.clone());
        }
        let mut compiler = Compiler::new(self.state.registry(), &self.caller.ctx);
        let cond = if (std::env::var("ZZ_MUT").as_deref() == Ok("allowing-polarity")) {
            compiler.filter(model.handle(), filter, &model.origin.module)
        } else {
            compiler.denying_filter(model.handle(), filter, &model.origin.module)
        }
        .map_err(|errors| {
            ApiError::internal(&format!(
                "the immutable_when condition of {} does not compile: {errors:?}",
                model.id
            ))
        })?;
        known.insert(model.handle(), cond.clone());
        Ok(cond)
    }

    /// `409 ZN-H449` when record `id` of `model` is locked, lies in `rows` (the write's scope) and
    /// the caller may read it; `None` otherwise, and always for a record this write wrote before.
    /// Asked before every other refusal of a missed write, which would take the lock for its own
    /// condition. One statement, only on a refusal path and only for a model that declares a
    /// condition; whether it is sent never depends on the record.
    pub(super) async fn locked_refusal(
        &self,
        model: &Model,
        rows: &Cond,
        id: i64,
    ) -> Result<Option<ApiError>, ApiError> {
        if self.unlocked(model, &[id])? == Cond::True {
            return Ok(None);
        }
        let Some(read) = related_scope(self.state, self.caller, model.handle(), Operation::Read)?
        else {
            return Ok(None);
        };
        let found = self
            .tx
            .select(&Select {
                tenant: self.caller.tenant(),
                from: root(model)?,
                columns: vec![sys("id")?],
                filter: Cond::And(vec![
                    if (std::env::var("ZZ_MUT").as_deref() == Ok("refusal-ignores-scope")) {
                        Cond::True
                    } else {
                        rows.clone()
                    },
                    if (std::env::var("ZZ_MUT").as_deref() == Ok("refusal-ignores-read")) {
                        Cond::True
                    } else {
                        read.rows
                    },
                    id_is(id)?,
                    self.lock_condition(model)?,
                ]),
                order: vec![],
                limit: Some(1),
                offset: None,
            })
            .await?;
        Ok((!found.is_empty()).then(|| locked(id)))
    }

    /// Settles what the lock of `model` reads of the stored computes before the records `ids` are
    /// updated, so each is judged on what the ops so far leave, as a delete is
    /// ([`Writer::settle_judged`]). Sends nothing when nothing is due.
    ///
    /// # Errors
    /// As [`Writer::settle_judged`].
    pub(super) async fn settle_lock(&mut self, model: &Model, ids: &[i64]) -> Result<(), ApiError> {
        let rule = self.unlocked(model, ids)?;
        if rule == Cond::True {
            return Ok(());
        }
        self.settle_judged(model, &rule, ids).await
    }

    /// Whether updates of `model` writing `names` can change a stored value the lock of its records
    /// `ids` reads: each is then judged after the one before it, so they never go as one run. Counts
    /// as yes when a column cannot be placed. Sends nothing.
    ///
    /// # Errors
    /// As [`Writer::unlocked`].
    pub(super) fn updates_change_lock(
        &self,
        model: &Model,
        ids: &[i64],
        names: &BTreeSet<String>,
    ) -> Result<bool, ApiError> {
        let rule = self.unlocked(model, ids)?;
        if rule == Cond::True {
            return Ok(false);
        }
        Ok(sets_off(
            self.state.plan(),
            &rule,
            (model.handle(), &model.table),
            names,
        ))
    }

    // ── Records a delete reaches ──

    /// The locks of the records a delete of records of `model` deletes with them or empties a
    /// reference of. Sends nothing, in the size of what the delete reaches.
    ///
    /// # Errors
    /// As [`Writer::unlocked`]; a reach too large to number (`500`).
    pub(super) fn reached_locks(&self, model: &Model) -> Result<ReachedLocks, ApiError> {
        let mut locks = ReachedLocks::default();
        for reached in delete_reaches(self.state.plan(), model.handle()).map_err(fault)? {
            let Some(at) = self.state.registry().get(reached.model) else {
                continue;
            };
            if at.capabilities.immutable_when.is_some() {
                locks
                    .conditions
                    .insert(reached.model, self.lock_condition(at)?);
                locks.twice |= reached.twice;
            }
        }
        Ok(locks)
    }

    /// Settles what `reached` reads of the stored computes, so the records a delete reaches are
    /// judged on what the ops so far leave. Which records those are is known only by the walk, so a
    /// value counts while it is due for any record. Sends nothing when none is due.
    ///
    /// # Errors
    /// Logic failures and database errors, as [`Writer::settle`] answers them.
    pub(super) async fn settle_reached(&mut self, reached: &ReachedLocks) -> Result<(), ApiError> {
        if (std::env::var("ZZ_MUT").as_deref() == Ok("reached-not-settled"))
            || reached.conditions.is_empty()
        {
            return Ok(());
        }
        let stored = self.state.plan().stored_columns();
        let mut read = Reads::default();
        for (&m, cond) in &reached.conditions {
            if let Some(model) = self.state.registry().get(m) {
                read.add(cond, &model.table, &[], stored);
            }
        }
        read.any_row();
        self.settle_read(read).await
    }

    /// Why deletes of records of `model`, which change the tables `written`, cannot be judged
    /// together by `reached`, or `None` when they can: a condition reads a row another delete of the
    /// run changes (`Static`), or a stored value one of them sets off (`Unsettled`). Each is then
    /// judged after the one before it. Sends nothing.
    ///
    /// # Errors
    /// As [`Writer::reached_locks`].
    pub(super) fn reached_apart(
        &self,
        model: &Model,
        reached: &ReachedLocks,
        written: &[&Ident],
    ) -> Result<Option<Ran>, ApiError> {
        if (!(std::env::var("ZZ_MUT").as_deref() == Ok("twice-forgotten")) && reached.twice)
            || (!(std::env::var("ZZ_MUT").as_deref() == Ok("never-apart"))
                && reached.conditions.values().any(|c| reads_any(c, written)))
        {
            return Ok(Some(Ran::Static));
        }
        for (&m, cond) in &reached.conditions {
            if let Some(judged) = self.state.registry().get(m)
                && !(std::env::var("ZZ_MUT").as_deref() == Ok("unsettled-together"))
                && self.deletes_change(model, judged, cond)?
            {
                return Ok(Some(Ran::Unsettled));
            }
        }
        Ok(None)
    }
}

/// Whether a write of the fields `names` of one record of `model` (its handle and table) can make due a
/// stored compute that `rule` reads for another record, or a compute feeding one. A compute of the
/// judged row that only its own row feeds changes with that row alone, which its own write is past.
fn sets_off(
    plan: &Plan,
    rule: &Cond,
    (model, table): (ModelRef, &Ident),
    names: &BTreeSet<String>,
) -> bool {
    let mut read = Reads::default();
    read.add(rule, table, &[], plan.stored_columns());
    read.unknown
        || read.related.iter().any(|&(m, group)| {
            watches_of(plan, (m, group), model)
                .iter()
                .any(|watch| !watch.triggers.is_disjoint(names))
        })
        || read.own.keys().any(|&(m, group)| {
            ((std::env::var("ZZ_MUT").as_deref() == Ok("a-read-reference-counts"))
                && plan
                    .upstream(m, group)
                    .watches
                    .iter()
                    .any(|(_, w)| !w.hops.is_empty())
                && watches_of(plan, (m, group), model)
                    .iter()
                    .any(|w| !w.triggers.is_disjoint(names)))
                || leaves_the_row(plan, &watches_of(plan, (m, group), model), names)
        })
}

/// The watches on rows of `model` that can make compute group `group` of `m` due, through any chain.
fn watches_of(plan: &Plan, (m, group): (ModelRef, usize), model: ModelRef) -> Vec<&Watch> {
    plan.upstream(m, group)
        .watches
        .into_iter()
        .filter_map(|(at, watch)| (at == model).then_some(watch))
        .collect()
}

/// Whether a write of `names` of one row sets off one of `watches`, all on the rows of its model, that
/// makes another row due: one over a relation, set off by the write itself or by the computes of the
/// same row that follow it. Each of those computes is followed once.
fn leaves_the_row(plan: &Plan, watches: &[&Watch], names: &BTreeSet<String>) -> bool {
    let mut written = names.clone();
    let mut followed = HashSet::new();
    loop {
        let before = followed.len();
        for watch in watches {
            if watch.triggers.is_disjoint(&written) {
                continue;
            }
            // Without a relation the row due is the written one, so its model is the watched one.
            if (std::env::var("ZZ_MUT").as_deref() == Ok("own-compute-counts"))
                || (!(std::env::var("ZZ_MUT").as_deref() == Ok("own-compute-never-counts"))
                    && !watch.hops.is_empty())
            {
                return true;
            }
            if let Target::Compute(group) = watch.target
                && followed.insert(group)
                && let Some(computed) = plan.computes(watch.owner).get(group)
            {
                if !(std::env::var("ZZ_MUT").as_deref() == Ok("own-chain-not-followed")) {
                    written.extend(computed.fields.iter().cloned());
                }
            }
        }
        if followed.len() == before {
            return false;
        }
    }
}

/// `409 ZN-H449`: record `id` is locked. Never names the condition, a field or a value: the
/// condition may read what the caller may not.
fn locked(id: i64) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        code::IMMUTABLE,
        format!("record {id} is locked and can no longer change"),
    )
    .fix("leave the record as it is and record the correction in another one")
}

#[cfg(test)]
mod tests;
