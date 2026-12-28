//! The index keys a page may be split on (docs/decisions.md section 3 "Keyset pages split by
//! runs"): per model, the keys of the indexes the planner builds ([`crate::paths::keys`]: a default
//! order's index, a filter path's `(column, id)` and a sole rule's list index, its column then the
//! default order without it) and the primary key, read once with the registry, so the reader
//! splits a keyset page only on an index the planner and the database hold.
//! The same keys tell which arms of an `OR` a list may read as one ordered branch each
//! ([`Model::arms`]; section 5 "Indexes for declared paths", *One branch per rule*).

use std::collections::{HashMap, HashSet};

use zn_sql::Ident;
use zn_sql::query::{CmpOp, Cond, Dir, OrderBy};

use super::{Model, Registry};
use crate::compile::ROOT_ALIAS;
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

// ── One branch per rule (docs/decisions.md section 5 "Indexes for declared paths", *One branch per rule*) ──

impl Model {
    /// The arms a list of this model read under `filter` in `order` (a compiled order) may read as
    /// one ordered branch each (`zn_sql::query::Read::arms`): the conditions of the first `OR`
    /// among `filter`'s conjuncts (through nested `AND`s) that has two or more (through nested
    /// `OR`s), each holding, among its own conjuncts, an equality of a root column with a value
    /// that leads a key of an index the planner builds whose other columns hold the whole of
    /// `order` (but its terms on that column, which the equality fixes), as [`Model::held`] counts
    /// it. So each branch is one range of its own index, already in the page's order: a principal
    /// with several sole record rules (each rule's list index, section 5 *Filter in the default
    /// order*), or a model ordered by `id` alone with a `(column, id)` index per condition. Empty
    /// when no `OR` qualifies: an arm no index hands in order would walk the order's index past
    /// every row it does not match, where the `OR` stops at the first rows of any. The arms are
    /// conjuncts of `filter`'s `OR`, so reading `filter AND arm` per arm never widens it.
    #[must_use]
    pub fn arms(&self, filter: &Cond, order: &[OrderBy]) -> Vec<Cond> {
        if order.is_empty() {
            return Vec::new();
        }
        let mut conjuncts = Vec::new();
        flatten(filter, false, &mut conjuncts);
        for c in conjuncts {
            if !matches!(c, Cond::Or(_)) {
                continue;
            }
            let mut arms = Vec::new();
            flatten(c, true, &mut arms);
            if arms.len() > 1 && arms.iter().all(|a| self.ordered(a, order)) {
                return arms.into_iter().cloned().collect();
            }
        }
        Vec::new()
    }

    /// Whether one of `arm`'s conjuncts is `<root column> = <value>` on a column that leads an index
    /// key whose other columns hold all of `order` but its terms on that column: the equality fixes
    /// the column within the arm, so a term on it sorts nothing there, wherever it stands (a list
    /// index leaves its column out of the order it holds, #666).
    fn ordered(&self, arm: &Cond, order: &[OrderBy]) -> bool {
        let mut conjuncts = Vec::new();
        flatten(arm, false, &mut conjuncts);
        conjuncts.iter().any(|c| match c {
            Cond::Cmp {
                col, op: CmpOp::Eq, ..
            } if col.alias.as_str() == ROOT_ALIAS => {
                let rest_of_order: Vec<OrderBy> = order
                    .iter()
                    .filter(|t| !(t.col.alias == col.alias && t.col.column == col.column))
                    .cloned()
                    .collect();
                self.keys.iter().any(|key| {
                    key.split_first().is_some_and(|((first, _), rest)| {
                        *first == col.column && held_by(rest, &rest_of_order) == rest_of_order.len()
                    })
                })
            }
            _ => false,
        })
    }
}

