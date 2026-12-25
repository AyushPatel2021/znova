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
