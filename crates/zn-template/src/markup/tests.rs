use super::*;
use crate::limits::{MAX_TEMPLATE_BYTES, MAX_TEMPLATE_DEPTH, MAX_TEMPLATE_NODES};

fn element(nodes: &[Node], i: usize) -> &Element {
    match nodes.get(i) {
        Some(Node::Element(e)) => e,
        other => panic!("node {i} is not an element: {other:?}"),
    }
}

fn refused(src: &str) -> Problem {
    match parse(src) {
        Err(p) => p,
        Ok(nodes) => panic!("{src:?} was read: {nodes:?}"),
    }
}

#[test]
fn reads_elements_attributes_and_text() {
    let nodes = parse("<p class=\"lead\">Dear <z-field path=\"customer.name\"/>,</p>").unwrap();
    assert_eq!(nodes.len(), 1);
    let p = element(&nodes, 0);
    assert_eq!(p.name, "p");
    assert_eq!(p.attr("class").map(|a| a.value.as_str()), Some("lead"));
    assert_eq!(p.children.len(), 3);
    let field = element(&p.children, 1);
    assert_eq!(field.name, "z-field");
    assert_eq!(field.children, []);
    assert_eq!(
        field.pos,
        Pos {
            line: 1,
            column: 22
        }
    );
    assert!(matches!(&p.children[2], Node::Text { text, .. } if text == ","));
}

#[test]
fn keeps_places_across_lines() {
    let nodes = parse("<div>\n  <p\n   title=\"x\">a</p>\n</div>").unwrap();
    let div = element(&nodes, 0);
    let p = element(&div.children, 1);
    assert_eq!(p.pos, Pos { line: 2, column: 3 });
    let title = p.attr("title").unwrap();
    assert_eq!(title.pos, Pos { line: 3, column: 4 });
    assert_eq!(
        title.value_pos,
        Pos {
            line: 3,
            column: 11
        }
    );
    assert!(div.children[0].is_blank());
    assert!(!div.children[1].is_blank());
}

#[test]
fn decodes_entities_and_drops_comments() {
    let nodes = parse("<p z-if=\"total < 10 and a > b\">x</p>").unwrap();
    assert_eq!(
        element(&nodes, 0).attr("z-if").unwrap().value,
        "total < 10 and a > b"
    );
    let nodes =
        parse("<p a=\"&quot;&apos;&#106;&#x41;\">&amp;&lt;&gt;<!-- gone - here -->x</p>").unwrap();
    let p = element(&nodes, 0);
    assert_eq!(p.attr("a").unwrap().value, "\"'jA");
    assert!(
        matches!(&p.children[..], [Node::Text { text, .. }, Node::Text { text: x, .. }] if text == "&<>" && x == "x")
    );
}

#[test]
fn white_space_around_attribute_parts_is_fine() {
    let nodes = parse("<p  title = \"x\"  ></p ><br />").unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(element(&nodes, 1).name, "br");
}

#[test]
fn refuses_what_is_not_well_formed() {
    for (src, says) in [
        ("<p>", "never closed"),
        ("<p></div>", "closes <p>"),
        ("</p>", "closes no element"),
        ("<p title='x'></p>", "double quotes"),
        ("<p title></p>", "has no value"),
        ("<p title=\"x", "never closed"),
        ("<p title=\"a\"title=\"b\"></p>", "separated by white space"),
        ("<p title=\"a\" title=\"b\"></p>", "given twice"),
        ("<P></P>", "not an element name"),
        ("<p_x></p_x>", "not an element name"),
        ("<p Title=\"x\"></p>", "not an attribute name"),
        ("<p ::x=\"x\"></p>", "not an attribute name"),
        ("<p =\"x\"></p>", "expected an attribute name"),
        ("<p", "cut off"),
        ("<p></p", "cut off"),
        ("<!DOCTYPE html>", "doctype"),
        ("<![CDATA[x]]>", "doctype"),
        ("<?xml version=\"1.0\"?>", "processing instruction"),
        ("<!-- a -- b -->", "holds \"--\""),
        ("<!-- open", "never closed"),
        ("a & b", "starts no entity"),
        ("&nbsp;", "starts no entity"),
        ("&#;", "starts no entity"),
        ("&#x;", "starts no entity"),
        ("&#xZZ;", "starts no entity"),
        ("&#12345678;", "starts no entity"),
        ("&#xD800;", "starts no entity"),
        ("&averyveryverylongname;", "starts no entity"),
        ("&#0;", "no template may hold"),
        ("&#x7;", "no template may hold"),
        ("&#x202E;", "no template may hold"),
        ("a\u{7}b", "control character"),
        ("a\u{85}b", "control character"),
        ("\u{feff}<p></p>", "byte order mark"),
        ("a\u{202e}b", "bidirectional control"),
        ("a\u{2066}b", "bidirectional control"),
        ("a\u{ffff}b", "noncharacter"),
    ] {
        let p = refused(src);
        assert_eq!(p.code, Code::Markup, "{src:?}");
        assert!(p.message.contains(says), "{src:?}: {}", p.message);
        assert!(p.fix.is_some(), "{src:?} has no fix");
    }
}

#[test]
fn the_size_limit_is_exact() {
    let at = "a".repeat(MAX_TEMPLATE_BYTES);
    assert!(parse(&at).is_ok());
    let past = "a".repeat(MAX_TEMPLATE_BYTES + 1);
    let p = refused(&past);
    assert_eq!(p.pos, None);
    assert!(p.message.contains("bytes"));
}

#[test]
fn the_node_limit_is_exact() {
    let at = "<br/>".repeat(MAX_TEMPLATE_NODES);
    assert_eq!(parse(&at).unwrap().len(), MAX_TEMPLATE_NODES);
    let past = "<br/>".repeat(MAX_TEMPLATE_NODES + 1);
    assert!(refused(&past).message.contains("more than"));
    // Text runs count too.
    let mixed = "<br/>x".repeat(MAX_TEMPLATE_NODES / 2) + "<br/>";
    assert!(refused(&mixed).message.contains("more than"));
}

#[test]
fn the_depth_limit_is_exact() {
    let nest = |n: usize| "<div>".repeat(n) + &"</div>".repeat(n);
    assert!(parse(&nest(MAX_TEMPLATE_DEPTH)).is_ok());
    assert!(
        refused(&nest(MAX_TEMPLATE_DEPTH + 1))
            .message
            .contains("nested more than")
    );
    let self_closed =
        "<div>".repeat(MAX_TEMPLATE_DEPTH) + "<br/>" + &"</div>".repeat(MAX_TEMPLATE_DEPTH);
    assert!(refused(&self_closed).message.contains("nested more than"));
}

#[test]
fn names_follow_the_grammar() {
    assert!(is_name("z-field", false));
    assert!(is_name("h1", false));
    assert!(is_name(":href", true));
    assert!(!is_name(":href", false));
    assert!(!is_name("z--x", false));
    assert!(!is_name("z-", false));
    assert!(!is_name("1p", false));
    assert!(!is_name("", false));
}
