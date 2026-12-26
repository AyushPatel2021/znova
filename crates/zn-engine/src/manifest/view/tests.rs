use serde_json::json;

use super::*;
use crate::manifest::Manifest;

const MODULE: &str =
    r#"{"name":"sales","version":"0.1.0","framework":"^0.1","label":"Sales","summary":"Orders"}"#;

/// A manifest of `MODULE` with `views` (a JSON list, already compact) between the patches and the
/// logic, as the build writes it.
fn manifest_text(views: &str) -> String {
    format!(
        r#"{{"format":1,"module":{MODULE},"patches":[{{"id":"sales:footer","source":"x"}}],"views":{views},"logic":{{"file":"dist/logic.js","sha256":"{}","exports":[],"files":[]}}}}"#,
        "0".repeat(64)
    )
}

#[test]
fn a_manifest_with_every_view_key_round_trips_byte_for_byte() {
    let views = concat!(
        r#"[{"id":"sales:order_board","kind":"board","model":"sales:order","label":"Pipeline","#,
        r#""group_by":["state",{"field":"quoted_on","bucket":"month"},{"field":"region","axis":"columns"},"#,
        r#"{"field":"closed_on","bucket":"year","axis":"columns"}],"page":10,"columns":20,"lanes":5,"#,
        r#""lane_page":3,"rows":7,"start":"quoted_on","end":"closed_on"},"#,
        r#"{"id":"sales:order_list","kind":"list","model":"sales:order"}]"#
    );
    let text = manifest_text(views);
    let manifest: Manifest = serde_json::from_str(&text).expect("valid manifest");
    assert_eq!(manifest.views.len(), 2);
    let board = &manifest.views[0];
    assert_eq!(
        board.group_by,
        [
            GroupTerm::Field("state".into()),
            GroupTerm::Term {
                field: "quoted_on".into(),
                bucket: Some(Bucket::Month),
                axis: None
            },
            GroupTerm::Term {
                field: "region".into(),
                bucket: None,
                axis: Some(Axis::Columns)
            },
            GroupTerm::Term {
                field: "closed_on".into(),
                bucket: Some(Bucket::Year),
                axis: Some(Axis::Columns)
            },
        ]
    );
    assert_eq!(
        (
            board.page,
            board.columns,
            board.lanes,
            board.lane_page,
            board.rows
        ),
        (Some(10), Some(20), Some(5), Some(3), Some(7))
    );
    assert_eq!(serde_json::to_string(&manifest).expect("serializes"), text);
}

