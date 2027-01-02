use serde_json::json;

use super::{
    Policy, Scope, directive_form, directive_key, escape, holds_key, hyphenate, is_blank,
    is_markup_key, is_on_key, is_reference, shown, static_form,
};
use crate::check::code;
use crate::manifest::{Directive, Element, Node, view_policy};
use crate::view_components::{Components, PropKind};

fn element(value: &serde_json::Value) -> Element {
    match serde_json::from_value::<Vec<Node>>(json!([value])) {
        Ok(mut nodes) => match nodes.pop() {
            Some(Node::Element(e)) => e,
            other => panic!("not an element: {other:?}"),
        },
        Err(e) => panic!("nodes: {e}"),
    }
}

fn directive(value: &serde_json::Value) -> Directive {
    serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("directive: {e}"))
}

fn problems(value: &serde_json::Value, scope: Scope) -> Vec<(&'static str, String)> {
    let rules = view_policy().unwrap_or_else(|e| panic!("the policy reads: {e}"));
    let policy = Policy {
        rules,
        components: Components::framework_once(),
        bound: code::VIEW,
    };
    policy
        .element(&element(value), scope)
        .into_iter()
        .map(|p| (p.code, p.at))
        .collect()
}

#[test]
fn names_as_vue_normalises_them() {
    assert_eq!(hyphenate("modelValue"), "model-value");
    assert_eq!(hyphenate("ariaLabel"), "aria-label");
    assert_eq!(hyphenate("Label"), "label");
    assert_eq!(hyphenate("a_B"), "a_-b");
    assert_eq!(hyphenate("already-kebab"), "already-kebab");
    assert_eq!(escape("a/b~c"), "a~1b~0c");
    let key = |v: serde_json::Value| directive_key(&directive(&v));
    assert_eq!(
        key(json!({"name": "bind", "argument": "helpText", "line": 1})),
        "help-text"
    );
    assert_eq!(
        key(json!({"name": "on", "argument": "click", "line": 1})),
        "@click"
    );
    assert_eq!(key(json!({"name": "model", "line": 1})), "model-value");
    assert_eq!(
        key(json!({"name": "model", "argument": "open", "line": 1})),
        "open"
    );
    assert_eq!(
        key(json!({"name": "if", "expression": "a", "line": 1})),
        "v-if"
    );
    let d = directive(
        &json!({"name": "on", "argument": "click", "modifiers": ["stop", "prevent"], "line": 1}),
    );
    assert_eq!(shown(&d), "v-on:click.stop.prevent");
}

#[test]
fn rule_3_forms() {
    for name in [
        ":label",
        "@click",
        "#footer",
        ".prop",
        "^attr",
        "v-if",
        "style",
        "STYLE",
        "onclick",
        "onClick",
        "innerHTML",
        "outer-html",
    ] {
        assert!(static_form(name).is_some(), "{name}");
    }
    for name in ["on", "on-", "online", "label", "class"] {
        assert_eq!(static_form(name).is_some(), name == "online", "{name}");
    }
    assert!(is_on_key("onx") && !is_on_key("on") && !is_on_key("on1"));
    assert!(is_markup_key("inner-HTML") && !is_markup_key("inner"));
    let form = |v: serde_json::Value| {
        let d = directive(&v);
        directive_form(&d, &shown(&d)).is_some()
    };
    assert!(form(json!({"name": "html", "expression": "x", "line": 1})));
    assert!(form(json!({"name": "pre", "line": 1})));
    assert!(form(json!({"name": "bind", "expression": "x", "line": 1})));
    assert!(form(
        json!({"name": "bind", "argument": "innerHtml", "expression": "x", "line": 1})
    ));
    assert!(form(
        json!({"name": "bind", "argument": "onLoad", "expression": "x", "line": 1})
    ));
    assert!(!form(
        json!({"name": "bind", "argument": "label", "expression": "x", "line": 1})
    ));
    assert!(!form(json!({"name": "show", "expression": "x", "line": 1})));
    assert!(is_blank(" \t\n\r\u{c}") && !is_blank("\u{a0}"));
}

#[test]
fn reference_kinds_and_held_keys() {
    for (kind, judged) in [
        (PropKind::Field, true),
        (PropKind::Widget, true),
        (PropKind::Action, true),
        (PropKind::Roles, true),
        (PropKind::View, true),
        (PropKind::Target, true),
        (PropKind::Text, false),
        (PropKind::Flag, false),
        (PropKind::Url, false),
    ] {
        assert_eq!(is_reference(kind), judged, "{kind:?}");
    }
    let e = element(
        &json!({"tag": "field", "line": 1, "attributes": {"helpText": "x"},
        "directives": [{"name": "bind", "argument": "name", "expression": "n", "line": 1}]}),
    );
    assert!(holds_key(&e, "help-text") && holds_key(&e, "name") && !holds_key(&e, "label"));
}

#[test]
fn an_element_against_the_policy_in_each_scope() {
    // A clean element, then each problem at its own pointer.
    assert_eq!(
        problems(
            &json!({"tag": "field", "line": 1, "attributes": {"name": "x"}}),
            Scope::Element
        ),
        []
    );
    assert_eq!(
        problems(&json!({"tag": "field", "line": 1}), Scope::Element),
        [(code::VIEW_COMPONENT, String::new())]
    );
    // A set's keys: no required prop, and the id is judged elsewhere.
    assert_eq!(
        problems(
            &json!({"tag": "field", "line": 1, "attributes": {"id": "Bad"}}),
            Scope::Keys
        ),
        []
    );
    assert_eq!(
        problems(
            &json!({"tag": "field", "line": 1, "attributes": {"id": "Bad", "name": "x"}}),
            Scope::Element
        ),
        [(code::VIEW_ID, "/attributes/id".to_owned())]
    );
    assert_eq!(
        problems(
            &json!({"tag": "div", "line": 1, "attributes": {"title": "a", "data-x": "b"},
            "directives": [{"name": "bind", "argument": "title", "expression": "t", "line": 1}]}),
            Scope::Element
        ),
        [(code::VIEW_POLICY, "/directives/0".to_owned())]
    );
    let many: serde_json::Map<String, serde_json::Value> = (0..=64)
        .map(|i| (format!("data-k{i}"), json!("v")))
        .collect();
    assert_eq!(
        problems(
            &json!({"tag": "div", "line": 1, "attributes": many}),
            Scope::Element
        ),
        [(code::VIEW, String::new())]
    );
    assert_eq!(
        problems(
            &json!({"tag": "a", "line": 1, "attributes": {"href": "javascript:x"}}),
            Scope::Element
        ),
        [(code::VIEW_POLICY, "/attributes/href".to_owned())]
    );
    assert_eq!(
        problems(&json!({"tag": "unknown-thing", "line": 1}), Scope::Element),
        [(code::VIEW_COMPONENT, String::new())]
    );
}
