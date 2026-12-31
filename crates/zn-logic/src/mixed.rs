//! A stored total whose rows mix currencies, met by an install (docs/decisions.md 7.20 part 5 "Mixing,
//! at run time"). Such a total was stored before anything compared the currencies, so its rows are the
//! tenant's own and only a person can say which currency is right. One the tenant had before keeps its
//! stored value, counted and named ([`KeptTotals`]), like an amount that does not fit its currency
//! (`ZN-H870`); one whose column is new has nothing to keep, so its tenant is held (`ZN-M160`).

use std::collections::{BTreeMap, BTreeSet};

use zn_engine::registry::{Model, ModelRef};
use zn_runtime::{LogicCode, LogicError};

use crate::plan::Group;

/// The records a kept total names; the others are only counted.
pub const NAMED: usize = 10;

/// Whether `error`, thrown by `group` of `model`, is the mix check of a formula (`ZN-H871`, which the
/// SDK's `records.ts` writes in front of its text). Only of a formula: a module's own function may
/// throw any text, and that stays its own error.
#[must_use]
pub fn refused(model: &Model, group: &Group, error: &LogicError) -> bool {
    error.code == LogicCode::Error
        && error.message.starts_with("ZN-H871: ")
        && !group.fields.is_empty()
        && group.fields.iter().all(|name| {
            model
                .field(name)
                .and_then(|f| f.compute.as_ref())
                .is_some_and(|c| c.formula.is_some())
        })
}

/// The stored computes a tenant had before the install, as (model id, field name).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Had(BTreeSet<(String, String)>);

impl Had {
    /// Whether every field of `group` had its column.
    #[must_use]
    pub fn holds(&self, model: &Model, group: &Group) -> bool {
        group
            .fields
            .iter()
            .all(|f| self.0.contains(&(model.id.clone(), f.clone())))
    }
}

impl FromIterator<(String, String)> for Had {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(fields: I) -> Self {
        Self(fields.into_iter().collect())
    }
}

/// The records of one total that kept their stored value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Records {
    pub count: u64,
    /// The first [`NAMED`] of them.
    pub first: Vec<i64>,
}

impl Records {
    pub fn add(&mut self, id: i64) {
        self.count = self.count.saturating_add(1);
        if self.first.len() < NAMED {
            self.first.push(id);
        }
    }
}

/// The totals an install left as stored because their rows mix currencies, by (model id, field name).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptTotals(BTreeMap<(String, String), Records>);

impl KeptTotals {
    /// Adds record `id` of `model` under each field of `group`.
    pub fn add(&mut self, model: &Model, group: &Group, id: i64) {
        for field in &group.fields {
            self.0
                .entry((model.id.clone(), field.clone()))
                .or_default()
                .add(id);
        }
    }

    /// Takes in `other`, whose totals replace the ones already here: a later pass reads every record
    /// of a total, those an earlier one met included.
    pub fn replace(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    /// The kept records of `field` of `model`.
    #[must_use]
    pub fn of(model: &str, field: &str, records: Records) -> Self {
        Self(BTreeMap::from([(
            (model.to_owned(), field.to_owned()),
            records,
        )]))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Each total as (model id, field name) with its records, in that order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str, &Records)> {
        self.0
            .iter()
            .map(|((model, field), records)| (model.as_str(), field.as_str(), records))
    }
}

/// What a settle of an install does with a mixed total ([`crate::Effects::keep_mixed`]).
#[derive(Debug)]
pub(crate) struct Install<'a> {
    pub had: &'a Had,
    /// The records this write created: their totals hold nothing worth keeping yet.
    pub created: BTreeSet<(ModelRef, i64)>,
    pub kept: KeptTotals,
    /// The record whose total ended the settle: its model's id and its own.
    pub stopped: Option<(String, i64)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_total_counts_every_record_and_names_the_first() {
        let mut records = Records::default();
        for id in 1..=25 {
            records.add(id);
        }
        assert_eq!(records.count, 25);
        assert_eq!(records.first, (1..=10).collect::<Vec<i64>>());
    }
}
