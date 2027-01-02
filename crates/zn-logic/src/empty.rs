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

#[cfg(test)]
mod tests {
    use super::*;
    use zn_engine::manifest::Manifest;
    use zn_engine::physical::Catalog;

    fn read(row: usize) -> Empty {
        Empty {
            row,
            model: "shop:unit".into(),
            id: 70,
            field: "code".into(),
        }
    }

    /// A model with two computes, the first of two fields, and a logic constraint.
    fn shop() -> Registry {
        let field = |name: &str, id: u32, compute: &str| {
            let mut f = serde_json::json!({"name": name, "stable_id": id, "label": name,
                "help": name, "type": {"kind": "int"}, "required": name == "size"});
            if !compute.is_empty() {
                f["readonly"] = serde_json::json!(true);
                f["compute"] =
                    serde_json::json!({"function": compute, "depends": ["weight"], "store": true});
            }
            f
        };
        let manifest: Manifest = serde_json::from_value(serde_json::json!({
            "format": 1,
            "module": {"name": "shop", "version": "1.0.0", "framework": "^0.1", "label": "Shop",
                       "summary": "Shop"},
            "models": [{"id": "shop:item", "stable_id": 1, "label": "Item", "help": "An item",
                "fields": [field("weight", 1, ""), field("size", 2, "measure"),
                           field("depth", 3, "measure"), field("rank", 4, "ranked")],
                "constraints": [{"kind": "logic", "name": "fits", "function": "fits",
                                 "depends": ["weight"], "message": "It fits"}]}],
            "logic": {"file": "dist/logic.js", "sha256": "0".repeat(64),
                      "exports": ["fits", "measure", "ranked"],
                      "files": [{"path": "models/item.ts", "line": 1}]},
        }))
        .unwrap();
        Registry::load(&[manifest], &Catalog::default()).unwrap()
    }

    #[test]
    fn a_settle_names_what_it_left_by_field_and_by_constraint() {
        let registry = shop();
        let plan = Plan::new(&registry);
        let model = registry.model("shop:item").unwrap();
        let of = |name: &str| {
            let groups = plan.computes(model.handle());
            let at = groups
                .iter()
                .position(|g| g.fields.iter().any(|f| f == name));
            (model.handle(), at.unwrap())
        };
        let mut left = Left::default();
        left.ran(of("size"), &[4, 5, 6], vec![(4, read(0)), (6, read(2))]);
        left.ran(of("rank"), &[4], vec![(4, read(0))]);
        // A later group gave 4 its value, so both its computes ran; 6 was left again, once.
        left.ran(of("size"), &[4, 6], vec![(6, read(1))]);
        left.ran(of("rank"), &[4], Vec::new());
        left.unjudged((model.handle(), 0), &[(5, read(0))]);
        left.unjudged((model.handle(), 0), &[]);
        assert_eq!(
            left.computes().count(),
            1,
            "a group with nothing left is gone"
        );
        let mut skipped = left.take(&registry, &plan);
        let listed = |totals: &KeptTotals| -> Vec<(String, u64, Vec<i64>)> {
            let of = |(_, name, r): (&str, &str, &crate::mixed::Records)| {
                (name.to_owned(), r.count, r.first.clone())
            };
            totals.iter().map(of).collect()
        };
        let totals = skipped.totals();
        assert_eq!(
            listed(&totals.computes),
            [("depth".into(), 1, vec![6]), ("size".into(), 1, vec![6])]
        );
        assert_eq!(listed(&totals.constraints), [("fits".into(), 1, vec![5])]);
        assert!(!totals.is_empty());
        // Taken: the next settle starts with none, and its own are added to the ones before.
        assert!(left.take(&registry, &plan).totals().is_empty());
        left.unjudged((model.handle(), 0), &[(5, read(0)), (8, read(1))]);
        skipped.extend(left.take(&registry, &plan));
        let totals = skipped.totals();
        assert_eq!(
            listed(&totals.constraints),
            [("fits".into(), 2, vec![5, 8])]
        );
        assert_eq!(listed(&totals.computes).len(), 2);
    }

    #[test]
    fn only_a_required_compute_may_not_stay_without_a_value() {
        let registry = shop();
        let plan = Plan::new(&registry);
        let model = registry.model("shop:item").unwrap();
        assert!(plan.required(model.handle()));
        let names = |at: usize| -> Vec<&str> {
            let group = &plan.computes(model.handle())[at];
            required(model, group).into_iter().map(|(n, _)| n).collect()
        };
        let all: Vec<Vec<&str>> = (0..plan.computes(model.handle()).len())
            .map(names)
            .collect();
        assert!(
            all.contains(&vec!["size"]) && all.contains(&vec![]),
            "{all:?}"
        );
        let one = Some(zn_sql::query::Value::Int(1));
        assert_eq!(unfilled(&["a", "b"], &[one.clone(), None]), Some("b"));
        assert_eq!(unfilled(&["a", "b"], &[one.clone(), one]), None);
    }
}