#[test]
fn a_manifest_without_views_reads_and_writes_unchanged() {
    let text = format!(r#"{{"format":1,"module":{MODULE}}}"#);
    let manifest: Manifest = serde_json::from_str(&text).expect("valid manifest");
    assert_eq!(manifest.views, Vec::<View>::new());
    assert_eq!(serde_json::to_string(&manifest).expect("serializes"), text);
}

#[test]
fn every_bucket_reads_and_writes_its_name() {
    for name in ["day", "week", "month", "quarter", "year"] {
        let term: GroupTerm =
            serde_json::from_value(json!({"field": "on", "bucket": name})).expect(name);
        assert_eq!(
            serde_json::to_value(&term).expect("serializes"),
            json!({"field": "on", "bucket": name})
        );
    }
}

#[test]
fn malformed_views_and_terms_fail_to_parse() {
    let view = |extra: serde_json::Value| {
        let mut v = json!({"id": "sales:order_list", "kind": "list", "model": "sales:order"});
        if let (Some(v), Some(extra)) = (v.as_object_mut(), extra.as_object()) {
            v.extend(extra.clone());
        }
        serde_json::from_value::<View>(v)
    };
    assert!(view(json!({})).is_ok());
    let refused = [
        ("an unknown key", json!({"colour": "red"})),
        (
            "an unknown bucket",
            json!({"group_by": [{"field": "on", "bucket": "decade"}]}),
        ),
        (
            "an axis of rows",
            json!({"group_by": [{"field": "on", "axis": "rows"}]}),
        ),
        (
            "an object term with neither",
            json!({"group_by": [{"field": "state"}]}),
        ),
        (
            "an unknown key in a term",
            json!({"group_by": [{"field": "on", "bucket": "day", "order": "asc"}]}),
        ),
        ("a term of another type", json!({"group_by": [7]})),
        ("an empty grouping", json!({"group_by": []})),
        ("a negative size", json!({"page": -1})),
        ("a size as text", json!({"page": "10"})),
    ];
    for (what, extra) in refused {
        assert!(view(extra).is_err(), "{what}");
    }
    let missing = json!({"id": "sales:order_list", "kind": "list"});
    assert!(
        serde_json::from_value::<View>(missing).is_err(),
        "a view without its model"
    );
    let bord: View =
        serde_json::from_value(json!({"id": "sales:x", "kind": "bord", "model": "sales:order"}))
            .expect("any kind parses; zn check refuses it");
    assert_eq!(bord.kind, "bord");
}

#[test]
fn a_term_reads_as_a_name_and_as_an_object() {
    let name: GroupTerm = serde_json::from_value(json!("state")).expect("a name");
    assert_eq!(name, GroupTerm::Field("state".into()));
    assert_eq!(
        serde_json::to_value(&name).expect("serializes"),
        json!("state")
    );
    let object: GroupTerm =
        serde_json::from_value(json!({"field": "region", "axis": "columns"})).expect("an object");
    assert_eq!(
        serde_json::to_value(&object).expect("serializes"),
        json!({"field": "region", "axis": "columns"})
    );
}

#[test]
fn the_limits_are_the_decided_values() {
    assert_eq!(MAX_VIEWS, 512);
    assert_eq!(MAX_VIEW_BYTES, 256 * 1024);
    assert_eq!(MAX_VIEW_NODES, 10_000);
    assert_eq!(MAX_VIEW_DEPTH, 32);
    assert_eq!(MAX_GROUP_DEFAULT_TERMS, 8);
    assert_eq!(MAX_VIEW_PAGE, 10_000);
}

#[test]
fn a_term_with_neither_bucket_nor_axis_writes_its_bare_name() {
    let plain = GroupTerm::Term {
        field: "state".into(),
        bucket: None,
        axis: None,
    };
    let text = serde_json::to_string(&plain).expect("serializes");
    assert_eq!(text, r#""state""#);
    let back: GroupTerm = serde_json::from_str(&text).expect("reads back");
    assert_eq!(back, GroupTerm::Field("state".into()));
    let bucketed = GroupTerm::Term {
        field: "since".into(),
        bucket: Some(Bucket::Week),
        axis: None,
    };
    assert_eq!(
        serde_json::to_string(&bucketed).expect("serializes"),
        r#"{"field":"since","bucket":"week"}"#
    );
}

// ── templates and view patches in the manifest | views pipeline contract (#710) ──

/// A manifest of `MODULE` with `views` and `view_patches` (compact JSON lists) between the
/// patches and the logic, as the build writes them.
fn manifest_with_patches(views: &str, view_patches: &str) -> String {
    format!(
        r#"{{"format":1,"module":{MODULE},"patches":[{{"id":"sales:footer","source":"x"}}],"views":{views},"view_patches":{view_patches},"logic":{{"file":"dist/logic.js","sha256":"{}","exports":[],"files":[]}}}}"#,
        "0".repeat(64)
    )
}

/// `levels` elements nested inside each other, the innermost holding a text.
fn nested(levels: usize) -> String {
    let mut node = r#"{"text":"x","line":1}"#.to_owned();
    for _ in 0..levels {
        node = format!(r#"{{"tag":"div","line":1,"children":[{node}]}}"#);
    }
    node
}

#[test]
fn a_template_and_view_patches_round_trip_byte_for_byte_after_views() {
    let views = concat!(
        r#"[{"id":"sales:order_form","kind":"form","model":"sales:order","template":["#,
        r#"{"tag":"group","line":2,"attributes":{"id":"main"},"children":["#,
        r#"{"tag":"field","line":3,"attributes":{"name":"customer"},"directives":[{"name":"bind","argument":"label","expression":"label","line":3}]}]},"#,
        r#"{"text":"Total","line":5}]}]"#
    );
    let view_patches = concat!(
        r#"[{"id":"sales:order_form_more","view":"sales:order_form","line":1,"ops":["#,
        r#"{"op":"add","target":"customer","place":"below","content":[{"tag":"field","line":3,"attributes":{"name":"note"}}],"line":2}]}]"#
    );
    let text = manifest_with_patches(views, view_patches);
    let manifest: Manifest = serde_json::from_str(&text).expect("valid manifest");
    assert_eq!(manifest.views[0].template.len(), 2);
    assert_eq!(manifest.view_patches.len(), 1);
    assert_eq!(serde_json::to_string(&manifest).expect("serializes"), text);
}

#[test]
fn an_empty_template_or_view_patches_is_left_out_never_written_empty() {
    let empty_template = manifest_text(
        r#"[{"id":"sales:order_form","kind":"form","model":"sales:order","template":[]}]"#,
    );
    let error = serde_json::from_str::<Manifest>(&empty_template).expect_err("refused");
    assert!(
        error.to_string().contains("an empty list is left out"),
        "{error}"
    );
    let empty_patches = manifest_with_patches(
        r#"[{"id":"sales:order_form","kind":"form","model":"sales:order"}]"#,
        "[]",
    );
    let error = serde_json::from_str::<Manifest>(&empty_patches).expect_err("refused");
    assert!(
        error.to_string().contains("an empty list is left out"),
        "{error}"
    );
}

#[test]
fn the_deepest_view_and_patch_parse_under_serde_json_s_recursion_stop() {
    // A view's root is at depth 1, so its template holds MAX_VIEW_DEPTH - 1 levels: 30 nested
    // elements and the text inside them. Each element is two JSON levels (a node and its
    // `children`), the text one, under the manifest's own four (manifest, views, view, template):
    // 4 + 60 + 1 = 65 of serde_json's 128, a margin of 63.
    let deepest = nested(MAX_VIEW_DEPTH - 2);
    let view = manifest_text(&format!(
        r#"[{{"id":"sales:order_form","kind":"form","model":"sales:order","template":[{deepest}]}}]"#
    ));
    let manifest: Manifest = serde_json::from_str(&view).expect("the deepest view parses");
    assert_eq!(serde_json::to_string(&manifest).expect("serializes"), view);
    // A patch: `<patch>` at 1, its op at 2, its content from 3, so 29 nested elements and a text
    // under the manifest, `view_patches`, the patch, `ops`, the op and `content`: 6 + 58 + 1 = 65
    // levels again.
    let content = nested(MAX_VIEW_DEPTH - 3);
    let patch = manifest_with_patches(
        r#"[{"id":"sales:order_form","kind":"form","model":"sales:order"}]"#,
        &format!(
            r#"[{{"id":"sales:order_form_more","view":"sales:order_form","line":1,"ops":[{{"op":"add","target":"a","place":"end","content":[{content}],"line":2}}]}}]"#
        ),
    );
    let manifest: Manifest = serde_json::from_str(&patch).expect("the deepest patch parses");
    assert_eq!(serde_json::to_string(&manifest).expect("serializes"), patch);
    // serde_json's stop stays on: a tree far past the bound fails to parse rather than
    // exhausting the stack (zn check refuses a deep tree long before, ZN-E519).
    let past = manifest_text(&format!(
        r#"[{{"id":"sales:order_form","kind":"form","model":"sales:order","template":[{}]}}]"#,
        nested(70)
    ));
    let error = serde_json::from_str::<Manifest>(&past).expect_err("past the stop");
    assert!(
        error.to_string().contains("recursion limit exceeded"),
        "{error}"
    );
}

#[test]
fn the_pipeline_limits_are_the_decided_values() {
    assert_eq!(MAX_VIEW_ATTR_BYTES, 4096);
    assert_eq!(MAX_VIEW_ATTRS, 64);
    assert_eq!(MAX_VIEW_ID_BYTES, 63);
    assert_eq!(MAX_TARGET_STEPS, 8);
    assert_eq!(MAX_VIEW_PATCHES, 512);
    assert_eq!(MAX_PATCH_OPS, 256);
    assert_eq!(MAX_MERGED_VIEW_NODES, 50_000);
    assert_eq!(MAX_MERGED_VIEW_DEPTH, 64);
}
