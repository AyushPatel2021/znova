//! Each view file's tree on its own (docs/decisions.md 4.4 parts 2, 4, 5 and 7): the per-file
//! bounds at their edges, the element policy line by line, the rule 3 forms, ids, the children a
//! component takes, the sibling rules of one file and the references a view names, each with its
//! exact code and pointer and nothing else; and the framework's components and widgets as a golden
//! list, so a change to them is a reviewed change.

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{Finding, check, code};
use zn_engine::manifest::{MAX_VIEW_ATTR_BYTES, MAX_VIEW_DEPTH, MAX_VIEW_NODES};
use zn_engine::view_components::{Children, Components, NamesBy, Scope};

const SALES: usize = 1;
const AT: &str = "/views/0/template";

/// The fixtures with one form view of `sales:order` whose template is `template`.
fn run(template: &Json) -> Vec<Finding> {
    let mut m = all_json();
    m[SALES]["views"] = json!([{"id": "sales:order_form", "kind": "form", "model": "sales:order",
        "template": template}]);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
}

/// The one finding, as `(code, pointer)`; every finding here is the `sales` module's.
fn only(template: &Json) -> (&'static str, String) {
    let found = run(template);
    let [f] = found.as_slice() else {
        panic!("expected exactly one finding for {template}: {found:#?}");
    };
    assert_eq!(f.module, "sales");
    (f.code, f.pointer.clone())
}

fn clean(template: &Json) {
    assert_eq!(run(template), Vec::<Finding>::new(), "{template}");
}

fn key(code: &'static str, pointer: &str) -> (&'static str, String) {
    (code, format!("{AT}{pointer}"))
}

/// An element; empty attributes and children are left out, as the build writes it.
fn el(tag: &str, attributes: &Json, children: &Json) -> Json {
    let mut e = json!({"tag": tag, "line": 3});
    if attributes.as_object().is_some_and(|a| !a.is_empty()) {
        e["attributes"] = attributes.clone();
    }
    if children.as_array().is_some_and(|c| !c.is_empty()) {
        e["children"] = children.clone();
    }
    e
}

fn field(name: &str) -> Json {
    json!({"tag": "field", "line": 3, "attributes": {"name": name}})
}

fn directive(name: &str, argument: Option<&str>, expression: Option<&str>) -> Json {
    let mut d = json!({"name": name, "line": 3});
    if let Some(a) = argument {
        d["argument"] = json!(a);
    }
    if let Some(e) = expression {
        d["expression"] = json!(e);
    }
    d
}

fn with_directives(tag: &str, directives: &Json) -> Json {
    json!({"tag": tag, "line": 3, "directives": directives})
}

// ── bounds ──

#[test]
fn the_node_bound_at_its_edge() {
    // The root, a div, and texts up to the bound.
    let texts = |n: usize| -> Json {
        (0..n)
            .map(|i| json!({"text": format!("t{i}"), "line": 4}))
            .collect()
    };
    clean(&json!([el("div", &json!({}), &texts(MAX_VIEW_NODES - 2))]));
    assert_eq!(
        only(&json!([el("div", &json!({}), &texts(MAX_VIEW_NODES - 1))])),
        (code::VIEW, AT.to_owned())
    );
}

#[test]
fn the_depth_bound_at_its_edge() {
    // A chain of divs: the root is level 1, so `levels` divs reach level `levels + 1`.
    let chain = |levels: usize| -> Json {
        let mut node = json!({"tag": "div", "line": 3});
        for _ in 1..levels {
            node = json!({"tag": "div", "line": 3, "children": [node]});
        }
        json!([node])
    };
    clean(&chain(MAX_VIEW_DEPTH - 1));
    let deepest = "/children/0".repeat(MAX_VIEW_DEPTH - 1);
    assert_eq!(
        only(&chain(MAX_VIEW_DEPTH)),
        key(code::VIEW, &format!("/0{deepest}"))
    );
}

// ── the element policy ──

#[test]
fn tags() {
    assert_eq!(
        only(&json!([el("Div", &json!({}), &json!([]))])),
        key(code::VIEW_POLICY, "/0")
    );
    assert_eq!(
        only(&json!([el("script", &json!({}), &json!([]))])),
        key(code::VIEW_POLICY, "/0")
    );
    assert_eq!(
        only(&json!([el("teleport", &json!({}), &json!([]))])),
        key(code::VIEW_POLICY, "/0")
    );
    assert_eq!(
        only(&json!([el("fancy-box", &json!({}), &json!([]))])),
        key(code::VIEW_COMPONENT, "/0")
    );
    clean(&json!([el(
        "section",
        &json!({}),
        &json!([el("h2", &json!({}), &json!([{"text": "Order", "line": 3}]))])
    )]));
}

