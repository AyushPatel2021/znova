use super::*;
use crate::limits::{MAX_LOOP_DEPTH, MAX_LOOP_LIMIT};

fn ok(src: &str, kind: Kind) -> Template {
    parse(src, kind).unwrap_or_else(|p| panic!("{src:?}: {p:?}"))
}

fn refused(src: &str, kind: Kind) -> Vec<Problem> {
    match parse(src, kind) {
        Err(p) => p,
        Ok(t) => panic!("{src:?} passed: {t:?}"),
    }
}

fn says(src: &str, kind: Kind, code: Code, text: &str) {
    let problems = refused(src, kind);
    assert!(
        problems
            .iter()
            .any(|p| p.code == code && p.message.contains(text) && p.fix.is_some()),
        "{src:?}: wanted {code} {text:?}, got {problems:?}"
    );
}

#[test]
fn the_example_mail_body_passes() {
    let t = ok(
        "<z-block name=\"greeting\"><p class=\"lead\">Dear <z-field path=\"customer.name\"/>,</p></z-block>\n<z-block name=\"quotation\">\n  <p>Please find our quotation of <z-field path=\"quoted_on\"/>.</p>\n</z-block>",
        Kind::Mail,
    );
    assert_eq!(
        t.items
            .iter()
            .filter(|i| matches!(i.node, Node::Block { .. }))
            .count(),
        2
    );
    assert!(t.partial.is_none());
}

#[test]
fn reads_every_node_kind() {
    let t = ok(
        "<z-group z-if=\"paid\"><a href=\"https://example.com\" :title=\"name(customer)\">x</a></z-group>\
         <p z-else-if=\"total > 0\">a</p><p z-else=\"\">b</p>\
         <ul><li z-for=\"line in lines\" z-limit=\"20\"><z-field value=\"money(line.amount)\"/></li><z-more>and <z-field path=\"more.count\"/> more</z-more><z-empty>none</z-empty></ul>\
         <z-rich path=\"notes\"/><z-image path=\"photo\" width=\"64\" :alt=\"customer.name\"/><z-image brand=\"logo\" alt=\"Logo\"/>\
         <z-include partial=\"base:address\" of=\"company\"/><z-include partial=\"sales:terms\"/>",
        Kind::Mail,
    );
    let kinds: Vec<&str> = t.items.iter().map(|i| i.node.element()).collect();
    assert_eq!(
        kinds,
        [
            "z-group",
            "p",
            "p",
            "ul",
            "z-rich",
            "z-image",
            "z-image",
            "z-include",
            "z-include"
        ]
    );
    assert!(matches!(t.items[0].cond, Some(Cond::If(_))));
    assert!(matches!(t.items[1].cond, Some(Cond::ElseIf(_))));
    assert!(matches!(t.items[2].cond, Some(Cond::Else)));
    let Node::Element { children, .. } = &t.items[3].node else {
        panic!("ul")
    };
    let each = children[0].each.as_ref().unwrap();
    assert_eq!(
        (each.var.as_str(), each.source.as_slice(), each.limit),
        ("line", &["lines".to_owned()][..], Some(20))
    );
    assert!(
        matches!(children[1].node, Node::More(_)) && matches!(children[2].node, Node::Empty(_))
    );
    assert!(matches!(
        &t.items[5].node,
        Node::Image {
            source: ImageSource::Path(..),
            alt: Some(_)
        }
    ));
    assert!(matches!(
        &t.items[6].node,
        Node::Image {
            source: ImageSource::BrandLogo,
            alt: None
        }
    ));
    assert!(matches!(&t.items[8].node, Node::Include { of: None, .. }));
    assert_eq!(Node::Text(String::new()).element(), "");
}

#[test]
fn a_report_layout_with_pages_passes() {
    let t = ok(
        "<z-page size=\"a4\" orientation=\"portrait\" margin=\"15\"><z-header><z-image asset=\"logo.png\" height=\"40\"/></z-header>\
         <h1 class=\"title\">Quotation</h1><table><tr z-for=\"line in lines\"><td class=\"number\"><z-field path=\"line.quantity\"/></td></tr></table>\
         <z-keep><p>x</p></z-keep><z-columns count=\"2\"><p>a</p></z-columns><z-spacer height=\"10\"/><z-break/>\
         <z-footer><z-page-number total=\"true\"/></z-footer></z-page>",
        Kind::Report,
    );
    assert_eq!(t.items.len(), 1);
}

