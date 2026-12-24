use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::limits::{MAX_PATH_STEPS, MAX_TEMPLATE_PATHS};
use crate::tree::{self, Kind, Template};

/// A small installation: orders with lines, contacts and companies.
pub(crate) struct Shop;

pub(crate) fn kind_of(model: &str, name: &str) -> Option<(FieldKind, bool)> {
    let r = |m: &str| FieldKind::Ref(m.to_owned());
    let many = |m: &str| FieldKind::Many(m.to_owned());
    let state = FieldKind::Enum(vec!["draft".to_owned(), "sent".to_owned()]);
    let table: Vec<(&str, &str, FieldKind, bool)> = vec![
        ("sales:order", "customer", r("contacts:contact"), false),
        ("sales:order", "quoted_on", FieldKind::Date, false),
        ("sales:order", "confirmed_at", FieldKind::Datetime, false),
        ("sales:order", "total", FieldKind::Money, false),
        ("sales:order", "rate", FieldKind::Decimal, false),
        ("sales:order", "count", FieldKind::Int, false),
        ("sales:order", "terms", FieldKind::Text, false),
        ("sales:order", "reference", FieldKind::Text, false),
        ("sales:order", "lines", many("sales:line"), false),
        ("sales:order", "state", state, false),
        ("sales:order", "paid", FieldKind::Bool, false),
        ("sales:order", "notes", FieldKind::Rich, false),
        ("sales:order", "photo", FieldKind::File, false),
        ("sales:order", "token", FieldKind::Text, true),
        ("sales:order", "meta", FieldKind::Json, false),
        ("sales:order", "company", r("base:company"), false),
        ("sales:order", "vault", r("sales:vault"), true),
        ("sales:line", "product", FieldKind::Text, false),
        ("sales:line", "description", FieldKind::Text, false),
        ("sales:line", "quantity", FieldKind::Decimal, false),
        ("sales:line", "amount", FieldKind::Money, false),
        ("sales:line", "order", r("sales:order"), false),
        ("sales:line", "parts", many("sales:part"), false),
        ("sales:part", "name", FieldKind::Text, false),
        ("sales:part", "parts", many("sales:part"), false),
        ("contacts:contact", "name", FieldKind::Text, false),
        ("contacts:contact", "email", FieldKind::Text, false),
        ("contacts:contact", "company", r("base:company"), false),
        ("base:company", "name", FieldKind::Text, false),
        ("base:company", "parent", r("base:company"), false),
        ("sales:product", "name", FieldKind::Text, false),
        ("sales:product", "brand", r("base:company"), false),
    ];
    // Every model of the table has its system column `id`.
    if name == "id" && table.iter().any(|(m, ..)| *m == model) {
        return Some((FieldKind::Int, false));
    }
    table
        .into_iter()
        .find(|(m, n, _, _)| *m == model && *n == name)
        .map(|(_, _, kind, secret)| (kind, secret))
}

impl Schema for Shop {
    fn field(&self, viewer: &str, model: &str, name: &str) -> Lookup {
        if model == "broken:x" {
            return Lookup::Broken;
        }
        if model == "contacts:contact" && name == "score" {
            return if self.sees(viewer, "scoring") {
                Lookup::Found(FieldType {
                    kind: FieldKind::Int,
                    secret: false,
                })
            } else {
                Lookup::Hidden {
                    owner: "scoring".to_owned(),
                }
            };
        }
        match kind_of(model, name) {
            Some((kind, secret)) => Lookup::Found(FieldType { kind, secret }),
            None => Lookup::Missing {
                fields: "a, b".to_owned(),
            },
        }
    }

    fn sees(&self, viewer: &str, owner: &str) -> bool {
        viewer == owner
            || matches!(
                (viewer, owner),
                ("sales", "base" | "contacts") | ("contacts", "base") | ("extra", "sales" | "base")
            )
    }
}

