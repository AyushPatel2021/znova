use serde_json::json;

use super::{Base, Context, merge, node_count, node_height, patch_file, steps, unset_key};
use crate::manifest::Node;
use crate::view_components::Components;

fn nodes(value: serde_json::Value) -> Vec<Node> {
    serde_json::from_value(value).unwrap_or_else(|e| panic!("nodes: {e}"))
}

#[test]
fn counts_and_heights_of_a_tree() {
    let tree = nodes(json!([
        {"tag": "group", "line": 1, "children": [
            {"tag": "field", "line": 2, "attributes": {"name": "a"}},
            {"tag": "div", "line": 3, "children": [{"text": "x", "line": 3}, {"interpolation": "y", "line": 3}]}]},
        {"text": "z", "line": 4}
    ]));
    assert_eq!(tree.iter().map(node_count).sum::<usize>(), 6);
    assert_eq!(tree.iter().map(node_height).max(), Some(3));
}

#[test]
fn a_view_with_no_patch_merges_to_itself() {
    let template = nodes(json!([
        {"tag": "group", "line": 1, "attributes": {"id": "main"}, "children": [
            {"tag": "field", "line": 2, "attributes": {"name": "a"}},
            {"tag": "field", "line": 3, "attributes": {"name": "a"}},
            {"text": "note", "line": 4},
            {"interpolation": "total", "line": 5}]},
        {"tag": "div", "line": 6}
    ]));
    let builds_on = |m: &str, o: &str| m == o;
    let ctx = Context {
        components: Components::framework_once(),
        builds_on: &builds_on,
        policy: None,
    };
    let merged = merge(
        Base {
            module: "sales",
            pointer: "/views/0",
            template: &template,
        },
        &[],
        &ctx,
    );
    assert!(merged.findings.is_empty() && !merged.stopped);
    assert_eq!(merged.outline(), "main(a@1 a@2 \"note\" {{total}}) div@1");
    assert_eq!(merged.count(), 7);
    assert_eq!(merged.module(0), "sales");
    assert_eq!(merged.module(9), "");
    let main = merged
        .live("main")
        .unwrap_or_else(|| panic!("main is live"));
    assert_eq!(merged.children(main).len(), 4);
    assert_eq!(merged.children(99), &[] as &[usize]);
    assert!(merged.node(99).is_none());
    assert_eq!(merged.root(), 0);
}

#[test]
fn targets_unsets_and_files() {
    let got: Vec<(Option<&str>, &str)> = steps("main > tab:details > total@2")
        .iter()
        .map(|s| (s.tag, s.id))
        .collect();
    assert_eq!(
        got,
        [(None, "main"), (Some("tab"), "details"), (None, "total@2")]
    );
    assert_eq!(unset_key("if"), "v-if");
    assert_eq!(unset_key("show"), "v-show");
    assert_eq!(unset_key("@clickOut"), "@click-out");
    assert_eq!(unset_key("helpText"), "help-text");
    assert_eq!(
        patch_file("extra:order_form_extra"),
        "views/order_form_extra.vue"
    );
    assert_eq!(patch_file("bare"), "views/bare.vue");
}