#[test]
fn a_partial_has_one_root() {
    let t = ok(
        "\n<z-partial of=\"base:company\" public=\"true\"><p><z-field path=\"name\"/></p></z-partial>\n",
        Kind::Shared,
    );
    assert_eq!(
        t.partial,
        Some(PartialHead {
            model: "base:company".to_owned(),
            public: true
        })
    );
    let t = ok(
        "<z-partial of=\"base:company\"><p>x</p></z-partial>",
        Kind::Shared,
    );
    assert!(!t.partial.unwrap().public);
    says("<p>x</p>", Kind::Shared, Code::Markup, "root is <p>");
    says(
        "<z-partial of=\"a:b\"></z-partial><p/>",
        Kind::Shared,
        Code::Markup,
        "not one <z-partial>",
    );
    says(
        "<z-partial></z-partial>",
        Kind::Shared,
        Code::Markup,
        "names no model",
    );
    says(
        "<z-partial of=\"company\"></z-partial>",
        Kind::Shared,
        Code::Markup,
        "not a model id",
    );
    says(
        "<z-partial of=\"a:b\" public=\"yes\"></z-partial>",
        Kind::Shared,
        Code::Markup,
        "not true or false",
    );
    says(
        "<z-partial of=\"a:b\" id=\"x\"></z-partial>",
        Kind::Shared,
        Code::Markup,
        "takes no attribute id",
    );
    says(
        "<z-partial of=\"a:b\"><z-page/></z-partial>",
        Kind::Shared,
        Code::Markup,
        "holds no <z-page>",
    );
}

#[test]
fn refuses_elements_outside_the_lists() {
    for (src, kind, text) in [
        ("<script>x</script>", Kind::Mail, "templates run no script"),
        ("<style>p{}</style>", Kind::Mail, "styles live"),
        ("<iframe/>", Kind::Mail, "embed nothing"),
        ("<form/>", Kind::Report, "take no input"),
        ("<img src=\"x\"/>", Kind::Mail, "go through <z-image>"),
        ("<video/>", Kind::Mail, "not an element of a mail body"),
        (
            "<a href=\"https://x\">x</a>",
            Kind::Report,
            "a printed page has no links",
        ),
        ("<z-page/>", Kind::Mail, "not an element of a mail body"),
        (
            "<p>x</p>",
            Kind::Text,
            "not an element of a mail's text part",
        ),
        (
            "<z-image brand=\"logo\"/>",
            Kind::Text,
            "not an element of a mail's text part",
        ),
        ("<z-include partial=\"a:b\"/>", Kind::Text, "not an element"),
        ("<z-unknown/>", Kind::Report, "not an element"),
    ] {
        says(src, kind, Code::Markup, text);
    }
}

