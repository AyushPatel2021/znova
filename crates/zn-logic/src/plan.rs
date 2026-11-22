//! Which logic runs when records change (docs/decisions.md 2.2), worked out once per installation.
//!
//! - Calls are grouped by (model, declaring module, function), never by function name alone: two
//!   modules may export the same name. A group's batch holds the union of its fields' `depends`, and
//!   its result one column per field naming the function.
//! - A model's stored computes run in dependency order: a group after the groups computing a field its
//!   `depends` name on the same model.
//! - Every `depends` path of a stored compute or a logic constraint is watched at each model it passes
//!   through: a change to the field the path reads next there (or, past a `children` hop, to the
//!   inverse reference that ties a row to its parent) makes the owner rows reached by walking the path
//!   back due for a recompute or a check.

use std::collections::{BTreeSet, HashMap};

use zn_engine::manifest::{Constraint, FieldKind};
use zn_engine::registry::{Model, ModelRef, Registry};

/// The trigger of a watch only a delete of the watched rows sets off (no field has this name: `id`
/// is a system column, never written).
pub const DELETED: &str = "id";

/// One call per batch: the fields of `model` naming `function` of `module`'s bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub module: String,
    pub function: String,
    /// Fields the result holds, in declaration order.
    pub fields: Vec<String>,
    /// The union of their `depends` (empty for function defaults), sorted.
    pub depends: Vec<String>,
}

/// One step of a path: `field` of model `from`, a relation to model `to`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hop {
    pub from: ModelRef,
    pub field: String,
    pub to: ModelRef,
}

/// What a watch makes due.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Target {
    /// The group at this index of [`Plan::computes`] of the owner.
    Compute(usize),
    /// The constraint at this index of the owner's `constraints` (a logic constraint).
    Constraint(usize),
}

/// A change to one of `triggers` on rows of the watched model makes the `owner` rows reached by
/// walking `hops` backwards due for `target`. No hops: the changed rows are the owner rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    pub owner: ModelRef,
    pub target: Target,
    pub hops: Vec<Hop>,
    pub triggers: BTreeSet<String>,
}

/// The logic of an installation, by model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    computes: HashMap<ModelRef, Vec<Group>>,
    defaults: HashMap<ModelRef, Vec<Group>>,
    watches: HashMap<ModelRef, Vec<Watch>>,
}

/// Groups the fields `pick` selects by (declaring module, function), in declaration order.
fn grouped(
    model: &Model,
    pick: impl Fn(&zn_engine::registry::Field) -> Option<(&str, &[String])>,
) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for field in model.fields() {
        let Some((function, depends)) = pick(field) else {
            continue;
        };
        let at = groups
            .iter()
            .position(|g| g.module == field.origin.module && g.function == function);
        let index = if let Some(i) = at {
            i
        } else {
            groups.push(Group {
                module: field.origin.module.clone(),
                function: function.to_owned(),
                fields: Vec::new(),
                depends: Vec::new(),
            });
            groups.len() - 1
        };
        let Some(group) = groups.get_mut(index) else {
            continue;
        };
        group.fields.push(field.name.clone());
        group.depends.extend(depends.iter().cloned());
    }
    for g in &mut groups {
        g.depends.sort();
        g.depends.dedup();
    }
    groups
}

/// `groups` ordered so each runs after those computing a field its `depends` name directly; groups
/// in a cycle (which `zn check` refuses) keep their declaration order at the end.
fn ordered(groups: Vec<Group>) -> Vec<Group> {
    let mut left = groups;
    let mut out = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let ready = left.iter().position(|g| {
            !g.depends.iter().any(|d| {
                left.iter()
                    .any(|other| other != g && other.fields.iter().any(|f| f == d))
            })
        });
        match ready {
            Some(i) => out.push(left.remove(i)),
            None => {
                out.append(&mut left);
            }
        }
    }
    out
}

