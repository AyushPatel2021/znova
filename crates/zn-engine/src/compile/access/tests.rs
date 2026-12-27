//! `follow` paths the registry never loads (`zn check` refuses them, `ZN-E231`) but access must still
//! fail closed on: a `follow` that does not resolve to a parent, and a chain past [`MAX_FOLLOW`] hops.

use serde_json::{Value as Json, json};
use zn_sql::query::Cond;

use crate::compile::{Access, Compiler, Ctx, Date, MAX_FOLLOW};
use crate::manifest::Manifest;
use crate::physical::Catalog;
use crate::registry::{Operation, Registry};

const FIXTURES: [&str; 4] = [
    include_str!("../../../tests/fixtures/contacts.json"),
    include_str!("../../../tests/fixtures/sales.json"),
    include_str!("../../../tests/fixtures/invoicing.json"),
    include_str!("../../../tests/fixtures/sales_invoicing.json"),
];
const SALES: usize = 1;
const LINE: usize = 2;

fn fixtures() -> Vec<Json> {
    FIXTURES
        .iter()
        .map(|f| serde_json::from_str(f).unwrap_or_else(|e| panic!("{e}")))
        .collect()
}

/// The registry `zn check` builds, whatever it finds (the findings are what the other tests check).
fn registry(m: Vec<Json>) -> Registry {
    let manifests: Vec<Manifest> = m
        .into_iter()
        .map(|j| serde_json::from_value(j).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    crate::check::run(&manifests, &Catalog::default()).0
}

/// The rows `sales:user` may read on `model`.
fn read_rows(reg: &Registry, model: &str) -> Cond {
    let ctx = Date::new(2024, 1, 31)
        .and_then(|today| Ctx::for_user(1, 7, 3, vec![3, 4], today, "Europe/Brussels".to_owned()))
        .unwrap_or_else(|| panic!("a valid ctx"));
    let handle = reg
        .model(model)
        .unwrap_or_else(|| panic!("no {model}"))
        .handle();
    let roles = reg.role_set(["sales:user"]);
    match Compiler::new(reg, &ctx).scope(handle, &roles, Operation::Read, None) {
        Ok(Access::Allow(scope)) => scope.rows,
        Ok(Access::Deny) => panic!("{model} denied"),
        Err(e) => panic!("{e:?}"),
    }
}

#[test]
fn a_follow_that_names_no_parent_reaches_no_row() {
    for field in ["product", "nope"] {
        let mut m = fixtures();
        m[SALES]["models"][LINE]["follow"] = json!(field);
        assert_eq!(
            read_rows(&registry(m), "sales:order_line"),
            Cond::False,
            "follow {field}"
        );
    }
}

/// `n` models `sales:chain_0` -> `sales:chain_1` -> ..., each following the next, readable by
/// `sales:user`.
fn chain(n: usize) -> Vec<Json> {
    let mut m = fixtures();
    for i in 0..n {
        let mut fields = vec![
            json!({"name": "name", "stable_id": 1, "label": "Name", "help": "The name", "type": {"kind": "string"}, "pii": false}),
        ];
        let mut model = json!({"id": format!("sales:chain_{i}"), "stable_id": 100 + i, "label": "Chain", "help": "A link", "display": "name"});
        if i + 1 < n {
            fields.push(json!({"name": "next", "stable_id": 2, "label": "Next", "help": "The next link",
                               "type": {"kind": "ref", "target": format!("sales:chain_{}", i + 1), "on_delete": "cascade"}, "required": true}));
            model["follow"] = json!("next");
        }
        model["fields"] = Json::Array(fields);
        if let Some(models) = m[SALES]["models"].as_array_mut() {
            models.push(model);
        }
        if let Some(access) = m[SALES]["access"].as_array_mut() {
            access.push(
                json!({"model": format!("sales:chain_{i}"), "role": "sales:user", "read": true}),
            );
        }
    }
    m
}

/// How many `EXISTS` nest in `rows`, and the innermost filter.
fn depth(rows: &Cond) -> (usize, &Cond) {
    match rows {
        Cond::Exists(e) => {
            let (n, inner) = depth(&e.filter);
            (n + 1, inner)
        }
        other => (0, other),
    }
}

#[test]
fn a_follow_chain_stops_at_the_hop_cap() {
    // MAX_FOLLOW hops: every parent is checked, the last one has no rules.
    let reg = registry(chain(MAX_FOLLOW + 1));
    let rows = read_rows(&reg, "sales:chain_0");
    assert_eq!(depth(&rows), (MAX_FOLLOW, &Cond::True));
    // One hop more is refused by zn check; were it loaded, its rows would be none, not unchecked.
    let reg = registry(chain(MAX_FOLLOW + 2));
    assert_eq!(read_rows(&reg, "sales:chain_0"), Cond::False);
}