#[test]
#[allow(clippy::too_many_lines, reason = "one row per refused attribute")]
fn refuses_attributes_outside_the_lists() {
    for (src, kind, text) in [
        (
            "<p style=\"color:red\">x</p>",
            Kind::Mail,
            "style attribute is refused",
        ),
        (
            "<p onclick=\"x\">x</p>",
            Kind::Mail,
            "event attributes are refused",
        ),
        (
            "<z-field path=\"a\" onload=\"x\"/>",
            Kind::Mail,
            "event attributes are refused",
        ),
        (
            "<span src=\"x\">x</span>",
            Kind::Mail,
            "static src is refused",
        ),
        (
            "<p data-x=\"1\">x</p>",
            Kind::Mail,
            "takes no attribute data-x",
        ),
        (
            "<p href=\"https://x\">x</p>",
            Kind::Mail,
            "takes no attribute href",
        ),
        (
            "<a href=\"javascript:alert(1)\">x</a>",
            Kind::Mail,
            "not one of",
        ),
        (
            "<a href=\"&#106;avascript:alert(1)\">x</a>",
            Kind::Mail,
            "not one of",
        ),
        (
            "<a href=\"//host/x\">x</a>",
            Kind::Mail,
            "protocol-relative",
        ),
        (
            "<p class=\"Lead\">x</p>",
            Kind::Mail,
            "not a list of class names",
        ),
        (
            "<p class=\"\">x</p>",
            Kind::Mail,
            "not a list of class names",
        ),
        (
            "<p class=\"fancy\">x</p>",
            Kind::Report,
            "not a class of the brand theme",
        ),
        ("<p id=\"1x\">x</p>", Kind::Mail, "not a value it takes"),
        (
            "<p lang=\"english\">x</p>",
            Kind::Mail,
            "not a value it takes",
        ),
        ("<p dir=\"up\">x</p>", Kind::Mail, "not a value it takes"),
        (
            "<td colspan=\"0\">x</td>",
            Kind::Mail,
            "not a value it takes",
        ),
        (
            "<td rowspan=\"1001\">x</td>",
            Kind::Mail,
            "not a value it takes",
        ),
        ("<p align=\"top\">x</p>", Kind::Mail, "not a value it takes"),
        (
            "<td valign=\"left\">x</td>",
            Kind::Mail,
            "not a value it takes",
        ),
        (
            "<td width=\"wide\">x</td>",
            Kind::Mail,
            "not a value it takes",
        ),
        (
            "<z-page size=\"a3\"/>",
            Kind::Report,
            "not a value it takes",
        ),
        (
            "<z-page orientation=\"up\"/>",
            Kind::Report,
            "not a value it takes",
        ),
        (
            "<z-page margin=\"101\"/>",
            Kind::Report,
            "not a value it takes",
        ),
        (
            "<z-page-number total=\"yes\"/>",
            Kind::Report,
            "not a value it takes",
        ),
        (
            "<z-columns count=\"5\"><p/></z-columns>",
            Kind::Report,
            "not a value it takes",
        ),
        (
            "<z-spacer height=\"501\"/>",
            Kind::Report,
            "not a value it takes",
        ),
        (
            "<z-break class=\"x\"/>",
            Kind::Report,
            "takes no attribute class",
        ),
        (
            "<p :href=\"link(customer)\">x</p>",
            Kind::Mail,
            "no dynamic :href",
        ),
        ("<p :class=\"x\">x</p>", Kind::Mail, "no dynamic :class"),
        ("<z-page :title=\"x\"/>", Kind::Report, "no dynamic :title"),
        (
            "<p title=\"a\" :title=\"b\">x</p>",
            Kind::Mail,
            "given twice",
        ),
        (
            "<z-image brand=\"logo\" alt=\"a\" :alt=\"b\"/>",
            Kind::Mail,
            "given twice",
        ),
        (
            "<z-group class=\"x\">y</z-group>",
            Kind::Mail,
            "takes no attribute class",
        ),
        (
            "<z-field path=\"a\" value=\"b\"/>",
            Kind::Mail,
            "exactly one of path and value",
        ),
        ("<z-field/>", Kind::Mail, "exactly one of path and value"),
        (
            "<z-field path=\"a\">x</z-field>",
            Kind::Mail,
            "holds content",
        ),
        ("<br>x</br>", Kind::Mail, "holds content"),
        ("<z-rich/>", Kind::Mail, "needs path"),
        ("<z-block>x</z-block>", Kind::Mail, "needs name"),
        ("<z-image/>", Kind::Mail, "exactly one source"),
        (
            "<z-image path=\"a\" brand=\"logo\"/>",
            Kind::Mail,
            "exactly one source",
        ),
        ("<z-image brand=\"icon\"/>", Kind::Mail, "no brand image"),
        (
            "<z-image asset=\"logo.png\"/>",
            Kind::Mail,
            "a report's own file",
        ),
        (
            "<z-image asset=\"../etc/x.png\"/>",
            Kind::Report,
            "not a file name of assets/",
        ),
        (
            "<z-image asset=\"logo.gif\"/>",
            Kind::Report,
            "not a file name of assets/",
        ),
        (
            "<z-image brand=\"logo\" width=\"0\"/>",
            Kind::Mail,
            "not a number of pixels",
        ),
        ("<z-include/>", Kind::Mail, "names no partial"),
        (
            "<z-page><z-page/></z-page>",
            Kind::Report,
            "inside another element",
        ),
        ("<z-header/>", Kind::Report, "not directly inside <z-page>"),
        (
            "<z-page><z-footer/><z-footer/></z-page>",
            Kind::Report,
            "2 <z-footer> elements",
        ),
        ("<z-page z-if=\"a\"/>", Kind::Report, "takes no z-if"),
    ] {
        says(src, kind, Code::Markup, text);
    }
}