/// The parts of `c` through nested `OR`s (`or`) or nested `AND`s (not `or`); `c` itself when it is
/// neither.
fn flatten<'c>(c: &'c Cond, or: bool, out: &mut Vec<&'c Cond>) {
    match c {
        Cond::Or(parts) if or => parts.iter().for_each(|p| flatten(p, or, out)),
        Cond::And(parts) if !or => parts.iter().for_each(|p| flatten(p, or, out)),
        _ => out.push(c),
    }
}

// ── A grouping's key path (docs/decisions.md section 5, *A view's grouping*, #841) ──

impl Model {
    /// Whether an index the planner builds on this model's table leads, after `tenant_id`, with
    /// exactly `columns` (in any order): then a group's rows, every key fixed, are one range of
    /// it, and a grouped read reads each group's records with a lateral of its own
    /// (`zn_sql::query::KeyPath::Index`); otherwise one partitioned scan reads them for the whole
    /// page (`KeyPath::Scan`). The indexes are the planner's own, never guessed from names: the
    /// keys of [`Model::held`] (the declared paths' indexes and the primary key), the
    /// `(tenant_id, column)` index of a `ref` field or one marked `index` (`zn_schema` plans both),
    /// and a unique constraint's `(tenant_id, fields...)`. Only non-partial indexes count: each of
    /// these is built whole (zn-schema's `Index` holds no predicate), and the one partial index the
    /// planner builds, a numbered field's unique `... WHERE column IS NOT NULL` (decisions 7.17
    /// part 4), is not read here, so grouping by that field alone scans. No columns: true, nothing
    /// to range on.
    #[must_use]
    pub fn groups_by_index(&self, columns: &[Ident]) -> bool {
        let wanted: HashSet<&Ident> = columns.iter().collect();
        if wanted.is_empty() {
            return true;
        }
        let leads = |key: &mut dyn Iterator<Item = Option<&Ident>>| {
            let mut seen = HashSet::with_capacity(wanted.len());
            key.take(wanted.len())
                .all(|c| c.is_some_and(|c| wanted.contains(c) && seen.insert(c)))
                && seen.len() == wanted.len()
        };
        self.keys
            .iter()
            .any(|key| leads(&mut key.iter().map(|(c, _)| Some(c))))
            || self.fields.iter().any(|f| {
                (f.index || matches!(f.kind, crate::manifest::FieldKind::Ref { .. }))
                    && leads(&mut std::iter::once(f.column()))
            })
            || self.constraints.iter().any(|c| {
                let crate::manifest::Constraint::Unique { fields, .. } = c else {
                    return false;
                };
                leads(
                    &mut fields
                        .iter()
                        .map(|name| self.field(name).and_then(super::Field::column)),
                )
            })
    }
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
            zone: std::borrow::Cow::Borrowed(crate::compile::UTC),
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

    // ── One branch per rule (section 5 "Indexes for declared paths", *One branch per rule*) ──