fn template(src: &str, kind: Kind) -> Template {
    tree::parse(src, kind).unwrap_or_else(|p| panic!("{src:?}: {p:?}"))
}

fn partial(src: &str) -> Template {
    template(src, Kind::Shared)
}

struct Fixture {
    partials: Vec<(String, String, Template)>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            partials: vec![
                (
                    "base:address".to_owned(),
                    "base".to_owned(),
                    partial(
                        "<z-partial of=\"base:company\" public=\"true\"><p><z-field path=\"name\"/></p></z-partial>",
                    ),
                ),
                (
                    "base:private".to_owned(),
                    "base".to_owned(),
                    partial("<z-partial of=\"base:company\"><p>x</p></z-partial>"),
                ),
                (
                    "sales:lines".to_owned(),
                    "sales".to_owned(),
                    partial(
                        "<z-partial of=\"sales:order\"><table><tr z-for=\"line in lines\"><td><z-field path=\"line.amount\"/></td></tr></table></z-partial>",
                    ),
                ),
                (
                    "sales:limited".to_owned(),
                    "sales".to_owned(),
                    partial(
                        "<z-partial of=\"sales:order\"><p z-for=\"l in lines\" z-limit=\"500\"><z-include partial=\"sales:parts\" of=\"l\"/></p><z-more/></z-partial>",
                    ),
                ),
                (
                    "sales:parts".to_owned(),
                    "sales".to_owned(),
                    partial(
                        "<z-partial of=\"sales:line\"><span z-for=\"p in parts\" z-limit=\"50\">x</span><z-more/></z-partial>",
                    ),
                ),
                (
                    "sales:link".to_owned(),
                    "sales".to_owned(),
                    partial(
                        "<z-partial of=\"sales:order\"><a href=\"https://example.com\">x</a></z-partial>",
                    ),
                ),
                (
                    "sales:self".to_owned(),
                    "sales".to_owned(),
                    partial(
                        "<z-partial of=\"sales:order\"><z-include partial=\"sales:self\"/></z-partial>",
                    ),
                ),
                (
                    "sales:d1".to_owned(),
                    "sales".to_owned(),
                    partial(
                        "<z-partial of=\"sales:order\"><z-include partial=\"sales:d2\"/></z-partial>",
                    ),
                ),
                (
                    "sales:d2".to_owned(),
                    "sales".to_owned(),
                    partial(
                        "<z-partial of=\"sales:order\"><z-include partial=\"sales:d3\"/></z-partial>",
                    ),
                ),
                (
                    "sales:d3".to_owned(),
                    "sales".to_owned(),
                    partial(
                        "<z-partial of=\"sales:order\"><z-include partial=\"sales:d4\"/></z-partial>",
                    ),
                ),
                (
                    "sales:d4".to_owned(),
                    "sales".to_owned(),
                    partial(
                        "<z-partial of=\"sales:order\"><z-include partial=\"sales:d5\"/></z-partial>",
                    ),
                ),
                (
                    "sales:d5".to_owned(),
                    "sales".to_owned(),
                    partial("<z-partial of=\"sales:order\"><p>x</p></z-partial>"),
                ),
            ],
        }
    }

    fn check(&self, src: &str, kind: Kind, data: bool) -> (Vec<Located>, BTreeSet<String>) {
        let t = template(src, kind);
        let partials: BTreeMap<String, PartialRef<'_>> = self
            .partials
            .iter()
            .map(|(id, module, t)| {
                (
                    id.clone(),
                    PartialRef {
                        module,
                        head: t.partial.as_ref().unwrap_or_else(|| panic!("{id}")),
                        items: &t.items,
                    },
                )
            })
            .collect();
        let assets = vec!["logo.png".to_owned()];
        let ctx = Ctx {
            schema: &Shop,
            kind,
            model: "sales:order",
            data,
            viewers: &["sales"],
            partials: &partials,
            broken: &BTreeSet::new(),
            assets: (kind == Kind::Report).then_some(assets.as_slice()),
        };
        check(&t.items, &ctx)
    }
}