impl Plan {
    #[must_use]
    pub fn new(registry: &Registry) -> Self {
        let mut plan = Self::default();
        for model in registry.models() {
            let computes = ordered(grouped(model, |f| {
                f.compute
                    .as_ref()
                    .filter(|c| c.store)
                    .map(|c| (c.function.as_str(), c.depends.as_slice()))
            }));
            let defaults = grouped(model, |f| {
                f.default_function.as_deref().map(|n| (n, &[][..]))
            });
            for (i, group) in computes.iter().enumerate() {
                for path in &group.depends {
                    plan.watch(registry, model, Target::Compute(i), path);
                }
            }
            for (i, constraint) in model.constraints.iter().enumerate() {
                if let Constraint::Logic { depends, .. } = constraint {
                    for path in depends {
                        plan.watch(registry, model, Target::Constraint(i), path);
                    }
                }
            }
            if !computes.is_empty() {
                plan.computes.insert(model.handle(), computes);
            }
            if !defaults.is_empty() {
                plan.defaults.insert(model.handle(), defaults);
            }
        }
        plan
    }

    /// The model's stored computes, grouped and in dependency order.
    #[must_use]
    pub fn computes(&self, model: ModelRef) -> &[Group] {
        self.computes.get(&model).map_or(&[], Vec::as_slice)
    }

    /// The model's function defaults, grouped.
    #[must_use]
    pub fn defaults(&self, model: ModelRef) -> &[Group] {
        self.defaults.get(&model).map_or(&[], Vec::as_slice)
    }

    /// Every watch on rows of `model`.
    #[must_use]
    pub fn watches(&self, model: ModelRef) -> &[Watch] {
        self.watches.get(&model).map_or(&[], Vec::as_slice)
    }

    /// Watches `path` of `owner` for `target` at every model it passes through.
    fn watch(&mut self, registry: &Registry, owner: &Model, target: Target, path: &str) {
        let mut at = owner;
        let mut hops: Vec<Hop> = Vec::new();
        let parts: Vec<&str> = path.split('.').collect();
        for (i, part) in parts.iter().enumerate() {
            self.add(at.handle(), owner.handle(), target, &hops, part);
            let Some(field) = at.field(part) else {
                return;
            };
            let relation = matches!(
                field.kind,
                FieldKind::Ref { .. } | FieldKind::RefMany { .. } | FieldKind::Children { .. }
            );
            let Some(next) = field
                .target
                .filter(|_| relation)
                .and_then(|t| registry.get(t))
            else {
                return;
            };
            hops.push(Hop {
                from: at.handle(),
                field: (*part).to_owned(),
                to: next.handle(),
            });
            // New, moved or deleted child rows show as a change of their inverse reference.
            if let FieldKind::Children { inverse, .. } = &field.kind {
                self.add(next.handle(), owner.handle(), target, &hops, inverse);
            }
            if i + 1 == parts.len() {
                // A path ending in a relation still reads which records it reaches: deleting one
                // (its links cascade, or a `set_null` reference empties) makes the owner due.
                self.add(next.handle(), owner.handle(), target, &hops, DELETED);
                return;
            }
            at = next;
        }
    }

    fn add(&mut self, at: ModelRef, owner: ModelRef, target: Target, hops: &[Hop], trigger: &str) {
        let list = self.watches.entry(at).or_default();
        if let Some(w) = list
            .iter_mut()
            .find(|w| w.owner == owner && w.target == target && w.hops == hops)
        {
            w.triggers.insert(trigger.to_owned());
            return;
        }
        list.push(Watch {
            owner,
            target,
            hops: hops.to_vec(),
            triggers: BTreeSet::from([trigger.to_owned()]),
        });
    }
}

/// Watches as `(owner model id, target, hop fields, triggers)`, for tests and diagnostics.
#[must_use]
pub fn describe(registry: &Registry, plan: &Plan, model: ModelRef) -> Vec<String> {
    let name = |m: ModelRef| registry.get(m).map_or("?", |m| m.id.as_str()).to_owned();
    let mut out: BTreeSet<String> = BTreeSet::new();
    for w in plan.watches(model) {
        let hops: Vec<&str> = w.hops.iter().map(|h| h.field.as_str()).collect();
        let triggers: Vec<&str> = w.triggers.iter().map(String::as_str).collect();
        out.insert(format!(
            "{} {:?} [{}] on {}",
            name(w.owner),
            w.target,
            hops.join("."),
            triggers.join(",")
        ));
    }
    out.into_iter().collect()
}

#[cfg(test)]
impl Plan {
    /// This plan plus a watch of `path` of `owner` for its constraint 0.
    fn with_path(mut self, registry: &Registry, owner: ModelRef, path: &str) -> Self {
        if let Some(m) = registry.get(owner) {
            self.watch(registry, m, Target::Constraint(0), path);
        }
        self
    }
}

#[cfg(test)]
mod tests;
