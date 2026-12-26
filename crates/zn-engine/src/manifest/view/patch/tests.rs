use super::*;

fn patch(text: &str) -> Result<ViewPatch, serde_json::Error> {
    serde_json::from_str(text)
}

fn round_trip(text: &str) -> ViewPatch {
    let read = patch(text).unwrap_or_else(|e| panic!("{text}: {e}"));
    let written = serde_json::to_string(&read).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(written, text, "written back byte for byte");
    read
}

fn with_ops(ops: &str) -> String {
    format!(
        r#"{{"id":"delivery:order_form_delivery","view":"sales:order_form","line":2,"ops":[{ops}]}}"#
    )
}

#[test]
fn each_op_round_trips_byte_for_byte_in_the_agreed_key_order() {
    let ops = concat!(
        r#"{"op":"add","target":"customer","place":"below","content":[{"tag":"field","line":4,"attributes":{"name":"carrier"}}],"line":3},"#,
        r#"{"op":"add","target":"main","place":"index","index":1,"content":[{"text":"Note","line":5}],"line":5},"#,
        r#"{"op":"swap","target":"details > tab:lines > quoted_on","content":[{"tag":"field","line":6,"attributes":{"name":"quoted_on","widget":"date"}}],"line":6},"#,
        r#"{"op":"remove","target":"quoted_on","line":7},"#,
        r#"{"op":"set","target":"total","attributes":{"label":"Sum","readonly":""},"#,
        r#""directives":[{"name":"if","expression":"record.open","line":8}],"unset":["widget","help"],"line":8},"#,
        r#"{"op":"move","target":"customer","to":"details","place":"start","line":9},"#,
        r#"{"op":"wrap","target":"lines","with":{"tag":"section","line":10,"attributes":{"id":"lines_box"}},"line":10}"#
    );
    let read = round_trip(&with_ops(ops));
    assert_eq!(read.ops.len(), 7);
    assert_eq!(
        read.ops.iter().map(|o| o.op).collect::<Vec<_>>(),
        [
            OpKind::Add,
            OpKind::Add,
            OpKind::Swap,
            OpKind::Remove,
            OpKind::Set,
            OpKind::Move,
            OpKind::Wrap
        ]
    );
    assert_eq!(
        (read.ops[1].place, read.ops[1].index),
        (Some(Place::Index), Some(1))
    );
    assert_eq!(read.ops[4].unset, ["widget", "help"]);
    assert_eq!(read.ops[5].to.as_deref(), Some("details"));
    assert_eq!(
        read.ops[6].with.as_ref().map(|w| w.tag.as_str()),
        Some("section")
    );
    // Every place, and an add or a swap written with empty content (an empty patch, too, is
    // zn check's ZN-E535, never a reading error).
    for place in ["above", "below", "start", "end", "index"] {
        round_trip(&with_ops(&format!(
            r#"{{"op":"add","target":"a","place":"{place}","content":[],"line":1}}"#
        )));
    }
    round_trip(&with_ops(""));
}

#[test]
fn a_key_that_does_not_fit_its_op_is_read_for_zn_check_to_judge() {
    // `index` without the `index` place, `content` on a remove, `with` on an add: each is
    // ZN-E535 with a pointer at `zn check`, so the reader keeps them.
    let read = round_trip(&with_ops(concat!(
        r#"{"op":"remove","target":"a","place":"below","index":3,"content":[],"line":1},"#,
        r#"{"op":"add","target":"a","with":{"tag":"div","line":1},"line":2}"#
    )));
    assert_eq!(read.ops[0].index, Some(3));
}

#[test]
fn unknown_keys_ops_and_places_are_refused() {
    for (ops, why) in [
        (
            r#"{"op":"remove","target":"a","line":1,"why":"x"}"#,
            "unknown field `why`",
        ),
        (
            r#"{"op":"replace","target":"a","line":1}"#,
            "unknown variant `replace`",
        ),
        (
            r#"{"op":"add","target":"a","place":"inside","content":[],"line":1}"#,
            "unknown variant `inside`",
        ),
        (r#"{"op":"remove","line":1}"#, "missing field `target`"),
        (r#"{"target":"a","line":1}"#, "missing field `op`"),
        (r#"{"op":"remove","target":"a"}"#, "missing field `line`"),
        (
            r#"{"op":"add","target":"a","place":"index","index":-1,"content":[],"line":1}"#,
            "invalid value",
        ),
        (
            r#"{"op":"wrap","target":"a","with":{"text":"b","line":1},"line":1}"#,
            "an element (tag) is expected here",
        ),
    ] {
        let error = patch(&with_ops(ops)).expect_err(ops).to_string();
        assert!(error.contains(why), "{ops}: {error}");
    }
    let error = patch(r#"{"id":"a:b","view":"a:c","line":1,"ops":[],"note":1}"#)
        .expect_err("unknown")
        .to_string();
    assert!(error.contains("unknown field `note`"), "{error}");
    let error = patch(r#"{"id":"a:b","view":"a:c","line":1}"#)
        .expect_err("ops")
        .to_string();
    assert!(error.contains("missing field `ops`"), "{error}");
}

#[test]
fn a_sets_empty_lists_and_maps_are_left_out_never_written_empty() {
    for ops in [
        r#"{"op":"set","target":"a","attributes":{},"line":1}"#,
        r#"{"op":"set","target":"a","directives":[],"line":1}"#,
        r#"{"op":"set","target":"a","unset":[],"line":1}"#,
    ] {
        let error = patch(&with_ops(ops)).expect_err(ops).to_string();
        assert!(error.contains("is left out"), "{ops}: {error}");
    }
}

#[test]
fn an_optional_op_key_written_null_is_refused() {
    for ops in [
        r#"{"op":"move","target":"a","to":null,"place":"end","line":1}"#,
        r#"{"op":"add","target":"a","place":null,"content":[],"line":1}"#,
        r#"{"op":"add","target":"a","place":"index","index":null,"content":[],"line":1}"#,
        r#"{"op":"set","target":"a","attributes":null,"line":1}"#,
        r#"{"op":"set","target":"a","directives":null,"line":1}"#,
        r#"{"op":"set","target":"a","unset":null,"line":1}"#,
        r#"{"op":"add","target":"a","place":"end","content":null,"line":1}"#,
        r#"{"op":"wrap","target":"a","with":null,"line":1}"#,
    ] {
        // An enum reports `null` as a missing value, the rest as a type error.
        let error = patch(&with_ops(ops)).expect_err(ops).to_string();
        assert!(
            error.contains("invalid type: null") || error.contains("expected value"),
            "{ops}: {error}"
        );
    }
}