#[test]
fn refuses_conditions_out_of_place() {
    for (src, text) in [
        ("<p z-else=\"\">x</p>", "follows no z-if"),
        (
            "<p z-if=\"a\">x</p>text<p z-else=\"\">y</p>",
            "follows no z-if",
        ),
        ("<p z-if=\"a\" z-else=\"\">x</p>", "two conditions"),
        ("<p z-if=\"a\" z-else-if=\"b\">x</p>", "two conditions"),
        (
            "<p z-if=\"a\">x</p><p z-else=\"b\">y</p>",
            "takes no condition",
        ),
        (
            "<p z-if=\"a\" z-for=\"l in lines\" z-limit=\"2\">x</p><z-more/>",
            "both a condition and a loop",
        ),
    ] {
        says(src, Kind::Mail, Code::Markup, text);
    }
    // White space keeps a chain; a z-else after z-else-if is fine.
    ok(
        "<p z-if=\"a\">x</p>\n  <p z-else-if=\"b\">y</p>\n<p z-else=\"true\">z</p>",
        Kind::Mail,
    );
}

#[test]
fn refuses_loops_out_of_bounds() {
    for (src, kind, text) in [
        (
            "<p z-for=\"l in lines\">x</p>",
            Kind::Mail,
            "has no z-limit",
        ),
        (
            "<z-group z-for=\"l in lines\">x</z-group>",
            Kind::Text,
            "has no z-limit",
        ),
        (
            "<p z-for=\"l in lines\" z-limit=\"5\">x</p>",
            Kind::Mail,
            "not followed by <z-more>",
        ),
        (
            "<p z-for=\"l in lines\" z-limit=\"5\">x</p><p>y</p>",
            Kind::Mail,
            "not followed by <z-more>",
        ),
        (
            "<p z-for=\"l in lines\" z-limit=\"5\">x</p>text<z-more/>",
            Kind::Mail,
            "not followed by <z-more>",
        ),
        (
            "<p z-for=\"l in lines\" z-limit=\"5\">x</p>",
            Kind::Report,
            "not followed by <z-more>",
        ),
        (
            "<p z-for=\"l in lines\" z-limit=\"0\">x</p><z-more/>",
            Kind::Mail,
            "not a number from 1",
        ),
        (
            "<p z-for=\"l in lines\" z-limit=\"1001\">x</p><z-more/>",
            Kind::Mail,
            "not a number from 1",
        ),
        (
            "<p z-for=\"l in lines\" z-limit=\"05\">x</p><z-more/>",
            Kind::Mail,
            "not a number from 1",
        ),
        (
            "<p z-limit=\"5\">x</p>",
            Kind::Mail,
            "z-limit without z-for",
        ),
        (
            "<z-more>x</z-more>",
            Kind::Mail,
            "follows no loop with z-limit",
        ),
        (
            "<p z-for=\"l in lines\">x</p><z-more/>",
            Kind::Report,
            "follows no loop with z-limit",
        ),
        ("<z-empty>x</z-empty>", Kind::Report, "follows no loop"),
        ("<z-more>x</z-more>", Kind::Report, "follows no loop"),
    ] {
        says(src, kind, Code::Loop, text);
    }
    let at = format!("<p z-for=\"l in lines\" z-limit=\"{MAX_LOOP_LIMIT}\">x</p><z-more/>");
    ok(&at, Kind::Mail);
    // Report loops take every row; z-empty after a loop or its z-more.
    ok(
        "<p z-for=\"l in lines\">x</p><z-empty>none</z-empty>",
        Kind::Report,
    );
    ok(
        "<p z-for=\"l in lines\" z-limit=\"3\">x</p>\n<z-more>m</z-more>\n<z-empty>e</z-empty>",
        Kind::Mail,
    );
    let nest = |n: usize| {
        let open = (0..n)
            .map(|i| format!("<div z-for=\"l{i} in lines\">"))
            .collect::<Vec<_>>()
            .concat();
        open + &"</div>".repeat(n)
    };
    ok(&nest(MAX_LOOP_DEPTH), Kind::Report);
    says(
        &nest(MAX_LOOP_DEPTH + 1),
        Kind::Report,
        Code::Loop,
        "nested more than 3",
    );
}

