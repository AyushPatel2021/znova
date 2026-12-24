use super::*;
use crate::limits::{MAX_MERGED_DEPTH, MAX_MERGED_NODES};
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
         <z-add block=\"a\" place=\"above\"><hr/></z-add>\n\
         <z-add place=\"below\" block=\"a\"><br/></z-add>\n\
         <z-add block=\"b\" place=\"start\"><span>first</span></z-add>\n\
         <z-add block=\"b\" place=\"end\"><em>last</em></z-add>\n\
         <z-swap block=\"c\"><z-block name=\"c2\">new</z-block></z-swap>\n\
         <z-remove block=\"d\"/>\n\
         </z-patch>",
    )
    .unwrap();
    assert_eq!(patch.template, "sales:quote_sent");
    assert_eq!(patch.ops.len(), 6);
    assert_eq!(
        patch.ops.iter().map(|o| o.kind).collect::<Vec<_>>(),
        [
            OpKind::Add(Place::Above),
            OpKind::Add(Place::Below),
            OpKind::Add(Place::Start),
            OpKind::Add(Place::End),
            OpKind::Swap,
            OpKind::Remove,
        ]
    );
    assert_eq!(apply(&mut items, &patch, 1), Applied::default());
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
    let patch = parse("<z-patch template=\"m:t\"><z-remove block=\"a\"/><z-remove block=\"a\"/><z-add block=\"x\" place=\"below\"><p>y</p></z-add></z-patch>").unwrap();
    let Applied { problems, over } = apply(&mut items, &patch, 1);
    assert!(!over);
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
            "<z-patch><z-remove block=\"a\"/></z-patch>",
            Code::Block,
            "names no template",
        ),
        (
            "<z-patch template=\"quote\"><z-remove block=\"a\"/></z-patch>",
            Code::Block,
            "not <module>:<name>",
        ),
        (
            "<z-patch template=\"a:b\" id=\"x\"><z-remove block=\"a\"/></z-patch>",
            Code::Markup,
            "takes no attribute id",
        ),
        (
            "<z-patch template=\"a:b\"></z-patch>",
            Code::Block,
            "changes nothing",
        ),
        (
            "<z-patch template=\"a:b\">text<z-remove block=\"a\"/></z-patch>",
            Code::Block,
            "holds text outside",
        ),
        (
            "<z-patch template=\"a:b\"><z-move block=\"a\"/></z-patch>",
            Code::Block,
            "not a patch operation",
        ),
        (
            "<z-patch template=\"a:b\"><z-remove/></z-patch>",
            Code::Block,
            "names no block",
        ),
        (
            "<z-patch template=\"a:b\"><z-remove block=\"A\"/></z-patch>",
            Code::Block,
            "not a block name",
        ),
        (
            "<z-patch template=\"a:b\"><z-add block=\"a\" place=\"middle\"><p/></z-add></z-patch>",
            Code::Markup,
            "not above, below, start or end",
        ),
        (
            "<z-patch template=\"a:b\"><z-swap block=\"a\" place=\"end\"><p/></z-swap></z-patch>",
            Code::Markup,
            "<z-swap> takes no attribute place",
        ),
        (
            "<z-patch template=\"a:b\"><z-add block=\"a\"><p/></z-add></z-patch>",
            Code::Markup,
            "<z-add> names no place",
        ),
        (
            "<z-patch template=\"a:b\"><z-before block=\"a\"><p/></z-before></z-patch>",
            Code::Block,
            "<z-before> is not a patch operation",
        ),
        (
            "<z-patch template=\"a:b\"><z-remove block=\"a\">x</z-remove></z-patch>",
            Code::Markup,
            "<z-remove> holds content",
        ),
        (
            "<z-patch template=\"a:b\"><z-add block=\"a\" place=\"below\"/></z-patch>",
            Code::Block,
            "<z-add> adds nothing",
        ),
        (
            "<z-patch template=\"a:b\"><z-add block=\"a\" place=\"above\"><script/></z-add></z-patch>",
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

// ── Merged bounds ──

/// `levels` nested `<div>`s around the block `name` (whose `<p>x</p>` adds two levels): tree levels
/// `levels + 3`.
fn chain(levels: usize, name: &str) -> String {
    format!(
        "{}<z-block name=\"{name}\"><p>x</p></z-block>{}",
        "<div>".repeat(levels),
        "</div>".repeat(levels)
    )
}

fn add_end(block: &str, content: &str) -> Patch {
    parse(&format!(
        "<z-patch template=\"m:t\"><z-add block=\"{block}\" place=\"end\">{content}</z-add></z-patch>"
    ))
    .unwrap()
}

/// A tree `MAX_MERGED_DEPTH` deep (three patches, each inside the block the one before added), and
/// the last chain `extra` levels longer.
fn deep(extra: usize) -> (Vec<Item>, Applied) {
    let mut items = parse_template("<z-block name=\"b0\"><p>x</p></z-block>", Kind::Mail)
        .unwrap()
        .items;
    // b0 at 1; b1 at 22, deepest 24; b2 at 43, deepest 45; b3's chain reaches 43 + 18 + 3 = 64.
    for (i, (block, levels, name)) in [("b0", 20, "b1"), ("b1", 20, "b2")].iter().enumerate() {
        assert_eq!(
            apply(&mut items, &add_end(block, &chain(*levels, name)), i + 1),
            Applied::default()
        );
    }
    let last = apply(&mut items, &add_end("b2", &chain(18 + extra, "b3")), 3);
    (items, last)
}

#[test]
fn a_merged_tree_is_bounded_in_depth() {
    let (items, fits) = deep(0);
    assert_eq!(fits, Applied::default());
    assert_eq!(size(&items).depth, MAX_MERGED_DEPTH);
    let (_, over) = deep(1);
    assert!(over.over);
    assert_eq!(over.problems.len(), 1);
    let p = &over.problems[0];
    assert_eq!(p.code, Code::Block);
    assert_eq!(
        p.pos,
        Some(Pos {
            line: 1,
            column: 25
        })
    );
    assert!(
        p.message
            .contains("m:t grows to 65 levels and 71 nodes once this operation applies, past the 64 levels or 50000 nodes"),
        "{p:?}"
    );
    assert!(p.fix.is_some());
}

#[test]
fn an_operation_past_a_bound_ends_its_patch() {
    let mut items = parse_template("<z-block name=\"a\"><p>x</p></z-block>", Kind::Mail)
        .unwrap()
        .items;
    // Within one patch each operation adds inside what the one before added: b at 30 (deepest 32),
    // c at 59 (deepest 61), and d's chain reaches 59 + 5 + 3 = 67; the last operation is not applied.
    let patch = parse(&format!(
        "<z-patch template=\"m:t\"><z-add block=\"a\" place=\"end\">{}</z-add><z-add block=\"b\" place=\"start\">{}</z-add><z-add block=\"c\" place=\"end\">{}</z-add><z-remove block=\"a\"/></z-patch>",
        chain(28, "b"),
        chain(28, "c"),
        chain(5, "d")
    ))
    .unwrap();
    let applied = apply(&mut items, &patch, 1);
    assert!(applied.over);
    assert_eq!(applied.problems.len(), 1, "{:?}", applied.problems);
    assert_eq!(names(&items), ["a", "b", "c", "d"]);
}

#[test]
fn a_merged_tree_is_bounded_in_nodes() {
    // `<b>x</b>` is two nodes: each patch adds 9,998 of them inside the block, its file holding
    // 10,000 with <z-patch> and <z-add>.
    let fill = |nodes: usize| {
        let mut s = "<b>x</b>".repeat(nodes / 2);
        if nodes % 2 == 1 {
            s.push('x');
        }
        add_end("a", &s)
    };
    let grow = |last: usize| {
        let mut items = parse_template("<z-block name=\"a\"><p>x</p></z-block>", Kind::Mail)
            .unwrap()
            .items;
        for origin in 1..=5 {
            assert_eq!(apply(&mut items, &fill(9_998), origin), Applied::default());
        }
        let applied = apply(&mut items, &fill(last), 6);
        (size(&items).nodes, applied)
    };
    // 3 + 5 x 9,998 = 49,993; seven more reach the bound exactly.
    let (nodes, fits) = grow(7);
    assert_eq!((nodes, fits), (MAX_MERGED_NODES, Applied::default()));
    let (nodes, over) = grow(8);
    assert_eq!(nodes, MAX_MERGED_NODES + 1);
    assert!(over.over);
    assert!(over.problems[0].message.contains("50001 nodes"), "{over:?}");
}

#[test]
fn a_removal_counts_its_nodes_out() {
    let mut items = parse_template(
        "<z-block name=\"a\"><p>x</p></z-block><z-block name=\"b\"><p>x</p><p>y</p></z-block>",
        Kind::Mail,
    )
    .unwrap()
    .items;
    let patch = parse("<z-patch template=\"m:t\"><z-swap block=\"b\"><i>z</i></z-swap><z-remove block=\"a\"/></z-patch>").unwrap();
    assert_eq!(apply(&mut items, &patch, 1), Applied::default());
    assert_eq!(size(&items), Size { depth: 2, nodes: 2 });
    assert_eq!(size(&[]), Size::default());
}

#[test]
fn an_operation_beside_the_deepest_block_counts_from_its_level() {
    // In deep(0) b3 sits at 62 and the tree is 64 deep. Content swapped in for b3, or added above
    // it, starts at b3's own level: three levels reach 64, four reach 65.
    for op in ["z-swap block=\"b3\"", "z-add block=\"b3\" place=\"above\""] {
        let end = op.split(' ').next().unwrap_or_default();
        let patch = |levels: usize| {
            parse(&format!(
                "<z-patch template=\"m:t\"><{op}>{}</{end}></z-patch>",
                chain(levels, "s")
            ))
            .unwrap()
        };
        let (mut items, _) = deep(0);
        assert_eq!(apply(&mut items, &patch(0), 4), Applied::default(), "{op}");
        assert_eq!(size(&items).depth, MAX_MERGED_DEPTH, "{op}");
        let (mut items, _) = deep(0);
        let over = apply(&mut items, &patch(1), 4);
        assert!(over.over, "{op}");
        assert!(
            over.problems[0].message.contains("grows to 65 levels"),
            "{op}: {over:?}"
        );
    }
}

#[test]
fn nodes_a_patch_removes_make_room_for_what_it_adds() {
    let fill = |nodes: usize| {
        let mut s = "<b>x</b>".repeat(nodes / 2);
        if nodes % 2 == 1 {
            s.push('x');
        }
        s
    };
    // The block r holds five nodes; with a's three, 8 + 5 x 9,998 + 2 = MAX_MERGED_NODES.
    let at_bound = || {
        let mut items = parse_template(
            "<z-block name=\"a\"><p>x</p></z-block><z-block name=\"r\"><b>x</b><b>x</b></z-block>",
            Kind::Mail,
        )
        .unwrap()
        .items;
        for origin in 1..=5 {
            assert_eq!(
                apply(&mut items, &add_end("a", &fill(9_998)), origin),
                Applied::default()
            );
        }
        assert_eq!(
            apply(&mut items, &add_end("a", &fill(2)), 6),
            Applied::default()
        );
        assert_eq!(size(&items).nodes, MAX_MERGED_NODES);
        items
    };
    let swap = |added: usize| {
        parse(&format!(
            "<z-patch template=\"m:t\"><z-remove block=\"r\"/><z-add block=\"a\" place=\"end\">{}</z-add></z-patch>",
            fill(added)
        ))
        .unwrap()
    };
    // Five out, five in: exactly at the bound.
    let mut items = at_bound();
    assert_eq!(apply(&mut items, &swap(5), 7), Applied::default());
    assert_eq!(size(&items).nodes, MAX_MERGED_NODES);
    // Five out, six in: one past.
    let mut items = at_bound();
    let over = apply(&mut items, &swap(6), 7);
    assert!(over.over);
    assert!(over.problems[0].message.contains("50001 nodes"), "{over:?}");
}
