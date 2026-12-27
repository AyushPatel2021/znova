//! The index of a view's default grouping (docs/decisions.md 4.2 part 3, section 5 "Indexes for
//! declared paths"): `(tenant_id, k1[, k2], <default order>, id)`, so the group route reads its
//! group page in key order off the index and each group's first records as one range of it in the
//! model's order, stopping at the records' limit (`zn_sql::render` `grouped.rs`).
//!
//! The keys are the plain terms the view's kind shows, at most two: a board's columns and lanes
//! (2), a timeline's rows (1), a grouped list's first two levels; a chart, a pivot or a calendar
//! reads its groups whole, so it declares none. A bucket term ends the keys: its groups are ranges
//! of its field (VK2).

use super::listed::{KEY_BYTES, width};
use super::{Cover, Index, Leaf, Need, Order, unbounded};
use crate::manifest::{FieldKind, GroupTerm, View};
use crate::physical::ModelKey;
use std::collections::BTreeMap;

/// The most terms of a view of `kind` an index holds: the terms its records are read under.
fn shown_terms(kind: &str) -> usize {
    match kind {
        "board" | "list" => 2,
        "timeline" => 1,
        _ => 0,
    }
}

/// The plain terms of `view`'s default grouping its index holds, with their positions: the leading
/// plain terms, at most [`shown_terms`] of its kind. Nothing is allocated for a view without a
/// grouping.
pub(super) fn shown(view: &View) -> impl Iterator<Item = (usize, &str)> {
    let most = if view.group_by.is_empty() {
        0
    } else {
        shown_terms(&view.kind)
    };
    view.group_by
        .iter()
        .take(most)
        .map_while(|term| match term {
            GroupTerm::Field(field)
            | GroupTerm::Term {
                field,
                bucket: None,
                ..
            } => Some(field.as_str()),
            GroupTerm::Term {
                bucket: Some(_), ..
            } => None,
        })
        .enumerate()
}

/// Adds `need` (a [`super::Use::Grouping`] need) to the terms of its view: [`super::needs`] lists
/// one view's terms one after the other.
pub(super) fn collect(groupings: &mut Vec<Vec<Need>>, need: Need) {
    match groupings.last_mut() {
        Some(terms)
            if terms
                .first()
                .is_some_and(|t| t.used == need.used && t.module == need.module) =>
        {
            terms.push(need);
        }
        _ => groupings.push(vec![need]),
    }
}

/// The first term's need and the key after `tenant_id` of the index one view's grouping `terms`
/// asks for: the leading terms on bounded columns the planner may index, then the model's default
/// order without them (its index's terms, `id` last; `id` alone without one); `None` when the first
/// term cannot be indexed, a term of the order is wide ([`Order::wide`], whose bound is unknown),
/// or the key does not fit an index entry.
pub(super) fn terms(
    index: &Index<'_>,
    orders: &BTreeMap<&ModelKey, &Order>,
    terms: Vec<Need>,
) -> Option<(Need, Vec<(Leaf, bool)>)> {
    let entry = index.models.get(terms.first()?.model_id.as_str())?;
    let bounded = |n: &Need| {
        matches!(n.cover, Cover::Planned | Cover::Derived)
            && entry
                .fields
                .get(n.path.as_str())
                .is_some_and(|(_, f)| unbounded(&f.kind).is_none())
    };
    let mut key: Vec<(Leaf, bool)> = Vec::with_capacity(terms.len() + 2);
    for n in terms.iter().take_while(|n| bounded(n)) {
        if !key.iter().any(|(leaf, _)| *leaf == n.leaf) {
            key.push((n.leaf.clone(), false));
        }
    }
    let first = terms.into_iter().next()?;
    if key.is_empty() {
        return None;
    }
    let id = Leaf::System("id");
    match orders.get(&first.model) {
        Some(order) if !order.wide.is_empty() => return None,
        Some(order) => {
            let rest: Vec<(Leaf, bool)> = order
                .terms
                .iter()
                .filter(|(leaf, _)| !key.iter().any(|(k, _)| k == leaf))
                .cloned()
                .collect();
            key.extend(rest);
        }
        None => key.push((id, false)),
    }
    let bytes = key.iter().fold(0_u32, |sum, (leaf, _)| {
        sum.saturating_add(width(index, &first.model_id, leaf))
    });
    (bytes <= KEY_BYTES).then_some((first, key))
}

/// Whether field `name` of `model` is a term the grouping of a view of `module` (which depends on
/// `depends`) may use, by the rules `zn check` applies to it: a stored column of its own that is not
/// secret, sensitive, json or a file (`crate::compile::group::term`), of a module the view's module
/// sees, itself or a direct dependency (`crate::registry::Registry::sees`, as `check/views.rs`
/// reads a term). Any other term is refused there, so it declares no path here (and no second
/// finding beside the refusal), and it ends the terms after it ([`super::needs`]).
pub(super) fn groupable(
    index: &Index<'_>,
    module: &str,
    depends: &[String],
    model: &str,
    name: &str,
) -> bool {
    let Some((key, f)) = index.models.get(model).and_then(|e| e.fields.get(name)) else {
        return false;
    };
    let seen = key.declared_by == module || depends.contains(&key.declared_by);
    let stored = f.compute.as_ref().is_none_or(|c| c.store);
    let kind = !matches!(
        f.kind,
        FieldKind::RefMany { .. }
            | FieldKind::Children { .. }
            | FieldKind::Json
            | FieldKind::File { .. }
    );
    seen && stored && kind && !f.secret && !f.sensitive
}
