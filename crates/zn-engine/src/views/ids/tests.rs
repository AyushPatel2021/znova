use serde_json::json;

use super::{ElementId, IdKind, added_id, file_ids, naming_value};
use crate::manifest::{Element, Node};
use crate::view_components::Components;

fn nodes(value: serde_json::Value) -> Vec<Node> {
    serde_json::from_value(value).unwrap_or_else(|e| panic!("nodes: {e}"))
}

fn element(value: &serde_json::Value) -> Element {
    match nodes(json!([value])).pop() {
        Some(Node::Element(e)) => e,
        other => panic!("not an element: {other:?}"),
    }
}

fn ids(value: serde_json::Value) -> Vec<(String, IdKind)> {
    file_ids(&nodes(value), &Components::framework())
        .into_iter()
        .map(|ElementId { id, kind }| (id, kind))
        .collect()
}

#[test]
fn explicit_named_repeated_and_positional_ids_in_document_order() {
    let got = ids(json!([
        {"tag": "group", "line": 3, "attributes": {"id": "main"}, "children": [
            {"tag": "field", "line": 4, "attributes": {"name": "customer"}},
            {"tag": "field", "line": 5, "attributes": {"name": "total"}},
            {"tag": "div", "line": 6, "children": [{"text": "x", "line": 6}]},
            {"tag": "field", "line": 7, "attributes": {"name": "total"}}
        ]},
        {"tag": "div", "line": 8},
        {"tag": "div", "line": 9, "attributes": {"id": "box"}},
        {"tag": "part", "line": 10, "attributes": {"view": "mail:timeline"}},
        {"tag": "group", "line": 11}
    ]));
    let want = [
        ("main", IdKind::Explicit),
        ("customer", IdKind::Named),
        ("total@1", IdKind::Repeated),
        ("div@1", IdKind::Positional),
        ("total@2", IdKind::Repeated),
        ("div@2", IdKind::Positional),
        ("box", IdKind::Explicit),
        ("timeline", IdKind::Named),
        ("group@1", IdKind::Positional),
    ];
    let want: Vec<(String, IdKind)> = want.iter().map(|&(i, k)| (i.to_owned(), k)).collect();
    assert_eq!(got, want);
}

#[test]
fn an_explicit_id_wins_over_a_naming_value_and_an_empty_value_names_nothing() {
    let got = ids(json!([
        {"tag": "field", "line": 3, "attributes": {"id": "who", "name": "customer"}},
        {"tag": "field", "line": 4, "attributes": {"name": ""}},
        {"tag": "part", "line": 5, "attributes": {"view": "timeline"}}
    ]));
    assert_eq!(
        got,
        vec![
            ("who".to_owned(), IdKind::Explicit),
            ("field@1".to_owned(), IdKind::Positional),
            ("timeline".to_owned(), IdKind::Named),
        ]
    );
}

#[test]
fn an_added_element_has_its_explicit_id_or_its_naming_value_or_none() {
    let c = Components::framework();
    let explicit = element(&json!({"tag": "div", "line": 3, "attributes": {"id": "box"}}));
    assert_eq!(
        added_id(&explicit, &c),
        Some(ElementId {
            id: "box".to_owned(),
            kind: IdKind::Explicit
        })
    );
    let named = element(&json!({"tag": "field", "line": 3, "attributes": {"name": "total"}}));
    assert_eq!(
        added_id(&named, &c).map(|i| (i.id, i.kind)),
        Some(("total".to_owned(), IdKind::Named))
    );
    let none = element(&json!({"tag": "div", "line": 3}));
    assert_eq!(added_id(&none, &c), None);
    assert_eq!(naming_value(&none, &c), None);
    let unnamed_field = element(&json!({"tag": "field", "line": 3}));
    assert_eq!(naming_value(&unnamed_field, &c), None);
}

#[test]
fn fragile_kinds_are_the_repeated_and_the_positional() {
    assert!(IdKind::Repeated.is_fragile());
    assert!(IdKind::Positional.is_fragile());
    assert!(!IdKind::Explicit.is_fragile());
    assert!(!IdKind::Named.is_fragile());
}