fn passes(src: &str, kind: Kind) -> BTreeSet<String> {
    let (problems, paths) = Fixture::new().check(src, kind, true);
    assert!(problems.is_empty(), "{src:?}: {problems:?}");
    paths
}

fn says(src: &str, kind: Kind, code: Code, text: &str) {
    let (problems, _) = Fixture::new().check(src, kind, false);
    assert!(
        problems.iter().any(|l| l.problem.code == code
            && l.problem.message.contains(text)
            && l.problem.fix.is_some()),
        "{src:?}: wanted {code} {text:?}, got {problems:?}"
    );
}

#[test]
fn the_example_mail_body_types() {
    let paths = passes(
        "<z-block name=\"greeting\"><p>Dear <z-field path=\"customer.name\"/>,</p></z-block>\
         <p>Of <z-field path=\"quoted_on\"/>: <z-field path=\"total\"/></p><p><z-field path=\"terms\"/></p>",
        Kind::Mail,
    );
    assert_eq!(
        paths.into_iter().collect::<Vec<_>>(),
        ["customer.name", "quoted_on", "terms", "total"]
    );
}

#[test]
fn every_function_and_root_types() {
    passes(
        "<p z-if=\"paid and not empty(terms) or state == 'sent' or total > 0 or quoted_on <= confirmed_at\">\
         <z-field value=\"money(total)\"/><z-field value=\"number(rate, 2)\"/><z-field value=\"percent(count)\"/>\
         <z-field value=\"date(quoted_on, 'long')\"/><z-field value=\"date(confirmed_at)\"/><z-field value=\"datetime(confirmed_at, 'short')\"/>\
         <z-field value=\"time(confirmed_at)\"/><z-field value=\"label(state)\"/><z-field value=\"name(customer)\"/>\
         <z-field value=\"t('quote.thanks', count)\"/><z-field value=\"t('x')\"/><z-field value=\"count(lines)\"/><z-field value=\"upper(terms)\"/>\
         <z-field value=\"lower(customer.name)\"/><z-field value=\"truncate(terms, 80)\"/><z-field value=\"link(customer)\"/>\
         <z-field value=\"terms ?? 'none'\"/><z-field value=\"total ?? 0\"/><z-field value=\"customer.company.parent.name\"/>\
         <z-field path=\"recipient.name\"/><z-field path=\"recipient.language\"/><z-field path=\"doc.printed_at\"/>\
         <z-field path=\"brand.color\"/><z-field value=\"data.anything.at.all\"/><z-field path=\"state\"/><z-field path=\"paid\"/>\
         <z-field path=\"customer\"/></p><a :href=\"link(customer)\" :title=\"customer.name\">x</a>\
         <z-image path=\"photo\" :alt=\"terms\"/><z-image brand=\"logo\"/><z-rich path=\"notes\"/>\
         <p z-if=\"data.show\">x</p><p z-if=\"terms == null\">y</p><p z-if=\"customer == customer\">z</p>",
        Kind::Mail,
    );
}

#[test]
fn loops_scope_their_variables() {
    let paths = passes(
        "<table><tr z-for=\"line in lines\" z-limit=\"100\"><td><z-field value=\"loop.number\"/></td><td z-if=\"loop.first or loop.last\"><z-field path=\"line.amount\"/></td>\
         <td><span z-for=\"p in line.parts\" z-limit=\"10\"><z-field path=\"p.name\"/><span z-for=\"q in p.parts\" z-limit=\"10\"><z-field path=\"q.name\"/></span><z-more/></span><z-more/></td>\
         <td><z-field value=\"name(line)\"/> <z-field value=\"link(line.order)\"/></td></tr>\
         <z-more>and <z-field path=\"more.count\"/> more</z-more><z-empty>none</z-empty></table>\
         <p z-for=\"row in data.rows\" z-limit=\"5\"><z-field value=\"row.x\"/></p><z-more/>",
        Kind::Mail,
    );
    assert!(
        paths.contains("lines.amount")
            && paths.contains("lines.parts.name")
            && paths.contains("lines.parts.parts.name"),
        "{paths:?}"
    );
}