    /// `t:order` in `when DESC NULLS LAST, number, id`, read by four roles: `t:seller` and
    /// `t:clerk` through one rule each (`a = $ctx user`, `b = 1`, each a sole rule with its list
    /// index), `t:auditor` through two (`k = 1`, `k = 2`, neither sole, so neither listed), and
    /// `t:viewer` through `x = 1 or b = 1` (inside an `or`, not listed). `t:plain`, ordered by `id`
    /// alone, read by `t:seller` and `t:clerk` through `a = 1` and `b = 1`, each a `(column, id)`.
    /// `t:staged` in `a, when DESC NULLS LAST, id`, read by them through `a = 1` and `b = 1`, each
    /// a sole rule: `a`'s list index is `(a, when DESC, id)`, the order without `a` (#666).
    fn armed() -> Registry {
        let int = json!({"kind": "int"});
        let order = json!([{"field": "when", "desc": true}, {"field": "number"}]);
        let staged = json!([{"field": "a"}, {"field": "when", "desc": true}]);
        let read = |model: &str, role: &str| json!({"model": model, "role": role, "read": true});
        let rule = |name: &str, model: &str, role: &str, filter: Json| {
            json!({"name": name, "model": model, "roles": [role], "filter": filter,
                   "ops": {"read": true}})
        };
        let manifest = json!({
            "format": 1,
            "module": {"name": "t", "version": "0.1.0", "framework": "^0.1", "label": "T",
                       "summary": "S"},
            "roles": [{"id": "t:seller", "label": "S", "help": "H"},
                      {"id": "t:clerk", "label": "C", "help": "H"},
                      {"id": "t:auditor", "label": "A", "help": "H"},
                      {"id": "t:viewer", "label": "V", "help": "H"}],
            "models": [
                {"id": "t:order", "stable_id": 1, "label": "M", "help": "H", "order": order,
                 "fields": [field("a", 1, &int, false), field("b", 2, &int, false),
                            field("k", 3, &int, false), field("x", 4, &int, false),
                            field("when", 5, &json!({"kind": "datetime"}), false),
                            field("number", 6, &json!({"kind": "string", "max": 32}), true)]},
                {"id": "t:plain", "stable_id": 2, "label": "M", "help": "H", "order": [],
                 "fields": [field("a", 1, &int, false), field("b", 2, &int, false)]},
                {"id": "t:staged", "stable_id": 3, "label": "M", "help": "H", "order": staged,
                 "fields": [field("a", 1, &int, false), field("b", 2, &int, false),
                            field("when", 3, &json!({"kind": "datetime"}), false)]}
            ],
            "access": [read("t:order", "t:seller"), read("t:order", "t:clerk"),
                       read("t:order", "t:auditor"), read("t:order", "t:viewer"),
                       read("t:plain", "t:seller"), read("t:plain", "t:clerk"),
                       read("t:staged", "t:seller"), read("t:staged", "t:clerk")],
            "rules": [
                rule("by_seller", "t:order", "t:seller", json!(["a", "=", {"$ctx": "user"}])),
                rule("drafts", "t:order", "t:clerk", json!(["b", "=", 1])),
                rule("first", "t:order", "t:auditor", json!(["k", "=", 1])),
                rule("second", "t:order", "t:auditor", json!(["k", "=", 2])),
                rule("either", "t:order", "t:viewer", json!({"or": [["x", "=", 1], ["b", "=", 1]]})),
                rule("plain_a", "t:plain", "t:seller", json!(["a", "=", 1])),
                rule("plain_b", "t:plain", "t:clerk", json!(["b", "=", 1])),
                rule("staged_a", "t:staged", "t:seller", json!(["a", "=", 1])),
                rule("staged_b", "t:staged", "t:clerk", json!(["b", "=", 1]))
            ]
        });
        let manifests: Vec<Manifest> =
            vec![serde_json::from_value(manifest).unwrap_or_else(|e| panic!("{e}"))];
        Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// The arms of a search of `model` by `roles` in `terms` (its default order when empty), as
    /// the server asks for them: the scope's rows, then the compiled order.
    fn arms_of(reg: &Registry, model: &str, roles: &[&str], terms: &[(&str, bool)]) -> Vec<Cond> {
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
        let Ok(crate::compile::Access::Allow(scope)) = c.scope(
            m.handle(),
            &reg.role_set(roles.iter().copied()),
            crate::registry::Operation::Read,
            None,
        ) else {
            panic!("no access to {model}");
        };
        let order = c.order(&scope, &terms).unwrap_or_else(|e| panic!("{e:?}"));
        m.arms(&scope.rows, &order)
    }

    fn eq(column: &str, value: i64) -> Cond {
        Cond::Cmp {
            col: zn_sql::query::Col {
                alias: Ident::new(ROOT_ALIAS).unwrap_or_else(|e| panic!("{e}")),
                column: Ident::new(column).unwrap_or_else(|e| panic!("{e}")),
            },
            op: CmpOp::Eq,
            value: zn_sql::query::Value::Int(value),
        }
    }

    #[test]
    fn several_sole_rules_are_one_arm_each() {
        let reg = armed();
        // `a = 7` (the user) or `b = 1`, each on its list index in the default order.
        assert_eq!(
            arms_of(&reg, "t:order", &["t:seller", "t:clerk"], &[]),
            [eq("a", 7), eq("b", 1)]
        );
        // A model ordered by `id` alone: each `(column, id)` holds the order.
        assert_eq!(
            arms_of(&reg, "t:plain", &["t:seller", "t:clerk"], &[]),
            [eq("a", 1), eq("b", 1)]
        );
    }

    #[test]
    fn an_arm_no_index_hands_in_order_leaves_the_or_whole() {
        let reg = armed();
        // One role: no `OR`.
        assert_eq!(
            arms_of(&reg, "t:order", &["t:seller"], &[]),
            Vec::<Cond>::new()
        );
        // Two rules of one role: neither is sole, so no list index; with a sole rule beside them,
        // the `k` arms still have none.
        assert_eq!(
            arms_of(&reg, "t:order", &["t:auditor"], &[]),
            Vec::<Cond>::new()
        );
        assert_eq!(
            arms_of(&reg, "t:order", &["t:seller", "t:auditor"], &[]),
            Vec::<Cond>::new()
        );
        // A condition inside a rule's `or` is not listed: `x = 1` has no list index.
        assert_eq!(
            arms_of(&reg, "t:order", &["t:seller", "t:viewer"], &[]),
            Vec::<Cond>::new()
        );
        // An order other than the default: no list index holds it.
        assert_eq!(
            arms_of(
                &reg,
                "t:order",
                &["t:seller", "t:clerk"],
                &[("number", false)]
            ),
            Vec::<Cond>::new()
        );
        assert_eq!(
            arms_of(
                &reg,
                "t:order",
                &["t:seller", "t:clerk"],
                &[("when", false)]
            ),
            Vec::<Cond>::new()
        );
        // `id` descending on the plain model: each `(column, id)` read backward over its range.
        assert_eq!(
            arms_of(&reg, "t:plain", &["t:seller", "t:clerk"], &[("id", true)]),
            [eq("a", 1), eq("b", 1)]
        );
    }

    #[test]
    fn the_first_or_whose_every_condition_is_ordered_gives_the_arms() {
        let reg = armed();
        let m = reg.model("t:order").unwrap_or_else(|| panic!("model"));
        let ctx = ctx();
        let order = Compiler::new(&reg, &ctx)
            .order_with(m.handle(), &[], Reader::Declared("t"))
            .unwrap_or_else(|e| panic!("{e:?}"));
        let unordered = Cond::Or(vec![eq("k", 1), eq("a", 2)]);
        let ordered = Cond::Or(vec![
            Cond::And(vec![eq("x", 3), eq("a", 2)]),
            Cond::Or(vec![eq("b", 1), Cond::And(vec![eq("b", 4), eq("k", 5)])]),
        ]);
        // Through nested `AND`s to the conjuncts, past an `OR` with an unordered arm, then through
        // nested `OR`s to the arms; an arm is ordered by any of its own conjuncts.
        let filter = Cond::And(vec![
            eq("x", 9),
            Cond::And(vec![unordered.clone(), ordered]),
        ]);
        assert_eq!(
            m.arms(&filter, &order),
            [
                Cond::And(vec![eq("x", 3), eq("a", 2)]),
                eq("b", 1),
                Cond::And(vec![eq("b", 4), eq("k", 5)]),
            ]
        );
        assert_eq!(m.arms(&unordered, &order), Vec::<Cond>::new());
        // Not an equality, not on the root, or an empty order: no arm.
        let lt = Cond::Cmp {
            col: zn_sql::query::Col {
                alias: Ident::new(ROOT_ALIAS).unwrap_or_else(|e| panic!("{e}")),
                column: Ident::new("a").unwrap_or_else(|e| panic!("{e}")),
            },
            op: CmpOp::Lt,
            value: zn_sql::query::Value::Int(1),
        };
        assert_eq!(
            m.arms(&Cond::Or(vec![lt, eq("b", 1)]), &order),
            Vec::<Cond>::new()
        );
        let related = Cond::Cmp {
            col: zn_sql::query::Col {
                alias: Ident::new("t1").unwrap_or_else(|e| panic!("{e}")),
                column: Ident::new("a").unwrap_or_else(|e| panic!("{e}")),
            },
            op: CmpOp::Eq,
            value: zn_sql::query::Value::Int(1),
        };
        assert_eq!(
            m.arms(&Cond::Or(vec![related, eq("b", 1)]), &order),
            Vec::<Cond>::new()
        );
        assert_eq!(
            m.arms(&Cond::Or(vec![eq("a", 1), eq("b", 1)]), &[]),
            Vec::<Cond>::new()
        );
        // A filter with no `OR`, or an `OR` of one arm after folding: nothing.
        assert_eq!(m.arms(&eq("a", 1), &order), Vec::<Cond>::new());
        assert_eq!(
            m.arms(&Cond::Or(vec![eq("a", 1)]), &order),
            Vec::<Cond>::new()
        );
    }

    #[test]
    fn an_arm_on_an_order_term_reads_its_list_index() {
        let reg = armed();
        // `a = 1` fixes the order's first term, so `(a, when DESC, id)` hands its rows in the
        // order; `b = 1`'s list index holds the whole order after `b`.
        assert_eq!(
            arms_of(&reg, "t:staged", &["t:seller", "t:clerk"], &[]),
            [eq("a", 1), eq("b", 1)]
        );
        // A caller order with `a` after `when`: `a`'s index still holds it (`a` fixed), but `b`'s
        // holds `a` first, so the `OR` stays whole.
        assert_eq!(
            arms_of(
                &reg,
                "t:staged",
                &["t:seller", "t:clerk"],
                &[("when", true), ("a", false)]
            ),
            Vec::<Cond>::new()
        );
    }

    // ── A grouping's key path (#841) ──

    /// `t:card` in `when DESC NULLS LAST, number`: `owner` a `ref`, `tag` marked `index`, a unique
    /// constraint on `(code, kind)`, a sole rule on `k` (its list index `(k, when DESC, number,
    /// id)`), two rules of one role on `f` (neither sole: the filter path's `(f, id)`), the board
    /// `t:board` grouped by `(lane, x)` (its grouping index `(lane, x, when DESC, number, id)`), a
    /// numbered `ref_code` (whose unique index is partial, `WHERE ref_code IS NOT NULL`), and `s`,
    /// `kind` with no index of their own.
    fn carded() -> Registry {
        let int = json!({"kind": "int"});
        let mut owner = field(
            "owner",
            9,
            &json!({"kind": "ref", "target": "t:card"}),
            false,
        );
        owner["type"]["on_delete"] = json!("set_null");
        let mut tag = field("tag", 10, &int, false);
        tag["index"] = json!(true);
        let mut numbered = field("ref_code", 12, &json!({"kind": "string", "max": 32}), false);
        numbered["sequence"] = json!({"kind": "gapless", "format": "R{n}", "reset": "never",
                                      "scope": [], "date": null, "assign": "create", "start": 1});
        let rule = |name: &str, role: &str, filter: Json| {
            json!({"name": name, "model": "t:card", "roles": [role], "filter": filter,
                   "ops": {"read": true}})
        };
        let manifest = json!({
            "format": 1,
            "module": {"name": "t", "version": "0.1.0", "framework": "^0.1", "label": "T",
                       "summary": "S"},
            "roles": [{"id": "t:user", "label": "U", "help": "H"},
                      {"id": "t:auditor", "label": "A", "help": "H"}],
            "models": [{"id": "t:card", "stable_id": 1, "label": "M", "help": "H",
                "order": [{"field": "when", "desc": true}, {"field": "number"}],
                "fields": [field("k", 1, &int, false), field("x", 2, &int, false),
                           field("kind", 3, &int, false), field("code", 4, &int, false),
                           field("lane", 5, &int, false),
                           field("when", 6, &json!({"kind": "datetime"}), false),
                           field("number", 7, &json!({"kind": "string", "max": 32}), true),
                           field("s", 8, &json!({"kind": "string"}), false), owner, tag,
                           field("f", 11, &int, false), numbered],
                "constraints": [{"kind": "unique", "name": "code_kind", "fields": ["code", "kind"],
                                 "message": "M"}]}],
            "rules": [rule("by_k", "t:user", json!(["k", "=", 1])),
                      rule("first_f", "t:auditor", json!(["f", "=", 1])),
                      rule("second_f", "t:auditor", json!(["f", "=", 2]))],
            "views": [{"id": "t:board", "kind": "board", "model": "t:card",
                       "group_by": ["lane", "x"]}]
        });
        let manifests: Vec<Manifest> =
            vec![serde_json::from_value(manifest).unwrap_or_else(|e| panic!("{e}"))];
        Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// Whether `t:card` grouped by `names` (fields, or system columns) has an index path.
    fn grouped_by(names: &[&str]) -> bool {
        let reg = carded();
        let m = reg.model("t:card").unwrap_or_else(|| panic!("model"));
        let columns: Vec<Ident> = names
            .iter()
            .map(|n| {
                m.field(n)
                    .and_then(super::super::Field::column)
                    .cloned()
                    .or_else(|| Ident::new(n).ok())
                    .unwrap_or_else(|| panic!("{n}"))
            })
            .collect();
        m.groups_by_index(&columns)
    }

    #[test]
    fn the_default_orders_index_leads_with_its_terms() {
        assert!(grouped_by(&["when"]));
        assert!(grouped_by(&["when", "number"]) && grouped_by(&["number", "when"]));
        // `number` sits behind `when`: no range of its own.
        assert!(!grouped_by(&["number"]));
    }

    #[test]
    fn a_filter_paths_index_leads_with_its_column() {
        assert!(grouped_by(&["f"]));
        assert!(grouped_by(&["f", "id"]));
    }

    #[test]
    fn a_sole_rules_list_index_leads_with_its_column_then_the_order() {
        assert!(grouped_by(&["k"]));
        assert!(grouped_by(&["k", "when"]) && grouped_by(&["when", "k"]));
        assert!(!grouped_by(&["k", "number"]));
    }

    #[test]
    fn a_views_grouping_index_leads_with_its_terms() {
        assert!(grouped_by(&["lane"]));
        assert!(grouped_by(&["lane", "x"]) && grouped_by(&["x", "lane"]));
        // The lane term alone sits behind the column term.
        assert!(!grouped_by(&["x"]));
    }

    #[test]
    fn the_primary_key_leads_with_id() {
        assert!(grouped_by(&["id"]));
    }

    #[test]
    fn a_refs_and_an_index_fields_own_index_lead_with_their_column() {
        assert!(grouped_by(&["owner"]));
        assert!(grouped_by(&["tag"]));
        // Each is one column wide: a pair of them is no range.
        assert!(!grouped_by(&["owner", "tag"]));
    }

    #[test]
    fn a_unique_constraint_leads_with_its_fields_in_either_order() {
        assert!(grouped_by(&["code", "kind"]) && grouped_by(&["kind", "code"]));
        assert!(grouped_by(&["code"]));
        assert!(!grouped_by(&["kind"]));
        assert!(!grouped_by(&["code", "x"]));
    }

    #[test]
    fn a_column_no_whole_index_leads_with_scans() {
        // No index at all, an unbounded string, and a numbered field whose only index is partial
        // (only non-partial indexes count).
        for unled in [&["kind"][..], &["s"], &["ref_code"]] {
            assert!(!grouped_by(unled), "{unled:?}");
        }
        // A term twice is the set of one; no grouping has nothing to range on.
        assert!(!grouped_by(&["s", "s"]));
        assert!(grouped_by(&["k", "k"]));
        assert!(grouped_by(&[]));
    }
}
