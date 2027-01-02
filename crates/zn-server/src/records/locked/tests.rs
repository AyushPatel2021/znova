//! Which records a write's lock judges, which updates can change what the lock reads, and the
//! answer's words.

use std::collections::BTreeSet;

use serde_json::{Value as Json, json};
use zn_engine::compile::{Compiler, Ctx, Date};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_engine::registry::{Model, Registry};
use zn_logic::Plan;
use zn_sql::Ident;
use zn_sql::query::{CmpOp, Col, Cond, Value};

use super::{Locks, locked, sets_off};

/// The demo registry with `filter` as the `immutable_when` of model `model`, and two stored computes on
/// notes: `size` of the note's own text, and `spread` of the sizes of every note of the note's item.
fn locking(model: &str, filter: &Json) -> Registry {
    let text = include_str!("../../../tests/fixtures/demo.json");
    let mut manifests: Json =
        serde_json::from_str(text).unwrap_or_else(|e| panic!("the demo fixture must parse: {e}"));
    let target = manifests[0]["models"]
        .as_array_mut()
        .and_then(|models| models.iter_mut().find(|m| m["id"] == model))
        .unwrap_or_else(|| panic!("{model}"));
    target["capabilities"]["immutable_when"] = filter.clone();
    manifests[0]["models"]
        .as_array_mut()
        .and_then(|models| models.iter_mut().find(|m| m["id"] == "demo:note"))
        .and_then(|note| note["fields"].as_array_mut())
        .unwrap_or_else(|| panic!("the fields of demo:note"))
        .extend([
            json!({
                "name": "size", "stable_id": 89, "label": "Size", "help": "A stored compute",
                "type": { "kind": "int" },
                "compute": { "function": "score", "depends": ["text"], "store": true },
            }),
            json!({
                "name": "spread", "stable_id": 90, "label": "Spread", "help": "A stored compute",
                "type": { "kind": "int" },
                "compute": { "function": "total", "depends": ["item.notes.size"], "store": true },
            }),
        ]);
    let manifests: Vec<Manifest> = serde_json::from_value(manifests)
        .unwrap_or_else(|e| panic!("the patched fixture must parse: {e}"));
    crate::load_registry(&manifests, &Catalog::default(), false)
        .unwrap_or_else(|e| panic!("the patched fixture must load: {e}"))
}

fn model<'r>(registry: &'r Registry, id: &str) -> &'r Model {
    registry.model(id).unwrap_or_else(|| panic!("{id}"))
}

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|n| (*n).to_owned()).collect()
}

/// The compiled condition of `id`, as [`super::Writer::lock_condition`] compiles it.
fn condition(registry: &Registry, id: &str) -> Cond {
    let m = model(registry, id);
    let filter = m
        .capabilities
        .immutable_when
        .as_ref()
        .unwrap_or_else(|| panic!("{id} declares no condition"));
    let today = Date::new(2026, 1, 1).unwrap_or_else(|| panic!("a date"));
    Compiler::new(registry, &Ctx::role_run(1, today))
        .denying_filter(m.handle(), filter, &m.origin.module)
        .unwrap_or_else(|e| panic!("{e:?}"))
}

/// Whether a write of `fields` of `written` can change what the lock `filter` of `id` reads.
fn changes(id: &str, filter: &Json, written: &str, fields: &[&str]) -> bool {
    let registry = locking(id, filter);
    let rule = condition(&registry, id);
    let m = model(&registry, written);
    sets_off(
        &Plan::new(&registry),
        &rule,
        (m.handle(), &m.table),
        &names(fields),
    )
}

#[test]
fn a_record_the_write_wrote_is_no_longer_judged() {
    let registry = locking("demo:item", &json!(["state", "=", "locked"]));
    let item = model(&registry, "demo:item");
    let note = model(&registry, "demo:note");
    let mut locks = Locks::default();
    assert_eq!(
        locks.split(item.handle(), &[3, 1, 2]),
        (vec![3, 1, 2], vec![])
    );
    locks.wrote(item, &[1]);
    locks.wrote(item, &[3, 1]);
    assert_eq!(
        locks.split(item.handle(), &[3, 1, 2]),
        (vec![2], vec![3, 1])
    );
    // A model without a condition is not remembered: a set over it grows by nothing.
    locks.wrote(note, &[2]);
    assert_eq!(locks.split(note.handle(), &[2]), (vec![2], vec![]));
    assert_eq!(locks.own.len(), 2);
}

/// An item's stored `total` is computed from its own `group` and `weight`, and is due too when that group
/// is deleted: a write of either changes that item alone. A note's `spread` is computed from the sizes of
/// all notes of its item, each from that note's own text.
#[test]
fn updates_change_another_records_lock_only_through_a_relation_of_its_compute() {
    let total = json!(["total", ">", 10]);
    assert!(!changes("demo:item", &total, "demo:item", &["weight"]));
    assert!(!changes("demo:item", &total, "demo:item", &["group"]));
    let size = json!(["size", ">", 10]);
    assert!(!changes("demo:note", &size, "demo:note", &["text"]));
    // Through the note's own `size`, or as a note that left one item for another.
    let spread = json!(["spread", ">", 10]);
    assert!(changes("demo:note", &spread, "demo:note", &["text"]));
    assert!(changes("demo:note", &spread, "demo:note", &["item"]));
    assert!(!changes("demo:note", &spread, "demo:item", &["title"]));
    // A plain column of the record is judged on its row, which the record's own write is past.
    let state = json!(["state", "=", "locked"]);
    assert!(!changes(
        "demo:item",
        &state,
        "demo:item",
        &["state", "weight"]
    ));
}

#[test]
fn a_lock_reading_a_related_records_compute_changes_with_its_inputs() {
    let related = json!(["item.total", ">", 10]);
    assert!(changes("demo:note", &related, "demo:item", &["weight"]));
    assert!(!changes("demo:note", &related, "demo:item", &["title"]));
    assert!(!changes("demo:note", &related, "demo:note", &["text"]));
}

#[test]
fn a_column_nothing_places_counts_as_changed() {
    let registry = crate::records::demo();
    let item = model(&registry, "demo:item");
    let ident = |s: &str| Ident::new(s).unwrap_or_else(|e| panic!("{s}: {e}"));
    let rule = Cond::Cmp {
        col: Col {
            alias: ident("elsewhere"),
            column: ident("total"),
        },
        op: CmpOp::Eq,
        value: Value::Int(1),
    };
    let plan = Plan::new(&registry);
    assert!(sets_off(
        &plan,
        &rule,
        (item.handle(), &item.table),
        &names(&["title"])
    ));
}

#[test]
fn the_answer_names_the_record_and_nothing_else() {
    let e = locked(12);
    assert_eq!(
        (e.status.as_u16(), e.code, e.message.as_str()),
        (
            409,
            "ZN-H449",
            "record 12 is locked and can no longer change"
        )
    );
    assert!(e.pointer.is_none() && e.extra.is_none() && e.retry_after.is_none());
    assert_eq!(
        e.fix.as_deref(),
        Some("leave the record as it is and record the correction in another one")
    );
}