#[test]
fn refuses_paths() {
    for (src, text) in [
        ("<z-field path=\"nothing\"/>", "has no field \"nothing\""),
        (
            "<z-field path=\"customer.nothing\"/>",
            "contacts:contact has no field",
        ),
        ("<z-field path=\"token\"/>", "is secret"),
        ("<z-field path=\"vault.x\"/>", "is secret"),
        ("<z-field path=\"customer.score\"/>", "declared by scoring"),
        ("<z-field path=\"terms.x\"/>", "not a relation"),
        ("<z-field path=\"lines.amount\"/>", "is a list"),
        (
            "<z-field path=\"customer.company.parent.parent.name\"/>",
            "chains 5 fields",
        ),
        (
            "<z-field path=\"loop.number\"/>",
            "only known inside a loop",
        ),
        (
            "<z-field path=\"more.count\"/>",
            "only known inside <z-more>",
        ),
        ("<z-field path=\"data.x\"/>", "has a data function"),
        ("<z-field path=\"brand.logo.x\"/>", "not one of brand.logo"),
        ("<z-field path=\"brand.font\"/>", "brand has no \"font\""),
        ("<z-field path=\"recipient\"/>", "not one of recipient.name"),
        ("<z-field path=\"doc.date\"/>", "doc has no"),
        (
            "<p z-for=\"l in lines\" z-limit=\"2\"><z-field path=\"loop.index\"/></p><z-more/>",
            "loop has no",
        ),
        (
            "<p z-for=\"l in lines\" z-limit=\"2\"><z-field path=\"l.nothing\"/></p><z-more/>",
            "sales:line has no field",
        ),
    ] {
        says(src, Kind::Mail, Code::Expr, text);
    }
    // A broken model is reported where it is declared, not here.
    let f = Fixture::new();
    let t = template("<z-field path=\"x.b\"/>", Kind::Mail);
    let partials = BTreeMap::new();
    let ctx = Ctx {
        schema: &Shop,
        kind: Kind::Mail,
        model: "broken:x",
        data: false,
        viewers: &["sales"],
        partials: &partials,
        broken: &BTreeSet::new(),
        assets: None,
    };
    assert_eq!(check(&t.items, &ctx).0, []);
    drop(f);
}

