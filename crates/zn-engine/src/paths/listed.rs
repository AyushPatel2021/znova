//! The list index of an equality condition (docs/decisions.md section 5 "Indexes for declared
//! paths", *Filter in the default order*): `(tenant_id, column, <default order>, id)`, so a list
//! filtered by the column reads one range already in the model's default order, instead of walking
//! the order's index past every row that does not match.

use std::collections::BTreeMap;

use super::{Cover, Index, Leaf, Need, Order, Use, unbounded};
use crate::filter::Op;
use crate::manifest::{Constraint, FieldKind};
use crate::physical::ModelKey;

/// The most bytes the columns of a list index may hold together, so an entry with the tenant stays
/// under the B-tree's limit (about 2,700 bytes) and no insert fails for it.
/// The 100 bytes left over are for `tenant_id`, `id` and the entry's own headers.
const KEY_BYTES: u32 = 2_600;

/// What a column that is not a string takes, generously (a `numeric` of any declared precision).
const FIXED_BYTES: u32 = 32;

/// The key after `tenant_id` of the list index `need` asks for, or `None` when it asks for none:
/// only an `=` condition of a record rule or a schedule, on the model itself (a condition reached
/// through a relation is read by the semijoin, in no order), on a bounded column that is not
/// unique on its own, of a model whose default order has an index, and only while the whole key
/// fits an index entry.
pub(super) fn terms(
    index: &Index<'_>,
    orders: &BTreeMap<&ModelKey, &Order>,
    need: &Need,
) -> Option<Vec<(Leaf, bool)>> {
    let declared = matches!(need.used, Use::Rule(_) | Use::Schedule(_));
    let covered = matches!(need.cover, Cover::Planned | Cover::Derived);
    let id = Leaf::System("id");
    if !declared || !covered || need.op != Op::Eq || need.path.contains('.') || need.leaf == id {
        return None;
    }
    let order = orders.get(&need.model)?;
    // A wide term's own bound is unknown, so nothing is added beside it.
    if !order.wide.is_empty() {
        return None;
    }
    let entry = index.models.get(need.model_id.as_str())?;
    if let Some((_, f)) = entry.fields.get(need.path.as_str()) {
        let unique = entry.model.constraints.iter().any(
            |c| matches!(c, Constraint::Unique { fields, .. } if fields[..] == [f.name.clone()]),
        );
        if unique || f.secret || unbounded(&f.kind).is_some() {
            return None;
        }
    }
    let mut key = vec![(need.leaf.clone(), false)];
    key.extend(order.terms.iter().filter(|(l, _)| *l != need.leaf).cloned());
    let bytes = key.iter().fold(0_u32, |sum, (leaf, _)| {
        sum.saturating_add(width(index, &need.model_id, leaf))
    });
    (bytes <= KEY_BYTES).then_some(key)
}

/// The most bytes a value of `leaf` takes in an index entry.
fn width(index: &Index<'_>, model: &str, leaf: &Leaf) -> u32 {
    let Leaf::Field(key) = leaf else {
        return FIXED_BYTES;
    };
    index
        .models
        .get(model)
        .and_then(|e| e.fields.values().find(|(k, _)| k == key))
        .and_then(|(_, f)| match f.kind {
            // Four bytes a character, and the length header.
            FieldKind::String { max: Some(max) } => Some(max.saturating_mul(4).saturating_add(4)),
            _ => None,
        })
        .unwrap_or(FIXED_BYTES)
}
