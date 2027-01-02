//! Records whose logic reads a required field without a value (docs/decisions.md 5 "A held
//! bridge", "Logic over an empty value"). Only a loose column holds one: a bridge's required field,
//! in a record made while the bridge waited. A function's type promises the value, so such a record
//! is not computed and not judged: its stored value stays, it is counted, and the write that gives
//! the value runs the compute and the constraint again. One write is refused: the one whose own
//! record would be left without a value in a required stored compute ([`Unfilled`]).

use std::collections::{BTreeMap, BTreeSet};

use zn_engine::manifest::Constraint;
use zn_engine::registry::{Model, ModelRef, Registry};

use crate::load::Empty;
use crate::mixed::{Kept, KeptTotals};
use crate::plan::{Group, Plan};

/// A record a write would leave without a value in a required stored compute, since a required field
/// the compute reads holds none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unfilled {
    /// The record's model and the compute's field.
    pub model: String,
    pub field: String,
    /// The record; `None` for one not inserted yet.
    pub id: Option<i64>,
    /// The record without the value, and its field. Its `row` is the record's row in a create.
    pub input: Empty,
}

/// What one settle left as it was, per compute group and per constraint.
#[derive(Debug, Default)]
pub(crate) struct Left {
    computes: BTreeMap<(ModelRef, usize), BTreeMap<i64, Empty>>,
    constraints: BTreeMap<(ModelRef, usize), BTreeSet<i64>>,
}

impl Left {
    /// Group `at` ran for `ids`, and `empty` of them, by id, were left out. One left out before and
    /// computed now is left out no more: another group of the write gave its value.
    pub fn ran(&mut self, at: (ModelRef, usize), ids: &[i64], empty: Vec<(i64, Empty)>) {
        if let Some(rows) = self.computes.get_mut(&at) {
            for id in ids {
                rows.remove(id);
            }
            if rows.is_empty() {
                self.computes.remove(&at);
            }
        }
        if !empty.is_empty() {
            self.computes.entry(at).or_default().extend(empty);
        }
    }

    /// Constraint `at` was not judged for the records of `empty`.
    pub fn unjudged(&mut self, at: (ModelRef, usize), empty: &[(i64, Empty)]) {
        if !empty.is_empty() {
            let ids = empty.iter().map(|(id, _)| *id);
            self.constraints.entry(at).or_default().extend(ids);
        }
    }

    /// The records left out per group, with what each reads without a value.
    pub fn computes(
        &self,
    ) -> impl Iterator<Item = (&(ModelRef, usize), &BTreeMap<i64, Empty>)> + use<'_> {
        self.computes.iter()
    }

    /// What was left, by field and constraint name, taken.
    pub fn take(&mut self, registry: &Registry, plan: &Plan) -> Skipped {
        let mut skipped = Skipped::default();
        for ((m, at), rows) in std::mem::take(&mut self.computes) {
            if let (Some(model), Some(group)) = (registry.get(m), plan.computes(m).get(at)) {
                let ids: Vec<i64> = rows.into_keys().collect();
                skipped.computes.add(model, group, &ids);
            }
        }
        for ((m, at), ids) in std::mem::take(&mut self.constraints) {
            let Some(model) = registry.get(m) else {
                continue;
            };
            if let Some(Constraint::Logic { name, .. }) = model.constraints.get(at) {
                skipped.constraints.named(model, name, ids);
            }
        }
        skipped
    }
}

/// The records whose stored computes and constraints were passed over, by (model id, field) and
/// (model id, constraint name).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skipped {
    pub computes: Kept,
    pub constraints: Kept,
}

impl Skipped {
    /// Takes in `later`, what the settle after this one left.
    pub fn extend(&mut self, later: Self) {
        self.computes.extend(later.computes);
        self.constraints.extend(later.constraints);
    }

    /// The counts with their first records.
    #[must_use]
    pub fn totals(&self) -> Totals {
        Totals {
            computes: self.computes.totals(),
            constraints: self.constraints.totals(),
        }
    }
}

/// [`Skipped`] as counts with the first records of each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Totals {
    pub computes: KeptTotals,
    pub constraints: KeptTotals,
}

impl Totals {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.computes.is_empty() && self.constraints.is_empty()
    }
}

/// The first of the fields `names` without a value in `row`, their stored values in that order.
pub(crate) fn unfilled<'f>(
    names: &[&'f str],
    row: &[Option<zn_sql::query::Value>],
) -> Option<&'f str> {
    names
        .iter()
        .zip(row)
        .find_map(|(name, value)| value.is_none().then_some(*name))
}

/// The required fields of `group` of `model` with a column: what a record may not be left without.
pub(crate) fn required<'m>(model: &'m Model, group: &Group) -> Vec<(&'m str, &'m zn_sql::Ident)> {
    group
        .fields
        .iter()
        .filter_map(|name| model.field(name))
        .filter(|f| f.required)
        .filter_map(|f| Some((f.name.as_str(), f.column()?)))
        .collect()
}