#[test]
fn refuses_what_a_value_cannot_be() {
    for (src, text) in [
        ("<z-field path=\"lines\"/>", "z-field cannot write"),
        ("<z-field path=\"photo\"/>", "z-field cannot write"),
        ("<z-field path=\"notes\"/>", "z-field cannot write"),
        ("<z-field path=\"meta\"/>", "z-field cannot write"),
        ("<z-field value=\"null\"/>", "z-field cannot write"),
        (
            "<p z-for=\"l in lines\" z-limit=\"2\"><z-field value=\"l\"/></p><z-more/>",
            "z-field cannot write",
        ),
        ("<z-rich path=\"terms\"/>", "not rich text"),
        ("<z-image path=\"terms\"/>", "not a file"),
        ("<p z-if=\"terms\">x</p>", "not a boolean"),
        ("<p z-if=\"not terms\">x</p>", "not applies to text"),
        ("<p z-if=\"paid and terms\">x</p>", "join conditions"),
        (
            "<p z-if=\"total == 'x'\">x</p>",
            "it compares money with text",
        ),
        ("<p z-if=\"terms > 'a'\">x</p>", "text has no order"),
        ("<p z-if=\"paid < paid\">x</p>", "a boolean has no order"),
        ("<p z-if=\"total < null\">x</p>", "null has no order"),
        ("<p z-if=\"state == 'paid'\">x</p>", "no value \"paid\""),
        ("<p z-if=\"'paid' == state\">x</p>", "no value \"paid\""),
        ("<p z-if=\"meta == meta\">x</p>", "it compares JSON"),
        ("<p z-if=\"customer == company\">x</p>", "it compares"),
        (
            "<z-field value=\"null ?? terms\"/>",
            "always takes the fallback",
        ),
        (
            "<z-field value=\"terms ?? 0\"/>",
            "the fallback is an integer",
        ),
        ("<a :href=\"total\">x</a>", ":href is money"),
        (
            "<z-image brand=\"logo\" :alt=\"paid\"/>",
            ":alt is a boolean",
        ),
        (
            "<p z-for=\"l in terms\" z-limit=\"2\">x</p><z-more/>",
            "not a relation or a data list",
        ),
        (
            "<p z-for=\"l in customer\" z-limit=\"2\">x</p><z-more/>",
            "not a relation or a data list",
        ),
        (
            "<p z-for=\"data in lines\" z-limit=\"2\">x</p><z-more/>",
            "hides the root data",
        ),
        (
            "<p z-for=\"terms in lines\" z-limit=\"2\">x</p><z-more/>",
            "hides the field terms",
        ),
        (
            "<p z-for=\"l in lines\" z-limit=\"2\"><b z-for=\"l in l.parts\" z-limit=\"2\">x</b><z-more/></p><z-more/>",
            "already a loop variable",
        ),
    ] {
        says(src, Kind::Mail, Code::Expr, text);
    }
}

#[test]
fn refuses_function_arguments() {
    for (src, text) in [
        ("money(rate)", "money() takes money"),
        ("number(terms)", "an integer or a decimal"),
        ("number(rate, 13)", "second argument"),
        ("number(rate, 'two')", "second argument"),
        ("percent(total)", "an integer or a decimal"),
        ("date(terms)", "a date or a date and time"),
        ("date(quoted_on, 'longer')", "second argument"),
        ("datetime(quoted_on)", "a date and time"),
        ("time(quoted_on)", "a date and time"),
        ("label(terms)", "an enum"),
        ("name(terms)", "a reference"),
        ("link(total)", "a reference"),
        ("t(terms)", "catalog key as a literal"),
        ("t('Bad Key')", "catalog key"),
        ("t('x', terms)", "second argument"),
        ("count(total)", "a list field"),
        ("count(count(lines))", "a list field"),
        ("upper(total)", "takes text"),
        ("truncate(terms, 0)", "second argument"),
        ("truncate(terms)", "takes 2 arguments"),
        ("money()", "takes one argument"),
        ("number(rate, 1, 2)", "takes 1 or 2 arguments"),
    ] {
        says(
            &format!("<z-field value=\"{src}\"/>"),
            Kind::Mail,
            Code::Expr,
            text,
        );
    }
    // A data value fits every argument.
    passes(
        "<z-field value=\"money(data.a)\"/><z-field value=\"label(data.b)\"/><z-field value=\"count(data.c)\"/>",
        Kind::Mail,
    );
}