#[test]
fn attributes_of_html_elements_and_components() {
    clean(&json!([el(
        "div",
        &json!({"class": "box", "aria-label": "Box", "data-kind": "a", "title": "T"}),
        &json!([])
    )]));
    assert_eq!(
        only(&json!([el("div", &json!({"href": "/x"}), &json!([]))])),
        key(code::VIEW_POLICY, "/0/attributes/href")
    );
    assert_eq!(
        only(&json!([el("div", &json!({"aria-Label": "x"}), &json!([]))])),
        key(code::VIEW_POLICY, "/0/attributes/aria-Label")
    );
    assert_eq!(
        only(&json!([el("div", &json!({"is": "x"}), &json!([]))])),
        key(code::VIEW_POLICY, "/0/attributes/is")
    );
    assert_eq!(
        only(&json!([el(
            "field",
            &json!({"name": "customer", "colour": "red"}),
            &json!([])
        )])),
        key(code::VIEW_COMPONENT, "/0/attributes/colour")
    );
    assert_eq!(
        only(&json!([el("field", &json!({"label": "Who"}), &json!([]))])),
        key(code::VIEW_COMPONENT, "/0")
    );
    // A component's prop by its camelCase name is the same prop.
    clean(&json!([el(
        "field",
        &json!({"name": "customer", "placeholder": "Who"}),
        &json!([])
    )]));
}

#[test]
fn links_in_the_app_mode() {
    let link = |href: &str| {
        json!([el(
            "a",
            &json!({"href": href}),
            &json!([{"text": "go", "line": 3}])
        )])
    };
    for good in [
        "https://example.com/a",
        "http://example.com",
        "mailto:someone@example.com",
        "tel:+100",
        "/app/orders",
        "orders?page=2",
        "#top",
    ] {
        clean(&link(good));
    }
    for bad in [
        "javascript:alert(1)",
        "//example.com",
        "\\\\host",
        "data:text/html,x",
        "java\tscript:x",
    ] {
        assert_eq!(
            only(&link(bad)),
            key(code::VIEW_POLICY, "/0/attributes/href"),
            "{bad}"
        );
    }
}

#[test]
fn rule_3_forms_keep_their_own_code() {
    assert_eq!(
        only(&json!([el(
            "div",
            &json!({"style": "color: red"}),
            &json!([])
        )])),
        key(code::VIEW, "/0/attributes/style")
    );
    assert_eq!(
        only(&json!([el("div", &json!({"onclick": "x()"}), &json!([]))])),
        key(code::VIEW, "/0/attributes/onclick")
    );
    assert_eq!(
        only(&json!([el("div", &json!({":label": "x"}), &json!([]))])),
        key(code::VIEW, "/0/attributes/:label")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("html", None, Some("x"))])
        )])),
        key(code::VIEW, "/0/directives/0")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("pre", None, None)])
        )])),
        key(code::VIEW, "/0/directives/0")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("bind", None, Some("all"))])
        )])),
        key(code::VIEW, "/0/directives/0")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("bind", Some("innerHTML"), Some("x"))])
        )])),
        key(code::VIEW, "/0/directives/0")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("bind", Some("onclick"), Some("x"))])
        )])),
        key(code::VIEW, "/0/directives/0")
    );
}

#[test]
fn directives() {
    clean(&json!([with_directives(
        "div",
        &json!([directive("show", None, Some("open"))])
    )]));
    clean(&json!([with_directives(
        "p",
        &json!([directive("bind", Some("textContent"), Some("note"))])
    )]));
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("cloak", None, None)])
        )])),
        key(code::VIEW_POLICY, "/0/directives/0")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("if", None, None)])
        )])),
        key(code::VIEW_POLICY, "/0/directives/0")
    );
    assert_eq!(
        only(&json!([
            with_directives("div", &json!([directive("if", None, Some("a"))])),
            with_directives("div", &json!([directive("else", None, Some("x"))]))
        ])),
        key(code::VIEW_POLICY, "/1/directives/0")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("if", Some("x"), Some("a"))])
        )])),
        key(code::VIEW_POLICY, "/0/directives/0")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("model", None, Some("x"))])
        )])),
        key(code::VIEW_POLICY, "/0/directives/0")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("bind", Some("Title"), Some("x"))])
        )])),
        key(code::VIEW_POLICY, "/0/directives/0")
    );
    // A <template> needs a structural directive and takes nothing else but a key.
    assert_eq!(
        only(&json!([el(
            "template",
            &json!({}),
            &json!([field("customer")])
        )])),
        key(code::VIEW_POLICY, "/0")
    );
    let t = json!({"tag": "template", "line": 3, "attributes": {"class": "x"}, "directives": [directive("if", None, Some("a"))],
        "children": [field("customer")]});
    assert_eq!(
        only(&json!([t])),
        key(code::VIEW_POLICY, "/0/attributes/class")
    );
    // Two forms of one key; a static class beside a bound one is fine.
    let two = json!({"tag": "div", "line": 3, "attributes": {"title": "a"}, "directives": [directive("bind", Some("title"), Some("b"))]});
    assert_eq!(
        only(&json!([two])),
        key(code::VIEW_POLICY, "/0/directives/0")
    );
    let class = json!({"tag": "div", "line": 3, "attributes": {"class": "a"}, "directives": [directive("bind", Some("class"), Some("b"))]});
    clean(&json!([class]));
}

