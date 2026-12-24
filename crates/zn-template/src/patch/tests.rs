use super::*;
use crate::tree::{Kind, parse as parse_template};

fn names(items: &[Item]) -> Vec<String> {
    block_names(items)
}

fn top(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match &i.node {
            Node::Block { name, .. } => Some(name.clone()),
            Node::Element { name, .. } => Some((*name).to_owned()),
            _ => None,
        })
        .collect()
}

fn refused(src: &str) -> Vec<Problem> {
    match parse(src) {
        Err(p) => p,
        Ok(p) => panic!("{src:?} passed: {p:?}"),
    }
}

#[test]
fn reads_and_applies_every_operation() {
    let mut items = parse_template("<z-block name=\"a\"><p>a</p></z-block><z-block name=\"b\"><p>b</p></z-block><z-block name=\"c\">c</z-block><div><z-block name=\"d\">d</z-block></div>", Kind::Mail).unwrap().items;
    let patch = parse(
        "<z-patch template=\"sales:quote_sent\">\n\
         <z-before block=\"a\"><hr/></z-before>\n\
         <z-after block=\"a\"><br/></z-after>\n\
         <z-inside block=\"b\" at=\"first\"><span>first</span></z-inside>\n\
         <z-inside block=\"b\"><em>last</em></z-inside>\n\
         <z-replace block=\"c\"><z-block name=\"c2\">new</z-block></z-replace>\n\
         <z-hide block=\"d\"/>\n\
         </z-patch>",
    )
    .unwrap();
    assert_eq!(patch.template, "sales:quote_sent");
    assert_eq!(patch.ops.len(), 6);
    assert_eq!(patch.ops[2].kind, OpKind::Inside { first: true });
    assert_eq!(patch.ops[3].kind, OpKind::Inside { first: false });
    assert_eq!(apply(&mut items, &patch, 1), []);
    assert_eq!(top(&items), ["hr", "a", "br", "b", "c2", "div"]);
    assert_eq!(names(&items), ["a", "b", "c2"]);
    let Node::Block { children, .. } = &items[3].node else {
        panic!("b")
    };
    assert_eq!(top(children), ["span", "p", "em"]);
    assert_eq!(items[0].origin, 1);
    assert_eq!(items[1].origin, 0);
    assert_eq!(children[0].origin, 1);
}

#[test]
fn a_missing_block_is_refused_and_the_rest_applies() {
    let mut items = parse_template("<z-block name=\"a\">a</z-block>", Kind::Mail)
        .unwrap()
        .items;
    let patch = parse("<z-patch template=\"m:t\"><z-hide block=\"a\"/><z-hide block=\"a\"/><z-after block=\"x\"><p>y</p></z-after></z-patch>").unwrap();
    let problems = apply(&mut items, &patch, 1);
    assert_eq!(problems.len(), 2);
    assert!(
        problems
            .iter()
            .all(|p| p.code == Code::Block && p.message.contains("has no block"))
    );
    assert_eq!(items, []);
}

#[test]
fn refuses_malformed_patches() {
    for (src, code, text) in [
        ("<p>x</p>", Code::Block, "root is <p>"),
        ("", Code::Block, "not one <z-patch>"),
        (
            "<z-patch template=\"a:b\"/><p/>",
            Code::Block,
            "not one <z-patch>",
        ),
        (
            "<z-patch><z-hide block=\"a\"/></z-patch>",
            Code::Block,
            "names no template",
        ),
        (
            "<z-patch template=\"quote\"><z-hide block=\"a\"/></z-patch>",
            Code::Block,
            "not <module>:<name>",
        ),
        (
            "<z-patch template=\"a:b\" id=\"x\"><z-hide block=\"a\"/></z-patch>",
            Code::Markup,
            "takes no attribute id",
        ),
        (
            "<z-patch template=\"a:b\"></z-patch>",
            Code::Block,
            "changes nothing",
        ),
        (
            "<z-patch template=\"a:b\">text<z-hide block=\"a\"/></z-patch>",
            Code::Block,
            "holds text outside",
        ),
        (
            "<z-patch template=\"a:b\"><z-move block=\"a\"/></z-patch>",
            Code::Block,
            "not a patch operation",
        ),
        (
            "<z-patch template=\"a:b\"><z-hide/></z-patch>",
            Code::Block,
            "names no block",
        ),
        (
            "<z-patch template=\"a:b\"><z-hide block=\"A\"/></z-patch>",
            Code::Block,
            "not a block name",
        ),
        (
            "<z-patch template=\"a:b\"><z-inside block=\"a\" at=\"middle\"><p/></z-inside></z-patch>",
            Code::Markup,
            "not first or last",
        ),
        (
            "<z-patch template=\"a:b\"><z-after block=\"a\" at=\"first\"><p/></z-after></z-patch>",
            Code::Markup,
            "takes no attribute at",
        ),
        (
            "<z-patch template=\"a:b\"><z-hide block=\"a\">x</z-hide></z-patch>",
            Code::Markup,
            "holds content",
        ),
        (
            "<z-patch template=\"a:b\"><z-after block=\"a\"/></z-patch>",
            Code::Block,
            "adds nothing",
        ),
        (
            "<z-patch template=\"a:b\"><z-after block=\"a\"><script/></z-after></z-patch>",
            Code::Markup,
            "run no script",
        ),
        ("<z-patch template=\"a:b\"", Code::Markup, "cut off"),
    ] {
        let problems = refused(src);
        assert!(
            problems
                .iter()
                .any(|p| p.code == code && p.message.contains(text) && p.fix.is_some()),
            "{src:?}: {problems:?}"
        );
    }
}