#[test]
fn loops_are_bounded_across_nesting_and_includes() {
    says(
        "<p z-for=\"a in lines\" z-limit=\"100\"><b z-for=\"b in a.parts\" z-limit=\"101\">x</b><z-more/></p><z-more/>",
        Kind::Mail,
        Code::Loop,
        "multiply to 10100",
    );
    passes(
        "<p z-for=\"a in lines\" z-limit=\"100\"><b z-for=\"b in a.parts\" z-limit=\"100\">x</b><z-more/></p><z-more/>",
        Kind::Mail,
    );
    // 500 x 50 = 25,000 rows through two includes.
    says(
        "<z-include partial=\"sales:limited\"/>",
        Kind::Mail,
        Code::Loop,
        "through the partial sales:limited: line 1",
    );
    says(
        "<p z-for=\"a in lines\" z-limit=\"2\"><z-include partial=\"sales:lines\" of=\"a.order\"/></p><z-more/>",
        Kind::Mail,
        Code::Loop,
        "has no z-limit",
    );
    // Report loops take every row; four loops deep through an include are refused.
    passes(
        "<table><tr z-for=\"a in lines\"><td><z-include partial=\"sales:lines\" of=\"a.order\"/></td></tr></table>",
        Kind::Report,
    );
    says(
        "<div z-for=\"a in lines\"><div z-for=\"b in a.parts\"><div z-for=\"c in b.parts\"><z-include partial=\"sales:lines\" of=\"c.name\"/></div></div></div>",
        Kind::Report,
        Code::Loop,
        "not a reference to sales:order",
    );
    says(
        "<div z-for=\"a in lines\"><div z-for=\"b in a.parts\"><div z-for=\"c in data.x\"><z-include partial=\"sales:lines\" of=\"a.order\"/></div></div></div>",
        Kind::Report,
        Code::Loop,
        "nested more than 3 deep",
    );
}

#[test]
fn includes_are_checked() {
    passes(
        "<z-include partial=\"base:address\" of=\"company\"/><z-include partial=\"base:address\" of=\"customer.company\"/>",
        Kind::Mail,
    );
    passes(
        "<div z-for=\"l in lines\" z-limit=\"3\"><z-include partial=\"sales:parts\" of=\"l\"/></div><z-more/>",
        Kind::Mail,
    );
    // sales:d2 to sales:d5: includes nested exactly MAX_INCLUDE_DEPTH deep.
    passes("<z-include partial=\"sales:d2\"/>", Kind::Mail);
    for (src, text) in [
        ("<z-include partial=\"base:none\"/>", "no partial base:none"),
        (
            "<z-include partial=\"base:private\" of=\"company\"/>",
            "private to base",
        ),
        (
            "<z-include partial=\"base:address\"/>",
            "rooted at base:company, and it is bound to sales:order",
        ),
        ("<z-include partial=\"sales:self\"/>", "includes itself"),
        (
            "<z-include partial=\"sales:d1\"/>",
            "nested more than 4 deep",
        ),
    ] {
        says(src, Kind::Mail, Code::Loop, text);
    }
    says(
        "<z-include partial=\"sales:link\"/>",
        Kind::Report,
        Code::Markup,
        "a printed page has no links",
    );
    says(
        "<z-include partial=\"base:address\" of=\"terms\"/>",
        Kind::Mail,
        Code::Loop,
        "not a reference to base:company",
    );
    says(
        "<z-include partial=\"base:address\" of=\"nothing\"/>",
        Kind::Mail,
        Code::Expr,
        "has no field",
    );
}

#[test]
fn assets_belong_to_the_report() {
    passes("<z-image asset=\"logo.png\"/>", Kind::Report);
    says(
        "<z-image asset=\"other.png\"/>",
        Kind::Report,
        Code::Report,
        "no asset \"other.png\"",
    );
}

#[test]
fn shared_content_fits_its_kind_when_it_lands() {
    // A patch or a partial is read as shared; checked as a mail it needs limits and loses report elements.
    let shared = tree::parse(
        "<z-partial of=\"sales:order\"><z-columns count=\"2\"><p z-for=\"l in lines\">x</p></z-columns><z-image brand=\"logo\"/><z-include partial=\"base:address\" of=\"company\"/></z-partial>",
        Kind::Shared,
    );
    let shared = shared.unwrap_or_else(|p| panic!("{p:?}"));
    let partials = BTreeMap::new();
    let ctx = Ctx {
        schema: &Shop,
        kind: Kind::Text,
        model: "sales:order",
        data: false,
        viewers: &["sales"],
        partials: &partials,
        broken: &BTreeSet::new(),
        assets: None,
    };
    let (problems, _) = check(&shared.items, &ctx);
    let texts: Vec<&str> = problems
        .iter()
        .map(|l| l.problem.message.as_str())
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("<z-columns> is not an element of a mail's text part")),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("has no z-limit")),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("<z-image> is not an element")),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("<z-include> is not an element")),
        "{texts:?}"
    );
}