// ── ids ──

#[test]
fn ids_of_one_file() {
    assert_eq!(
        only(&json!([el("div", &json!({"id": "Main"}), &json!([]))])),
        key(code::VIEW_ID, "/0/attributes/id")
    );
    assert_eq!(
        only(&json!([with_directives(
            "div",
            &json!([directive("bind", Some("id"), Some("x"))])
        )])),
        key(code::VIEW_ID, "/0/directives/0")
    );
    // The later of two is named: at its id when explicit, else the element.
    assert_eq!(
        only(&json!([
            el("div", &json!({"id": "main"}), &json!([])),
            el("div", &json!({"id": "main"}), &json!([]))
        ])),
        key(code::VIEW_ID, "/1/attributes/id")
    );
    assert_eq!(
        only(&json!([
            el("div", &json!({"id": "customer"}), &json!([])),
            field("customer")
        ])),
        key(code::VIEW_ID, "/1")
    );
    // A repeated naming value gets `@n` and is no clash.
    clean(&json!([field("customer"), field("customer")]));
}

// ── components ──

#[test]
fn children_a_component_takes() {
    clean(&json!([el(
        "tabs",
        &json!({}),
        &json!([el(
            "tab",
            &json!({"label": "A"}),
            &json!([field("customer")])
        )])
    )]));
    assert_eq!(
        only(&json!([el(
            "tabs",
            &json!({}),
            &json!([el("div", &json!({}), &json!([]))])
        )])),
        key(code::VIEW_COMPONENT, "/0/children/0")
    );
    assert_eq!(
        only(&json!([el(
            "tabs",
            &json!({}),
            &json!([{"text": "x", "line": 3}])
        )])),
        key(code::VIEW_COMPONENT, "/0/children/0")
    );
    assert_eq!(
        only(&json!([el(
            "part",
            &json!({"view": "sales:order_form"}),
            &json!([{"text": "x", "line": 3}])
        )])),
        key(code::VIEW_COMPONENT, "/0/children/0")
    );
}

#[test]
fn sibling_rules_of_one_file() {
    let iff = with_directives("p", &json!([directive("if", None, Some("a"))]));
    let elif = with_directives("p", &json!([directive("else-if", None, Some("b"))]));
    let other = with_directives("p", &json!([directive("else", None, None)]));
    clean(&json!([iff, elif, other]));
    assert_eq!(
        only(&json!([other])),
        key(code::VIEW_POLICY, "/0/directives/0")
    );
    assert_eq!(
        only(&json!([iff, field("customer"), other])),
        key(code::VIEW_POLICY, "/2/directives/0")
    );
    // A v-slot <template> sits directly in a component.
    let slot = json!({"tag": "template", "line": 3, "directives": [directive("slot", Some("footer"), None)],
        "children": [field("customer")]});
    clean(&json!([el(
        "group",
        &json!({"label": "G"}),
        &json!([slot])
    )]));
    assert_eq!(
        only(&json!([el("div", &json!({}), &json!([slot]))])),
        key(code::VIEW_POLICY, "/0/children/0/directives/0")
    );
    // The view's root is its kind's component: a slot of it is in place.
    clean(&json!([slot]));
}

// ── references ──

