//! The index keys a page may be split on (docs/decisions.md section 3 "Keyset pages split by
//! runs"): per model, the keys of the indexes the planner builds ([`crate::paths::keys`]: a default
//! order's index and a filter path's `(column, id)`) and the primary key, read once with the
//! registry, so the reader splits a keyset page only on an index the planner and the database hold.

use std::collections::{HashMap, HashSet};

use zn_sql::Ident;
use zn_sql::query::{Dir, OrderBy};

use super::{Model, Registry};
use crate::manifest::Manifest;
use crate::paths::{Leaf, keys};
use crate::physical::FieldKey;

impl Registry {
    /// Sets every model's [`Model::held`] keys from `manifests` (this installation's): linear in
    /// models, fields and declared paths.
    pub(super) fn plan_keys(&mut self, manifests: &[Manifest]) {
        let Ok(id) = Ident::new("id") else {
            return;
        };
        let mut columns: HashMap<FieldKey, Ident> = HashMap::new();
        // The keys each model holds already (by its place), so a key many paths share is kept once
        // in linear time.
        let mut seen: HashSet<(usize, Vec<(Ident, bool)>)> = HashSet::new();
        for (at, m) in self.models.iter_mut().enumerate() {
            seen.insert((at, vec![(id.clone(), false)]));
            m.keys = vec![vec![(id.clone(), false)]];
            for f in &m.fields {
                if let Some(c) = f.column() {
                    columns.insert(f.key.clone(), c.clone());
                }
            }
        }
        for (model, key) in keys(manifests) {
            let Some(at) = self.key_index.get(&model).map(|h| h.0) else {
                continue;
            };
            let Some(m) = self.models.get_mut(at) else {
                continue;
            };
            let key: Option<Vec<(Ident, bool)>> = key
                .iter()
                .map(|(leaf, desc)| {
                    let column = match leaf {
                        Leaf::System(name) => Ident::new(name).ok(),
                        Leaf::Field(field) => columns.get(field).cloned(),
                    };
                    column.map(|c| (c, *desc))
                })
                .collect();
            if let Some(key) = key
                && seen.insert((at, key.clone()))
            {
                m.keys.push(key);
            }
        }
    }
}

impl Model {
    /// How many leading terms of `order` (a compiled order of this model) one index the planner
    /// builds holds: its key, after `tenant_id`, starts with those terms, each the same column in
    /// the same direction and null placement (`DESC NULLS LAST` or `ASC NULLS LAST`), or every one
    /// of them reversed (a backward scan: an all-descending order of never-null terms sorted
    /// `NULLS FIRST` reads its ascending twin). `zn_sql::keyset::split` splits only the runs that
    /// end within it; 0 when no index holds the first term.
    #[must_use]
    pub fn held(&self, order: &[OrderBy]) -> usize {
        self.keys
            .iter()
            .map(|key| held_by(key, order))
            .max()
            .unwrap_or(0)
    }
}