#[test]
fn the_path_limits_are_exact() {
    struct Wide;
    impl Schema for Wide {
        fn field(&self, _: &str, _: &str, _: &str) -> Lookup {
            Lookup::Found(FieldType {
                kind: FieldKind::Text,
                secret: false,
            })
        }
        fn sees(&self, _: &str, _: &str) -> bool {
            true
        }
    }
    assert_eq!(MAX_PATH_STEPS, 4);
    passes(
        "<z-field path=\"customer.company.parent.name\"/>",
        Kind::Mail,
    );
    // Distinct paths: at the limit and one past it, through loop rows of a data list so nothing else counts.
    let many = |n: usize| -> String {
        (0..n)
            .map(|i| format!("<z-field path=\"x{i}\"/>"))
            .collect::<Vec<_>>()
            .concat()
    };
    let partials = BTreeMap::new();
    let ctx = Ctx {
        schema: &Wide,
        kind: Kind::Report,
        model: "a:b",
        data: false,
        viewers: &["a"],
        partials: &partials,
        broken: &BTreeSet::new(),
        assets: None,
    };
    let at = template(&many(MAX_TEMPLATE_PATHS), Kind::Report);
    let (problems, paths) = check(&at.items, &ctx);
    assert!(problems.is_empty() && paths.len() == MAX_TEMPLATE_PATHS);
    let past = template(&many(MAX_TEMPLATE_PATHS + 1), Kind::Report);
    let (problems, _) = check(&past.items, &ctx);
    assert!(
        problems
            .iter()
            .any(|l| l.problem.message.contains("257 field paths")),
        "{problems:?}"
    );
}

#[test]
fn helpers() {
    for f in crate::expr::Func::ALL {
        let (min, max, usage) = signature(f);
        assert!(min <= max && usage.starts_with(f.name()));
    }
    assert_eq!(arity(1, 1), "one argument");
    assert_eq!(arity(2, 2), "2 arguments");
    assert_eq!(arity(1, 2), "1 or 2 arguments");
    assert!(is_key("a.b_c") && !is_key("") && !is_key("A"));
    for ty in [
        Ty::Text,
        Ty::Bool,
        Ty::Int,
        Ty::Decimal,
        Ty::Money,
        Ty::Date,
        Ty::Datetime,
        Ty::Enum(vec![]),
        Ty::Ref("a".into()),
        Ty::Record("a".into()),
        Ty::Many("a".into()),
        Ty::File,
        Ty::Rich,
        Ty::Json,
        Ty::Any,
        Ty::Null,
    ] {
        assert_ne!(ty.name(), "");
    }
}

#[test]
fn a_root_named_like_a_field_of_the_model_is_refused() {
    let t = template(
        "<p><z-field path=\"brand.color\"/><z-field path=\"brand.name\"/><z-field path=\"name\"/></p>",
        Kind::Mail,
    );
    let partials = BTreeMap::new();
    let ctx = Ctx {
        schema: &Shop,
        kind: Kind::Mail,
        model: "sales:product",
        data: false,
        viewers: &["sales"],
        partials: &partials,
        broken: &BTreeSet::new(),
        assets: None,
    };
    let (problems, _) = check(&t.items, &ctx);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(
        problems.iter().all(|l| l.problem.code == Code::Expr
            && l.problem.message.contains(
                "starts with brand, which is both a root of the template language and a field of sales:product"
            )
            && l
                .problem
                .fix
                .as_deref()
                .is_some_and(|f| f.contains("rename the field brand of sales:product"))),
        "{problems:?}"
    );
    // On a model without a field of that name the root reads as before.
    passes("<z-field path=\"brand.color\"/>", Kind::Mail);
}