#[test]
fn references_a_view_names() {
    assert_eq!(
        only(&json!([field("nothing")])),
        key(code::VIEW_REFERENCE, "/0/attributes/name")
    );
    assert_eq!(
        only(&json!([el(
            "field",
            &json!({"name": "customer", "widget": "nothing"}),
            &json!([])
        )])),
        key(code::VIEW_REFERENCE, "/0/attributes/widget")
    );
    assert_eq!(
        only(&json!([el(
            "field",
            &json!({"name": "number", "widget": "money"}),
            &json!([])
        )])),
        key(code::VIEW_REFERENCE, "/0/attributes/widget")
    );
    clean(&json!([el(
        "field",
        &json!({"name": "number", "widget": "textarea"}),
        &json!([])
    )]));
    clean(&json!([el(
        "action-button",
        &json!({"action": "confirm"}),
        &json!([])
    )]));
    assert_eq!(
        only(&json!([el(
            "action-button",
            &json!({"action": "ship"}),
            &json!([])
        )])),
        key(code::VIEW_REFERENCE, "/0/attributes/action")
    );
    clean(&json!([el(
        "role-only",
        &json!({"roles": "sales:manager contacts:user"}),
        &json!([field("total")])
    )]));
    assert_eq!(
        only(&json!([el(
            "role-only",
            &json!({"roles": "sales:boss"}),
            &json!([])
        )])),
        key(code::VIEW_REFERENCE, "/0/attributes/roles")
    );
    assert_eq!(
        only(&json!([el(
            "role-only",
            &json!({"roles": "invoicing:user"}),
            &json!([])
        )])),
        key(code::VIEW_REFERENCE, "/0/attributes/roles")
    );
    assert_eq!(
        only(&json!([el(
            "part",
            &json!({"view": "sales:nothing"}),
            &json!([])
        )])),
        key(code::VIEW_REFERENCE, "/0/attributes/view")
    );
    // A reference prop is static.
    let bound = json!({"tag": "field", "line": 3, "directives": [directive("bind", Some("name"), Some("which"))]});
    assert_eq!(
        only(&json!([bound])),
        key(code::VIEW_REFERENCE, "/0/directives/0")
    );
    // Inside a field of a children field the scope is its target.
    clean(&json!([el(
        "field",
        &json!({"name": "lines"}),
        &json!([field("quantity"), field("subtotal")])
    )]));
    assert_eq!(
        only(&json!([el(
            "field",
            &json!({"name": "lines"}),
            &json!([field("total")])
        )])),
        key(code::VIEW_REFERENCE, "/0/children/0/attributes/name")
    );
}

// ── the framework's components and widgets, golden ──

#[test]
fn the_framework_components_are_these() {
    let reg = Components::framework_once();
    let shown: Vec<String> = reg
        .components()
        .iter()
        .map(|c| {
            let props: Vec<String> = c
                .props
                .iter()
                .map(|p| {
                    format!(
                        "{}{}:{:?}",
                        p.name,
                        if p.required { "!" } else { "" },
                        p.kind
                    )
                })
                .collect();
            let names = match &c.names_by {
                NamesBy::Position => "position".to_owned(),
                NamesBy::Attribute(a) => format!("attribute {a}"),
                NamesBy::ViewName(a) => format!("view name {a}"),
            };
            let children = match &c.children {
                Children::None => "none".to_owned(),
                Children::Any => "any".to_owned(),
                Children::Only(t) => format!("only {}", t.join(",")),
            };
            let scope = if c.scope == Scope::FieldTarget {
                " scoped"
            } else {
                ""
            };
            format!(
                "{} {} [{}] {names} {children}{scope}",
                c.name,
                c.version,
                props.join(" ")
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            "body 1 [] position any",
            "group 1 [label:Text] position any",
            "field 1 [name!:Field label:Text help:Text placeholder:Text widget:Widget readonly:Flag required:Flag] attribute name any scoped",
            "tabs 1 [] position only tab",
            "tab 1 [label:Text] position any",
            "action-button 2 [action!:Action label:Text target:Target] position any",
            "role-only 1 [roles!:Roles] position any",
            "part 1 [view!:View] view name view none",
            "parts 1 [] position only part",
        ]
    );
    let widgets: Vec<&str> = reg.widgets().iter().map(|w| w.name.as_str()).collect();
    assert_eq!(
        widgets,
        [
            "text",
            "textarea",
            "rich_text",
            "email",
            "phone",
            "link",
            "checkbox",
            "switch",
            "number",
            "money",
            "date",
            "date_short",
            "datetime",
            "select",
            "radio",
            "badge",
            "ref",
            "tags",
            "list",
            "json",
            "file",
            "image",
        ]
    );
    assert!(
        reg.widgets()
            .iter()
            .all(|w| w.version == 1 && !w.kinds.is_empty())
    );
}

#[test]
fn an_interpolation_at_the_value_bound() {
    let holding = |n: usize| {
        json!([{"tag": "div", "line": 3,
            "children": [{"interpolation": "a".repeat(n), "line": 3}]}])
    };
    clean(&holding(MAX_VIEW_ATTR_BYTES));
    assert_eq!(
        only(&holding(MAX_VIEW_ATTR_BYTES + 1)),
        key(code::VIEW, "/0/children/0")
    );
}
