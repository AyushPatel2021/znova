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
            source: "<z-patch template=\"sales:quote_sent\"><z-after block=\"greeting\"><p>Thank you.</p></z-after></z-patch>",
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
            source: "<z-patch template=\"sales:quote_sent\"><z-replace block=\"terms\"><p><z-field path=\"customer.score\"/></p></z-replace><z-inside block=\"greeting\" at=\"first\"><z-block name=\"greeting\">x</z-block></z-inside></z-patch>",
        },
        Source::Patch {
            module: "extra",
            id: "extra:two",
            source: "<z-patch template=\"sales:quote_sent\"><z-hide block=\"terms\"/></z-patch>",
        },
        Source::Patch {
            module: "extra",
            id: "extra:three",
            source: "<z-patch template=\"sales:none\"><z-hide block=\"x\"/></z-patch>",
        },
        Source::Patch {
            module: "base",
            id: "base:four",
            source: "<z-patch template=\"sales:quote_sent\"><z-hide block=\"greeting\"/></z-patch>",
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
            source: "<z-patch template=\"base:address\"><z-after block=\"lines\"><p><z-field path=\"nothing\"/></p></z-after></z-patch>",
        },
        Source::Patch {
            module: "extra",
            id: "extra:mail",
            source: "<z-patch template=\"sales:quote_sent\"><z-after block=\"terms\"><z-columns count=\"2\"><p z-for=\"l in lines\">x</p></z-columns></z-after></z-patch>",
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
            source: "<z-patch template=\"sales:quote_sent\"><z-hide block=\"terms\"/></z-patch>",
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
