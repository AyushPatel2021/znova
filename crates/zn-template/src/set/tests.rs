use super::*;
use crate::types::tests::Shop;

const CSS: &str = ".lead { font-weight: 600 }";
const BODY: &str = "<z-block name=\"greeting\"><p class=\"lead\">Dear <z-field path=\"customer.name\"/>,</p></z-block><z-block name=\"terms\"><p><z-field path=\"terms\"/></p></z-block>";

fn mail<'a>(html: &'a str, css: &'a str, text: Option<&'a str>, subject: &'a str) -> Source<'a> {
    Source::Mail {
        module: "sales",
        id: "sales:quote_sent",
        model: "sales:order",
        html,
        css,
        text,
        subject,
        data: false,
    }
}

fn report<'a>(layout: &'a str, filename: Option<&'a str>, assets: &'a [String]) -> Source<'a> {
    Source::Report {
        module: "sales",
        id: "sales:quotation",
        model: "sales:order",
        layout,
        filename,
        data: false,
        assets,
    }
}

fn findings(sources: &[Source<'_>]) -> Vec<Finding> {
    check(sources, &Shop)
}

fn has(found: &[Finding], source: usize, part: Part, code: Code, text: &str) {
    assert!(
        found.iter().any(|f| f.source == source
            && f.part == part
            && f.problem.code == code
            && f.problem.message.contains(text)),
        "wanted {source} {part:?} {code} {text:?}, got {found:?}"
    );
}

#[test]
fn a_clean_installation_has_no_finding() {
    let address = "<z-partial of=\"base:company\" public=\"true\"><p><z-field path=\"name\"/></p></z-partial>";
    let assets = vec!["logo.png".to_owned()];
    let sources = [
        Source::Partial {
            module: "base",
            id: "base:address",
            source: address,
        },
        mail(
            BODY,
            CSS,
            Some(
                "Dear <z-field path=\"customer.name\"/>,\n<z-block name=\"terms\"><z-field path=\"terms\"/></z-block>",
            ),
            "Quotation of {quoted_on}",
        ),
        report(
            "<z-page><z-image asset=\"logo.png\"/><z-include partial=\"base:address\" of=\"company\"/></z-page>",
            Some("Quotation {reference}"),
            &assets,
        ),
        Source::Patch {
            module: "extra",
            id: "extra:quote",
            source: "<z-patch template=\"sales:quote_sent\"><z-add block=\"greeting\" place=\"below\"><p>Thank you.</p></z-add></z-patch>",
        },
    ];
    assert_eq!(findings(&sources), []);
}

#[test]
fn each_part_reports_where_it_belongs() {
    let assets: Vec<String> = Vec::new();
    let sources = [
        mail(
            "<p class=\"other\"><z-field path=\"nothing\"/></p>",
            "p { position: fixed }",
            Some("<p>x</p>"),
            "Quote {nothing}",
        ),
        report(
            "<z-page><z-field path=\"nothing\"/></z-page>",
            Some("File {nothing}"),
            &assets,
        ),
        Source::Partial {
            module: "base",
            id: "base:bad",
            source: "<p>x</p>",
        },
        Source::Patch {
            module: "extra",
            id: "extra:bad",
            source: "<p>x</p>",
        },
    ];
    let found = findings(&sources);
    has(&found, 0, Part::Css, Code::Markup, "not a property");
    has(
        &found,
        0,
        Part::Html,
        Code::Expr,
        "has no field \"nothing\"",
    );
    has(
        &found,
        0,
        Part::Text,
        Code::Markup,
        "not an element of a mail's text part",
    );
    has(
        &found,
        0,
        Part::Subject,
        Code::Expr,
        "has no field \"nothing\"",
    );
    has(&found, 1, Part::Layout, Code::Expr, "has no field");
    has(&found, 1, Part::Filename, Code::Expr, "has no field");
    has(&found, 2, Part::Source, Code::Markup, "root is <p>");
    has(&found, 3, Part::Source, Code::Block, "root is <p>");
    // With no stylesheet to read, class names are not judged; with one, they are.
    assert!(
        !found
            .iter()
            .any(|f| f.problem.message.contains("class \"other\""))
    );
    let found = findings(&[mail("<p class=\"other\">x</p>", CSS, None, "Hi")]);
    has(
        &found,
        0,
        Part::Html,
        Code::Markup,
        "class \"other\" is not in the mail's stylesheet",
    );
    let found = findings(&[mail("<p class=\"other\">x</p>", "", None, "Hi")]);
    has(&found, 0, Part::Html, Code::Markup, "class \"other\"");
    let found = findings(&[mail("<p>x</p>", CSS, None, "Hi {")]);
    has(&found, 0, Part::Subject, Code::Expr, "starts no slot");
}

#[test]
fn patches_apply_in_order_and_report_at_the_patch() {
    let sources = [
        mail(BODY, CSS, None, "Hi"),
        Source::Patch {
            module: "extra",
            id: "extra:one",
            source: "<z-patch template=\"sales:quote_sent\"><z-swap block=\"terms\"><p><z-field path=\"customer.score\"/></p></z-swap><z-add block=\"greeting\" place=\"start\"><z-block name=\"greeting\">x</z-block></z-add></z-patch>",
        },
        Source::Patch {
            module: "extra",
            id: "extra:two",
            source: "<z-patch template=\"sales:quote_sent\"><z-remove block=\"terms\"/></z-patch>",
        },
        Source::Patch {
            module: "extra",
            id: "extra:three",
            source: "<z-patch template=\"sales:none\"><z-remove block=\"x\"/></z-patch>",
        },
        Source::Patch {
            module: "base",
            id: "base:four",
            source: "<z-patch template=\"sales:quote_sent\"><z-remove block=\"greeting\"/></z-patch>",
        },
    ];
    let found = findings(&sources);
    // The replaced block's content is checked as the patching module sees it: extra does not see scoring.
    has(&found, 1, Part::Source, Code::Expr, "declared by scoring");
    has(
        &found,
        1,
        Part::Source,
        Code::Block,
        "block \"greeting\" is named twice once the patches apply",
    );
    has(
        &found,
        2,
        Part::Source,
        Code::Block,
        "has no block \"terms\"",
    );
    has(
        &found,
        3,
        Part::Source,
        Code::Block,
        "no mail, report or partial sales:none",
    );
    has(
        &found,
        4,
        Part::Source,
        Code::Block,
        "does not list in depends",
    );
    assert!(!found.iter().any(|f| f.source == 0), "{found:?}");
}

#[test]
fn patches_reach_partials_and_mail_patches_fit_mail() {
    let address = "<z-partial of=\"base:company\" public=\"true\"><z-block name=\"lines\"><p><z-field path=\"name\"/></p></z-block></z-partial>";
    let sources = [
        Source::Partial {
            module: "base",
            id: "base:address",
            source: address,
        },
        mail(BODY, CSS, None, "Hi"),
        Source::Patch {
            module: "sales",
            id: "sales:address",
            source: "<z-patch template=\"base:address\"><z-add block=\"lines\" place=\"below\"><p><z-field path=\"nothing\"/></p></z-add></z-patch>",
        },
        Source::Patch {
            module: "extra",
            id: "extra:mail",
            source: "<z-patch template=\"sales:quote_sent\"><z-add block=\"terms\" place=\"below\"><z-columns count=\"2\"><p z-for=\"l in lines\">x</p></z-columns></z-add></z-patch>",
        },
    ];
    let found = findings(&sources);
    has(
        &found,
        2,
        Part::Source,
        Code::Expr,
        "base:company has no field \"nothing\"",
    );
    has(
        &found,
        3,
        Part::Source,
        Code::Markup,
        "<z-columns> is not an element of a mail body",
    );
    has(&found, 3, Part::Source, Code::Loop, "has no z-limit");
    assert!(!found.iter().any(|f| f.source < 2), "{found:?}");
}

#[test]
fn a_template_that_does_not_read_is_skipped_by_its_patches() {
    let sources = [
        mail("<p>", CSS, None, "Hi"),
        Source::Patch {
            module: "extra",
            id: "extra:one",
            source: "<z-patch template=\"sales:quote_sent\"><z-remove block=\"terms\"/></z-patch>",
        },
    ];
    let found = findings(&sources);
    has(&found, 0, Part::Html, Code::Markup, "never closed");
    assert!(!found.iter().any(|f| f.source == 1), "{found:?}");
}

#[test]
fn source_accessors() {
    let s = Source::Partial {
        module: "base",
        id: "base:x",
        source: "",
    };
    assert_eq!((s.module(), s.id()), ("base", "base:x"));
}

#[test]
fn a_partial_reported_at_its_file_is_not_reported_again_where_it_is_included() {
    let include = "<z-block name=\"a\"><z-include partial=\"base:card\" of=\"company\"/></z-block>";
    for (partial, code, text) in [
        ("<p>no root</p>", Code::Markup, "<z-partial>"),
        (
            "<z-partial of=\"base:company\" public=\"true\"><p>open</z-partial>",
            Code::Markup,
            "closes <p>",
        ),
    ] {
        let sources = [
            Source::Partial {
                module: "base",
                id: "base:card",
                source: partial,
            },
            mail(include, CSS, None, "Hi"),
        ];
        let found = findings(&sources);
        has(&found, 0, Part::Source, code, text);
        assert!(!found.iter().any(|f| f.source == 1), "{found:?}");
    }
    // Rooted at no model: the caller reports the partial's `of`; nothing here.
    let sources = [
        Source::Partial {
            module: "base",
            id: "base:card",
            source: "<z-partial of=\"base:nope\" public=\"true\"><p><z-field path=\"nope\"/></p></z-partial>",
        },
        mail(include, CSS, None, "Hi"),
    ];
    assert_eq!(findings(&sources), []);
    // An include of a partial that does not exist at all is reported.
    let found = findings(&[mail(include, CSS, None, "Hi")]);
    has(
        &found,
        0,
        Part::Html,
        Code::Loop,
        "there is no partial base:card",
    );
}

// ── Merged bounds ──

/// `levels` nested `<div>`s around the block `name` holding `inner`.
fn chain(levels: usize, name: &str, inner: &str) -> String {
    format!(
        "{}<z-block name=\"{name}\">{inner}</z-block>{}",
        "<div>".repeat(levels),
        "</div>".repeat(levels)
    )
}

/// Three patches of `template` that grow `<z-block name="b0">` at the top to `MAX_MERGED_DEPTH`
/// levels (plus `extra`), with `leaf` (one level) at the deepest point.
fn deepening(template: &str, leaf: &str, extra: usize) -> Vec<String> {
    // b1 at 22, b2 at 43, b3 at 43 + 19 + 1 = 63, the leaf at 64.
    [("b0", 20, "b1", "<p>x</p>".to_owned()), ("b1", 20, "b2", "<p>x</p>".to_owned()), ("b2", 19 + extra, "b3", leaf.to_owned())]
        .into_iter()
        .map(|(block, levels, name, inner)| {
            format!(
                "<z-patch template=\"{template}\"><z-add block=\"{block}\" place=\"end\">{}</z-add></z-patch>",
                chain(levels, name, &inner)
            )
        })
        .collect()
}

/// A mail and four partials included inside each other, each grown to `MAX_MERGED_DEPTH` with the
/// next include at its deepest point (plus `extra` levels on the mail).
fn deepest(extra: usize) -> (Vec<(String, String)>, Vec<String>) {
    let partials: Vec<(String, String)> = (1..=4)
        .map(|k| {
            (
                format!("sales:p{k}"),
                "<z-partial of=\"sales:order\"><z-block name=\"b0\"><p>x</p></z-block></z-partial>"
                    .to_owned(),
            )
        })
        .collect();
    let mut patches = deepening(
        "sales:quote_sent",
        "<z-include partial=\"sales:p1\"/>",
        extra,
    );
    for k in 1..=4 {
        let leaf = if k < 4 {
            format!("<z-include partial=\"sales:p{}\"/>", k + 1)
        } else {
            "<z-field path=\"terms\"/>".to_owned()
        };
        patches.extend(deepening(&format!("sales:p{k}"), &leaf, 0));
    }
    (partials, patches)
}

fn deepest_sources<'a>(partials: &'a [(String, String)], patches: &'a [String]) -> Vec<Source<'a>> {
    let mut sources: Vec<Source<'a>> = partials
        .iter()
        .map(|(id, source)| Source::Partial {
            module: "sales",
            id,
            source,
        })
        .collect();
    sources.push(mail(
        "<z-block name=\"b0\"><p>x</p></z-block>",
        CSS,
        None,
        "Hi",
    ));
    sources.extend(patches.iter().map(|source| Source::Patch {
        module: "sales",
        id: "sales:deeper",
        source,
    }));
    sources
}

#[test]
fn the_deepest_merged_trees_check_and_drop_on_the_default_stack() {
    // Runs on the test harness's own thread (2 MiB by default): every walk of five trees of
    // MAX_MERGED_DEPTH levels, through four includes, and their drop.
    let (partials, patches) = deepest(0);
    let sources = deepest_sources(&partials, &patches);
    assert_eq!(findings(&sources), []);
    // The walk reaches the deepest leaf: an unknown field there is reported at p4's last patch.
    let (partials, mut patches) = deepest(0);
    let last = patches.len() - 1;
    patches[last] = patches[last].replace("path=\"terms\"", "path=\"nothing\"");
    let found = findings(&deepest_sources(&partials, &patches));
    assert_eq!(found.len(), 1, "{found:?}");
    has(
        &found,
        19,
        Part::Source,
        Code::Expr,
        "has no field \"nothing\"",
    );
}

#[test]
fn a_patch_that_grows_a_tree_past_a_bound_is_refused_there() {
    let (partials, patches) = deepest(1);
    let mut sources = deepest_sources(&partials, &patches);
    // The mail's third patch (source 7) crosses; a later patch of it is not applied, and the mail is
    // not checked further (its unknown field is not reported).
    sources.push(Source::Patch {
        module: "sales",
        id: "sales:later",
        source: "<z-patch template=\"sales:quote_sent\"><z-add block=\"b0\" place=\"end\"><z-field path=\"nothing\"/></z-add></z-patch>",
    });
    let found = findings(&sources);
    assert_eq!(found.len(), 1, "{found:?}");
    has(
        &found,
        7,
        Part::Source,
        Code::Block,
        "sales:quote_sent grows to 65 levels",
    );
    // A partial grown past a bound is reported at its patch, and an include of it is not reported.
    let (mut partials, mut patches) = deepest(0);
    partials.truncate(1);
    patches.truncate(6);
    patches[5] = deepening("sales:p1", "<z-field path=\"terms\"/>", 1).remove(2);
    let found = findings(&deepest_sources(&partials, &patches));
    assert_eq!(found.len(), 1, "{found:?}");
    has(
        &found,
        7,
        Part::Source,
        Code::Block,
        "sales:p1 grows to 65 levels",
    );
}
