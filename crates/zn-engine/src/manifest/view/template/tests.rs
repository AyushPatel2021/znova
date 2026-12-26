use super::*;

fn node(text: &str) -> Result<Node, serde_json::Error> {
    serde_json::from_str(text)
}

fn round_trip(text: &str) -> Node {
    let read = node(text).unwrap_or_else(|e| panic!("{text}: {e}"));
    let written = serde_json::to_string(&read).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(written, text, "written back byte for byte");
    read
}

fn refused(text: &str, why: &str) {
    let error = node(text).expect_err(text).to_string();
    assert!(error.contains(why), "{text}: {error}");
}

#[test]
fn each_node_form_round_trips_byte_for_byte() {
    let element = round_trip(concat!(
        r#"{"tag":"group","line":3,"attributes":{"id":"main","readonly":""},"#,
        r#""directives":[{"name":"if","expression":"record.state != 'draft'","line":3},"#,
        r#"{"name":"on","argument":"click","modifiers":["stop","prevent"],"expression":"go()","line":4}],"#,
        r#""children":[{"tag":"field","line":5,"attributes":{"name":"quoted_on"}},"#,
        r#"{"text":"Total","line":6},{"interpolation":"record.total","line":7}]}"#
    ));
    let Node::Element(e) = &element else {
        panic!("an element")
    };
    assert_eq!((e.tag.as_str(), e.line), ("group", 3));
    assert_eq!(e.attributes.get("readonly").map(String::as_str), Some(""));
    assert_eq!(e.directives[1].modifiers, ["stop", "prevent"]);
    assert_eq!(
        e.children.iter().map(Node::line).collect::<Vec<_>>(),
        [5, 6, 7]
    );
    assert_eq!(
        e.children[1],
        Node::Text {
            text: "Total".into(),
            line: 6
        }
    );
    assert_eq!(
        e.children[2],
        Node::Interpolation {
            interpolation: "record.total".into(),
            line: 7
        }
    );
    assert_eq!(element.line(), 3);
    // The keys an element leaves out when empty, and a directive with only its name.
    round_trip(r#"{"tag":"br","line":1}"#);
    round_trip(r#"{"tag":"p","line":1,"directives":[{"name":"else","line":1}]}"#);
    // A text is written exactly as read, an empty expression too (a blank one is zn check's).
    round_trip(r#"{"text":"a &amp; b <c>","line":2}"#);
    round_trip(r#"{"tag":"p","line":1,"directives":[{"name":"if","expression":"","line":1}]}"#);
}

#[test]
fn unknown_keys_in_a_node_and_a_directive_are_refused() {
    refused(
        r#"{"tag":"p","line":1,"class":"x"}"#,
        "unknown field `class`",
    );
    refused(
        r#"{"text":"a","line":1,"html":"<b>"}"#,
        "unknown field `html`",
    );
    refused(
        r#"{"tag":"p","line":1,"directives":[{"name":"if","expression":"a","line":1,"dynamic":true}]}"#,
        "unknown field `dynamic`",
    );
    refused(r#"{"tag":"p"}"#, "missing field `line`");
    refused(
        r#"{"tag":"p","line":1,"directives":[{"name":"if","expression":"a"}]}"#,
        "missing field `line`",
    );
}

#[test]
fn a_node_is_exactly_one_form() {
    let one = "a node is exactly one of an element (tag), a text or an interpolation";
    refused(r#"{"line":1}"#, one);
    refused(r#"{"tag":"p","text":"a","line":1}"#, one);
    refused(r#"{"text":"a","interpolation":"b","line":1}"#, one);
    refused(r#"{"tag":"p","interpolation":"b","line":1}"#, one);
    let alone = "a text or an interpolation takes only its line beside it";
    refused(
        r#"{"text":"a","line":1,"children":[{"text":"b","line":1}]}"#,
        alone,
    );
    refused(
        r#"{"interpolation":"a","line":1,"attributes":{"x":"1"}}"#,
        alone,
    );
    refused(
        r#"{"text":"a","line":1,"directives":[{"name":"if","line":1}]}"#,
        alone,
    );
}

#[test]
fn an_empty_list_or_map_is_left_out_never_written_empty() {
    refused(
        r#"{"tag":"p","line":1,"attributes":{}}"#,
        "empty attributes are left out of the node",
    );
    refused(
        r#"{"tag":"p","line":1,"directives":[]}"#,
        "empty directives are left out of the node",
    );
    refused(
        r#"{"tag":"p","line":1,"children":[]}"#,
        "empty children are left out of the node",
    );
    refused(
        r#"{"tag":"p","line":1,"directives":[{"name":"on","argument":"click","modifiers":[],"line":1}]}"#,
        "an empty list is left out",
    );
}

#[test]
fn an_element_alone_refuses_a_text_or_an_interpolation() {
    let element: Element =
        serde_json::from_str(r#"{"tag":"section","line":2,"attributes":{"id":"box"}}"#)
            .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(element.tag, "section");
    for text in [
        r#"{"text":"a","line":1}"#,
        r#"{"interpolation":"a","line":1}"#,
    ] {
        let error = serde_json::from_str::<Element>(text).expect_err(text);
        assert!(
            error
                .to_string()
                .contains("an element (tag) is expected here")
        );
    }
}

#[test]
fn the_helpers_refuse_empty_and_pass_the_rest() {
    let list: Result<Vec<u8>, _> = non_empty_list(&mut serde_json::Deserializer::from_str("[]"));
    assert!(list.is_err());
    let list: Result<Vec<u8>, _> = non_empty_list(&mut serde_json::Deserializer::from_str("[1]"));
    assert_eq!(list.ok(), Some(vec![1]));
    let map = non_empty_map(&mut serde_json::Deserializer::from_str("{}"));
    assert!(map.is_err());
    let map = non_empty_map(&mut serde_json::Deserializer::from_str(r#"{"a":"b"}"#));
    assert_eq!(map.ok().map(|m| m.len()), Some(1));
}

#[test]
fn an_optional_key_written_null_is_refused() {
    // `null` would be a second form of an absent key; `"tag": null` beside a text would read as
    // a text. One case per optional key of a node and a directive.
    for text in [
        r#"{"tag":null,"text":"a","line":1}"#,
        r#"{"text":null,"tag":"p","line":1}"#,
        r#"{"interpolation":null,"text":"a","line":1}"#,
        r#"{"tag":"p","line":1,"attributes":null}"#,
        r#"{"tag":"p","line":1,"directives":null}"#,
        r#"{"tag":"p","line":1,"children":null}"#,
        r#"{"tag":"p","line":1,"directives":[{"name":"if","argument":null,"expression":"a","line":1}]}"#,
        r#"{"tag":"p","line":1,"directives":[{"name":"if","expression":null,"line":1}]}"#,
        r#"{"tag":"p","line":1,"directives":[{"name":"on","argument":"click","modifiers":null,"line":1}]}"#,
    ] {
        let error = node(text).expect_err(text).to_string();
        assert!(error.contains("invalid type: null"), "{text}: {error}");
    }
}
