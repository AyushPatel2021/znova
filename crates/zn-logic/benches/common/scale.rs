//! A registry of `n` models of 30 fields each, for the registry-scale benches and tests of the
//! plan (#929): included by `benches/*.rs` and by `src/plan/tests.rs` (`#[path]`), so bench and
//! test never drift. Cargo does not take `benches/common/` for a bench.
//!
//! Module `scale`, models `s0000`..`s{n-1}`: decimals `f0`..`f24`, `hub` (a reference to `s0000`,
//! which every model watches), `prev` (a reference to the model before; `s0000` has a decimal `f25`
//! instead) and three stored computes, each its own function: `a` over `f0, f1`, `b` over
//! `a, hub.f0`, `c` over `prev.b, f2` (`f2, f25` on `s0000`). Plus `node`, whose `total` reads
//! its own children's `total` (a group its own write reaches again).

#![allow(dead_code, reason = "each bench and the test use a subset")]

use serde_json::{Value, json};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_engine::registry::{ModelRef, Registry};

/// The model id of the `i`-th scale model.
#[must_use]
pub fn id(i: usize) -> String {
    format!("scale:s{i:04}")
}

fn decimal(name: &str, stable_id: usize) -> Value {
    json!({
        "name": name, "stable_id": stable_id, "label": name, "help": "A number",
        "type": { "kind": "decimal", "precision": 12, "scale": 2 },
    })
}

fn reference(name: &str, stable_id: usize, target: &str) -> Value {
    json!({
        "name": name, "stable_id": stable_id, "label": name, "help": "A reference",
        "type": { "kind": "ref", "target": target },
    })
}

fn compute(model: &str, name: &str, stable_id: usize, depends: &[&str]) -> Value {
    json!({
        "name": name, "stable_id": stable_id, "label": name, "help": "A stored compute",
        "type": { "kind": "decimal", "precision": 16, "scale": 2 }, "readonly": true,
        "compute": {
            "function": format!("scale${model}$compute${name}"), "depends": depends, "store": true,
        },
    })
}

fn scale_model(i: usize) -> Value {
    let name = format!("s{i:04}");
    let mut fields: Vec<Value> = (0..25).map(|f| decimal(&format!("f{f}"), f + 1)).collect();
    fields.push(reference("hub", 26, &id(0)));
    if i == 0 {
        fields.push(decimal("f25", 27));
    } else {
        fields.push(reference("prev", 27, &id(i - 1)));
    }
    fields.push(compute(&name, "a", 28, &["f0", "f1"]));
    fields.push(compute(&name, "b", 29, &["a", "hub.f0"]));
    let c: &[&str] = if i == 0 {
        &["f2", "f25"]
    } else {
        &["prev.b", "f2"]
    };
    fields.push(compute(&name, "c", 30, c));
    json!({
        "id": id(i), "stable_id": i + 1, "label": name, "help": "A scale model",
        "fields": fields,
    })
}

fn node(stable_id: usize) -> Value {
    json!({
        "id": "scale:node", "stable_id": stable_id, "label": "Node", "help": "A tree node",
        "fields": [
            decimal("f0", 1),
            reference("parent", 2, "scale:node"),
            {
                "name": "kids", "stable_id": 3, "label": "Kids", "help": "The child nodes",
                "type": { "kind": "children", "target": "scale:node", "inverse": "parent" },
            },
            compute("node", "total", 4, &["kids.total", "f0"]),
        ],
    })
}

/// The scale module's manifest with `n` scale models (at least one).
#[must_use]
pub fn manifest(n: usize) -> Value {
    let mut models: Vec<Value> = (0..n.max(1)).map(scale_model).collect();
    models.push(node(n.max(1) + 1));
    let mut exports: Vec<String> = (0..n.max(1))
        .flat_map(|i| ["a", "b", "c"].map(|f| format!("scale$s{i:04}$compute${f}")))
        .collect();
    exports.push("scale$node$compute$total".to_owned());
    exports.sort();
    json!({
        "format": 1,
        "module": {
            "name": "scale", "version": "0.1.0", "framework": "^0.1", "label": "Scale",
            "summary": "Many models for the registry-scale benches",
        },
        "models": models,
        "logic": {
            "file": "dist/logic.js",
            "sha256": "5f2b8c0e6a1d4f3b9e7c2a8d0b6f4e1c3a5d7b9f2e4c6a8b0d1f3e5a7c9b2d4f",
            "exports": exports,
            "files": [{ "path": "logic/scale.ts", "line": 1 }],
        },
    })
}

/// The registry of [`manifest`]`(n)`.
///
/// # Errors
/// The manifest does not parse or load (a bug of this generator).
pub fn registry(n: usize) -> Result<Registry, String> {
    let manifest: Manifest = serde_json::from_value(manifest(n)).map_err(|e| e.to_string())?;
    Registry::load(&[manifest], &Catalog::default()).map_err(|e| format!("{e:?}"))
}

/// The probes of the scale benches, as `(model, compute group)`: `c` of the last scale model
/// (reaches `b` and `a` of the model before it at any `n`), `b` of `s0000` (the hub) and `node`'s
/// `total`. Groups are `a` 0, `b` 1, `c` 2 (declaration order, each after what it reads).
#[must_use]
pub fn probes(registry: &Registry, n: usize) -> Vec<(ModelRef, usize)> {
    let at = |m: &str| registry.model(m).map(zn_engine::registry::Model::handle);
    [
        (at(&id(n.max(1) - 1)), 2),
        (at(&id(0)), 1),
        (at("scale:node"), 0),
    ]
    .into_iter()
    .filter_map(|(m, g)| m.map(|m| (m, g)))
    .collect()
}