/// The leading terms of `order` `key` holds read forward or backward, whichever is more.
fn held_by(key: &[(Ident, bool)], order: &[OrderBy]) -> usize {
    let along = |backward: bool| {
        key.iter()
            .zip(order)
            .take_while(|((column, desc), term)| {
                term.col.column == *column
                    && (term.dir == Dir::Desc) == (*desc != backward)
                    && term.nulls_first == backward
            })
            .count()
    };
    along(false).max(along(true))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value as Json, json};

    use super::*;
    use crate::compile::{Companies, Compiler, Ctx, Date, FilterLimits, INLINE_COMPANIES, Reader};
    use crate::manifest::OrderTerm;
    use crate::physical::Catalog;

    fn field(name: &str, id: u32, kind: &Json, required: bool) -> Json {
        json!({"name": name, "stable_id": id, "label": "L", "help": "H", "type": kind,
               "pii": false, "required": required})
    }

    fn model(name: &str, id: u32, order: &Json) -> Json {
        let int = json!({"kind": "int"});
        json!({"id": format!("t:{name}"), "stable_id": id, "label": "M", "help": "H",
        "order": order,
        "fields": [
            field("a", 1, &int, true),
            field("b", 2, &int, true),
            field("when", 3, &json!({"kind": "datetime"}), false),
            field("number", 4, &json!({"kind": "string", "max": 32}), true),
            field("n", 5, &int, false),
            field("s", 6, &json!({"kind": "string"}), true),
            field("k", 7, &int, false),
            field("x", 8, &int, false)
        ]})
    }

    /// One model per class of default order (docs/decisions.md section 3 "Keyset pages split by
    /// runs"), and a rule on `k`, a filter path the planner indexes `(k, id)`.
    fn manifests() -> Vec<Manifest> {
        let manifest = json!({
            "format": 1,
            "module": {"name": "t", "version": "0.1.0", "framework": "^0.1", "label": "T",
                       "summary": "S"},
            "roles": [{"id": "t:user", "label": "U", "help": "H"}],
            "models": [
                model("sales", 1, &json!([{"field": "when", "desc": true}, {"field": "number"}])),
                model("mixed", 2, &json!([{"field": "a", "desc": true}, {"field": "b"}])),
                model("twin", 3, &json!([{"field": "a", "desc": true}])),
                model("cut", 4, &json!([{"field": "n", "desc": true}, {"field": "s"}])),
                model("plain", 5, &json!([]))
            ],
            "rules": [{"name": "by_k", "model": "t:plain", "roles": ["t:user"],
                       "filter": ["k", "=", 1], "ops": {"read": true}}]
        });
        vec![serde_json::from_value(manifest).unwrap_or_else(|e| panic!("{e}"))]
    }

    fn registry() -> Registry {
        Registry::load(&manifests(), &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn ctx() -> Ctx {
        Ctx {
            user: Some(7),
            company: Some(3),
            companies: Companies::Listed(vec![3]),
            tenant: 1,
            today: Date::UNIX_EPOCH,
            utc_offset_minutes: 0,
            inline_companies: INLINE_COMPANIES,
            filter_limits: FilterLimits::DEFAULT,
        }
    }

    /// The compiled order of `model` for `terms` (its default when empty) and how many of its
    /// leading terms an index the planner builds holds.
    fn held(reg: &Registry, model: &str, terms: &[(&str, bool)]) -> (usize, usize) {
        let m = reg.model(model).unwrap_or_else(|| panic!("{model}"));
        let terms: Vec<OrderTerm> = terms
            .iter()
            .map(|(f, desc)| OrderTerm {
                field: (*f).to_owned(),
                desc: *desc,
            })
            .collect();
        let ctx = ctx();
        let mut c = Compiler::new(reg, &ctx);
        let order = c
            .order_with(m.handle(), &terms, Reader::Declared("t"))
            .unwrap_or_else(|e| panic!("{e:?}"));
        (m.held(&order), order.len())
    }

    #[test]
    fn every_class_of_default_order_is_held_by_its_own_index() {
        let reg = registry();
        // `when DESC NULLS LAST, number, id`: the order's index, whole.
        assert_eq!(held(&reg, "t:sales", &[]), (3, 3));
        // `a DESC NULLS LAST, b, id`: mixed directions, whole.
        assert_eq!(held(&reg, "t:mixed", &[]), (3, 3));
        // `a DESC NULLS FIRST, id DESC NULLS FIRST`: the ascending twin read backward.
        assert_eq!(held(&reg, "t:twin", &[]), (2, 2));
        // `n DESC NULLS LAST, s, id`: the planner cuts the index at the unbounded `s`, `(n, id)`.
        assert_eq!(held(&reg, "t:cut", &[]), (1, 3));
        // No order: `id`, the primary key.
        assert_eq!(held(&reg, "t:plain", &[]), (1, 1));
    }

    #[test]
    fn a_caller_order_is_held_only_by_an_index_in_its_directions() {
        let reg = registry();
        // The filter path's `(k, id)` holds `k ASC NULLS LAST, id`.
        assert_eq!(held(&reg, "t:plain", &[("k", false)]), (2, 2));
        // `k DESC NULLS LAST, id DESC`: read backward the index gives `k DESC NULLS FIRST`.
        assert_eq!(held(&reg, "t:plain", &[("k", true)]), (0, 2));
        // `k, x, id`: only `k` is held.
        assert_eq!(held(&reg, "t:plain", &[("k", false), ("x", false)]), (1, 3));
        // A column no index leads.
        assert_eq!(held(&reg, "t:plain", &[("x", false)]), (0, 2));
        // `id` either way: the primary key, forward or backward.
        assert_eq!(held(&reg, "t:plain", &[("id", false)]), (1, 1));
        assert_eq!(held(&reg, "t:plain", &[("id", true)]), (1, 1));
        // Another model's index holds nothing here: `(k, id)` is `t:plain`'s.
        assert_eq!(held(&reg, "t:sales", &[("k", false)]), (0, 2));
        // The twin's index does not hold the order with nulls last on `a`, which the compiler
        // writes when `id` ascending makes the order mixed.
        assert_eq!(held(&reg, "t:twin", &[("a", true), ("id", false)]), (0, 2));
    }

    #[test]
    fn the_held_terms_are_the_terms_of_the_planned_order_index() {
        // For every order `paths::orders` plans, the compiled default order is held exactly as far
        // as the index's own terms name its columns: whole for every class, up to the cut for an
        // order the planner cuts.
        let manifests = manifests();
        let reg = registry();
        let planned = crate::paths::orders(&manifests);
        assert_eq!(
            planned.len(),
            4,
            "every model but the one ordered by id alone"
        );
        for order in planned {
            let m = reg
                .model(&order.model_id)
                .unwrap_or_else(|| panic!("model"));
            let ctx = ctx();
            let compiled = Compiler::new(&reg, &ctx)
                .order_with(m.handle(), &[], Reader::Declared("t"))
                .unwrap_or_else(|e| panic!("{e:?}"));
            let named = |leaf: &Leaf| match leaf {
                Leaf::System(name) => (*name).to_owned(),
                Leaf::Field(key) => m
                    .fields()
                    .iter()
                    .find(|f| f.key == *key)
                    .and_then(|f| f.column())
                    .map_or_else(String::new, |c| c.as_str().to_owned()),
            };
            let same = compiled
                .iter()
                .zip(&order.terms)
                .take_while(|(t, (leaf, _))| t.col.column.as_str() == named(leaf))
                .count();
            assert_eq!(m.held(&compiled), same, "{}", order.model_id);
        }
    }
}
