//! A registry load of a module set with written views and view patches (docs/decisions.md 4.4,
//! rule 20): one module with 64 form views of 500 nodes each (50 groups of 9 fields), and 16
//! patching modules of 32 ops each (8 patches of 4 ops: an add, two sets and a move), every view
//! patched by two modules. Each iteration runs the whole load: every check, the tree and patch
//! checks and the merge of every view.
//!
//! `views_merge <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations.

use std::hint::black_box;

use serde_json::{Value, json};
use zn_engine::manifest::{Manifest, view_policy};
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;
use zn_engine::view_components::Components;
use zn_engine::view_options::view_options;

const VIEWS: usize = 64;
const GROUPS: usize = 50;
const FIELDS_PER_GROUP: usize = 9;
const FIELDS: usize = 10;
const MODULES: usize = 16;
const PATCHES_PER_MODULE: usize = 8;

fn base() -> Value {
    let fields: Vec<Value> = (0..FIELDS)
        .map(|f| {
            json!({"name": format!("f{f}"), "stable_id": f + 1, "label": format!("F{f}"),
                "help": "A field", "type": {"kind": "string"}, "pii": false})
        })
        .collect();
    let views: Vec<Value> = (0..VIEWS)
        .map(|v| {
            let groups: Vec<Value> = (0..GROUPS)
                .map(|g| {
                    let children: Vec<Value> = (0..FIELDS_PER_GROUP)
                        .map(|c| {
                            json!({"tag": "field", "line": 3 + g * 10 + c,
                                "attributes": {"name": format!("f{}", c % FIELDS)}})
                        })
                        .collect();
                    json!({"tag": "group", "line": 2 + g * 10,
                        "attributes": {"id": format!("g{g}"), "label": format!("Group {g}")},
                        "children": children})
                })
                .collect();
            json!({"id": format!("shop:view_{v:02}"), "kind": "form", "model": "shop:item",
                "template": groups})
        })
        .collect();
    json!({"format": 1,
        "module": {"name": "shop", "version": "0.1.0", "framework": "^0.1", "label": "Shop",
            "summary": "Items to sell", "depends": []},
        "models": [{"id": "shop:item", "stable_id": 1, "label": "Item", "help": "An item",
            "display": "f0", "fields": fields}],
        "roles": [{"id": "shop:user", "label": "Seller", "help": "Sells the items"}],
        "access": [{"model": "shop:item", "role": "shop:user", "read": true}],
        "views": views})
}

/// Module `m`: patches views `4m .. 4m + 8` (mod 64), each with an add, two sets and a move on the
/// groups `3m`, `3m + 1` and `3m + 2`, which no other module touches.
fn patcher(m: usize) -> Value {
    let name = format!("patch_{m:02}");
    let (a, b, c) = (3 * m, 3 * m + 1, 3 * m + 2);
    let patches: Vec<Value> = (0..PATCHES_PER_MODULE)
        .map(|i| (m * 4 + i) % VIEWS)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|v| {
            json!({"id": format!("{name}:view_{v:02}_{name}"), "view": format!("shop:view_{v:02}"),
                "line": 2, "ops": [
                {"op": "add", "target": format!("g{a}"), "place": "end", "line": 3, "content": [
                    {"tag": "field", "line": 4, "attributes": {"id": format!("x{m}"), "name": format!("n{m}")}}]},
                {"op": "set", "target": format!("g{b}"), "attributes": {"label": format!("Set by {m}")}, "line": 6},
                {"op": "set", "target": format!("g{a}"), "attributes": {"label": format!("Also {m}")}, "line": 7},
                {"op": "move", "target": format!("g{c}"), "to": format!("g{a}"), "place": "above", "line": 8}]})
        })
        .collect();
    json!({"format": 1,
        "module": {"name": name, "version": "0.1.0", "framework": "^0.1", "label": name,
            "summary": "Patches the shop views", "depends": ["shop"]},
        "extensions": [{"target": "shop:item", "fields": [
            {"name": format!("n{m}"), "stable_id": 1, "label": "Note", "help": "A note",
                "type": {"kind": "string"}, "pii": false}]}],
        "view_patches": patches})
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let mut manifests: Vec<Manifest> = vec![serde_json::from_value(base())?];
    for m in 0..MODULES {
        manifests.push(serde_json::from_value(patcher(m))?);
    }
    let catalog = Catalog::default();
    // The process-wide parts a load reads once (the framework's components, the view policy, the
    // view options) are read here, in a run of 0 iterations too, so each iteration costs the same
    // whatever their count.
    black_box(Components::framework_once());
    black_box(view_policy().map_err(|why| format!("the view policy does not read: {why}"))?);
    black_box(view_options().map_err(|why| format!("the view options do not read: {why}"))?);
    // Every iteration must load clean: a refusal would measure an early return, so it ends the run.
    // No load outside the loop, so a run of 0 iterations costs only the manifests and the parts above.
    for _ in 0..n {
        let registry = Registry::load(black_box(&manifests), &catalog)
            .map_err(|f| format!("the bench set does not load: {f:?}"))?;
        if !registry.warnings().is_empty() {
            return Err(format!(
                "the bench set loads with warnings: {:?}",
                registry.warnings()
            )
            .into());
        }
        black_box(registry);
    }
    Ok(())
}