#[test]
fn refuses_malformed_expressions_and_loops() {
    for (src, text) in [
        ("<p z-if=\"a +\">x</p>", "arithmetic"),
        (
            "<p z-for=\"lines\" z-limit=\"2\">x</p><z-more/>",
            "not <name> in <path>",
        ),
        (
            "<p z-for=\"l of lines\" z-limit=\"2\">x</p><z-more/>",
            "not <name> in <path>",
        ),
        (
            "<p z-for=\"L in lines\" z-limit=\"2\">x</p><z-more/>",
            "not a loop variable name",
        ),
        (
            "<p z-for=\"l in lines.\" z-limit=\"2\">x</p><z-more/>",
            "not a field path",
        ),
        ("<z-field path=\"a b\"/>", "not a field path"),
        ("<z-field value=\"eval(a)\"/>", "no template function"),
        (
            "<a href=\"https://x\" :title=\"a ==\">x</a>",
            "ends too early",
        ),
    ] {
        says(src, Kind::Mail, Code::Expr, text);
    }
    says(
        "<z-include partial=\"address\"/>",
        Kind::Mail,
        Code::Loop,
        "not <module>:<name>",
    );
}

#[test]
fn block_names_are_unique_and_snake() {
    says(
        "<z-block name=\"a\">x</z-block><div><z-block name=\"a\">y</z-block></div>",
        Kind::Mail,
        Code::Block,
        "named twice",
    );
    says(
        "<z-block name=\"Terms\">x</z-block>",
        Kind::Mail,
        Code::Block,
        "not snake_case",
    );
}

#[test]
fn kinds_and_helpers() {
    assert!(Kind::Mail.allows("a") && !Kind::Report.allows("a") && Kind::Report.allows("z-page"));
    assert!(Kind::Shared.allows("a") && Kind::Shared.allows("z-page"));
    assert!(Kind::Text.allows("z-field") && !Kind::Text.allows("z-include"));
    assert!(
        Kind::Mail.limits_loops()
            && Kind::Text.limits_loops()
            && !Kind::Report.limits_loops()
            && !Kind::Shared.limits_loops()
    );
    for k in [Kind::Mail, Kind::Text, Kind::Report, Kind::Shared] {
        assert_ne!(k.describe(), "");
    }
    assert!(
        is_asset_name("logo-2.svg")
            && is_asset_name("a.jpeg")
            && !is_asset_name("Logo.png")
            && !is_asset_name("x")
            && !is_asset_name(".png")
    );
    assert!(is_model_id("base:company") && !is_model_id("base") && !is_model_id("Base:x"));
    assert!(is_lang("pt-BR") && !is_lang("p") && !is_lang("en-"));
    assert!(in_range("1", 1, 2) && !in_range("01", 1, 2) && !in_range("3", 1, 2));
    for name in [
        "id",
        "lang",
        "dir",
        "colspan",
        "align",
        "valign",
        "width",
        "size",
        "orientation",
        "margin",
        "total",
        "count",
        "other",
    ] {
        assert_ne!(value_fix(name), "");
    }
    let mut node = Node::Field(FieldValue::Path(vec![], Pos::START));
    assert!(node.children().is_empty() && node.children_mut().is_none());
}
