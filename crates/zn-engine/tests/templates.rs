//! Templates in `zn check` (docs/decisions.md 7.24): reports, partials, patches, mail bodies and the
//! brand capability. One mistake in a clean installation of the fixtures gives exactly its finding at
//! exactly its pointer (`ZN-E495`-`ZN-E499`), and the clean definitions resolve into the registry.

mod common;

use common::{all_json, json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::manifest::ReportRecords;
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;
use zn_template::limits::{MAX_REPORT_ASSETS, MAX_TEMPLATE_FILES};

const SALES: usize = 1;
const SALES_INVOICING: usize = 3;

const LAYOUT: &str = "<z-page size=\"a4\"><z-header><p class=\"title\">Quotation</p></z-header>\
<z-block name=\"lines\"><table><tr z-for=\"line in lines\"><td><z-field path=\"line.product\"/></td>\
<td class=\"amount\"><z-field path=\"line.subtotal\"/></td></tr></table></z-block>\
<z-include partial=\"sales:customer_card\" of=\"customer\"/>\
<z-footer><z-page-number/></z-footer></z-page>";

const BODY: &str = "<z-block name=\"greeting\"><p class=\"lead\">Dear <z-field path=\"customer.name\"/>,</p></z-block>\
<z-block name=\"terms\"><p>Quote <z-field path=\"number\"/></p></z-block>";

/// A quotation of orders, printed by salespeople.
fn quotation() -> Json {
    json!({"id": "sales:quotation", "label": "Quotation", "help": "The quotation of an order",
           "model": "sales:order", "roles": ["sales:user"], "records": "one",
           "filename": "Quotation {number}", "language": "customer.name", "customize": ["sales:manager"],
           "ai": "never", "layout": LAYOUT, "assets": ["logo.png", "seal.svg"]})
}

/// A public card of contacts, included by the quotation.
fn card() -> Json {
    json!({"id": "sales:customer_card",
           "source": "<z-partial of=\"contacts:contact\" public=\"true\"><p><z-field path=\"name\"/></p></z-partial>"})
}

/// The quote mail, its body in the checked language.
fn quote() -> Json {
    json!({"id": "sales:quote_sent", "label": "Quote sent", "help": "Sends the quote to the customer",
           "model": "sales:order", "records": "one", "stream": "transactional",
           "to": ["customer.email"], "roles": ["sales:user"], "subject": "Quote {number}",
           "ai": "confirm", "html": BODY, "css": ".lead { font-weight: 600; }"})
}

/// A patch of the quote mail by the module that bridges sales and invoicing.
fn terms_patch() -> Json {
    json!({"id": "sales_invoicing:quote_terms",
           "source": "<z-patch template=\"sales:quote_sent\"><z-swap block=\"terms\"><p>Pay within a month</p></z-swap></z-patch>"})
}

/// The fixtures with the clean definitions above.
fn clean() -> Vec<Json> {
    let mut m = all_json();
    m[SALES]["reports"] = json!([quotation()]);
    m[SALES]["partials"] = json!([card()]);
    m[SALES]["mails"] = json!([quote()]);
    m[SALES_INVOICING]["patches"] = json!([terms_patch()]);
    m
}

/// `base` with `key` set to `value` (`null` removes the key).
fn set(mut base: Json, key: &str, value: Json) -> Json {
    if value.is_null() {
        base.as_object_mut().map(|o| o.remove(key));
    } else {
        base[key] = value;
    }
    base
}

fn report(key: &str, value: Json) -> Vec<Json> {
    let mut m = clean();
    m[SALES]["reports"] = json!([set(quotation(), key, value)]);
    m
}

fn mail(key: &str, value: Json) -> Vec<Json> {
    let mut m = clean();
    m[SALES]["mails"] = json!([set(quote(), key, value)]);
    m
}

fn partial(source: &str) -> Vec<Json> {
    let mut m = clean();
    m[SALES]["partials"] = json!([set(card(), "source", json!(source))]);
    m
}

fn patch(key: &str, value: Json) -> Vec<Json> {
    let mut m = clean();
    m[SALES_INVOICING]["patches"] = json!([set(terms_patch(), key, value)]);
    m
}

fn findings(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

/// Each case: the code, its module and pointer, and the installation holding that one mistake.
#[allow(clippy::too_many_lines, reason = "one flat table of cases")]
fn cases() -> Vec<(&'static str, &'static str, &'static str, Vec<Json>)> {
    vec![
        // The markup (ZN-E495).
        (
            code::TEMPLATE_MARKUP,
            "sales",
            "/reports/0/layout",
            report("layout", json!("<z-page><p>open</z-page>")),
        ),
        (
            code::TEMPLATE_MARKUP,
            "sales",
            "/reports/0/layout",
            report("layout", json!("<z-page><script>x</script></z-page>")),
        ),
        (
            code::TEMPLATE_MARKUP,
            "sales",
            "/reports/0/filename",
            report("filename", json!(" ")),
        ),
        (
            code::TEMPLATE_MARKUP,
            "sales",
            "/mails/0/html",
            mail("html", json!("<p style=\"color: red\">x</p>")),
        ),
        (
            code::TEMPLATE_MARKUP,
            "sales",
            "/mails/0/html",
            mail("html", json!("<z-page><p>x</p></z-page>")),
        ),
        (
            code::TEMPLATE_MARKUP,
            "sales",
            "/mails/0/css",
            mail("css", json!("@import url(x);")),
        ),
        // A class the stylesheet does not define.
        (
            code::TEMPLATE_MARKUP,
            "sales",
            "/mails/0/html",
            mail("css", json!(".total { font-weight: 600; }")),
        ),
        (
            code::TEMPLATE_MARKUP,
            "sales",
            "/mails/0/text",
            mail("text", json!("<p>x</p>")),
        ),
        (
            code::TEMPLATE_MARKUP,
            "sales",
            "/partials/0/source",
            partial("<p>no root</p>"),
        ),
        // Expressions and paths (ZN-E496).
        (
            code::TEMPLATE_EXPR,
            "sales",
            "/mails/0/html",
            mail(
                "html",
                json!(format!("{BODY}<p><z-field path=\"nope\"/></p>")),
            ),
        ),
        (
            code::TEMPLATE_EXPR,
            "sales",
            "/mails/0/html",
            mail(
                "html",
                json!(format!(
                    "{BODY}<p><z-field path=\"customer.api_token\"/></p>"
                )),
            ),
        ),
        (
            code::TEMPLATE_EXPR,
            "sales",
            "/mails/0/html",
            mail("html", json!(format!("{BODY}<p z-if=\"total + 1\">x</p>"))),
        ),
        (
            code::TEMPLATE_EXPR,
            "sales",
            "/mails/0/subject",
            mail("subject", json!("Quote {nope}")),
        ),
        (
            code::TEMPLATE_EXPR,
            "sales",
            "/reports/0/filename",
            report("filename", json!("Quotation {number")),
        ),
        (
            code::TEMPLATE_EXPR,
            "sales",
            "/partials/0/source",
            partial(
                "<z-partial of=\"contacts:contact\" public=\"true\"><p><z-field path=\"nope\"/></p></z-partial>",
            ),
        ),
        // Loops and includes (ZN-E497): a mail loop needs a limit; a partial's model must exist.
        (
            code::TEMPLATE_LOOP,
            "sales",
            "/mails/0/html",
            mail(
                "html",
                json!(format!(
                    "{BODY}<p z-for=\"line in lines\"><z-field path=\"line.product\"/></p>"
                )),
            ),
        ),
        (
            code::TEMPLATE_LOOP,
            "sales",
            "/reports/0/layout",
            report(
                "layout",
                json!("<z-page><z-include partial=\"sales:nope\"/></z-page>"),
            ),
        ),
        (
            code::TEMPLATE_LOOP,
            "sales",
            "/partials/0/source",
            partial("<z-partial of=\"sales:nope\" public=\"true\"><p>x</p></z-partial>"),
        ),
        (code::TEMPLATE_LOOP, "sales", "/partials/1/id", {
            let mut m = clean();
            m[SALES]["partials"] = json!([card(), set(card(), "id", json!("contacts:card"))]);
            m
        }),
        // Blocks and patches (ZN-E498).
        (
            code::TEMPLATE_BLOCK,
            "sales",
            "/mails/0/html",
            mail(
                "html",
                json!(format!("{BODY}<z-block name=\"terms\">y</z-block>")),
            ),
        ),
        (
            code::TEMPLATE_BLOCK,
            "sales_invoicing",
            "/patches/0/source",
            patch(
                "source",
                json!(
                    "<z-patch template=\"sales:quote_sent\"><z-remove block=\"nope\"/></z-patch>"
                ),
            ),
        ),
        (
            code::TEMPLATE_BLOCK,
            "sales_invoicing",
            "/patches/0/source",
            patch(
                "source",
                json!("<z-patch template=\"sales:nope\"><z-remove block=\"terms\"/></z-patch>"),
            ),
        ),
        (
            code::TEMPLATE_BLOCK,
            "sales_invoicing",
            "/patches/0/id",
            patch("id", json!("sales_invoicing:Terms")),
        ),
        // A module's partials and patches, and a report's assets, past their contract constants.
        (
            code::TEMPLATE_LOOP,
            "sales",
            "/partials",
            files(MAX_TEMPLATE_FILES + 1).0,
        ),
        (
            code::TEMPLATE_BLOCK,
            "sales_invoicing",
            "/patches",
            files(MAX_TEMPLATE_FILES + 1).1,
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/assets",
            report("assets", assets(MAX_REPORT_ASSETS + 1)),
        ),
        // The report definition (ZN-E499).
        (
            code::REPORT,
            "sales",
            "/reports/0/id",
            report("id", json!("contacts:quotation")),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/model",
            report("model", json!("sales:nope")),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/roles",
            report("roles", json!([])),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/roles/0",
            report("roles", json!(["sales:nope"])),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/customize/0",
            report("customize", json!(["sales:nope"])),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/ai",
            report("ai", json!("confirm")),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/assets/1",
            report("assets", json!(["logo.png", "notes.txt"])),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/assets/1",
            report("assets", json!(["seal.svg", "logo.png"])),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/language",
            report("language", json!("total")),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/language",
            report("language", json!("customer.api_token")),
        ),
        (
            code::REPORT,
            "sales",
            "/reports/0/reads",
            report("reads", json!(["number"])),
        ),
        (code::REPORT, "sales", "/reports/0/reads/0", {
            let mut r = set(quotation(), "reads", json!(["customer.api_token"]));
            r["data"] = json!("computeTotal");
            let mut m = clean();
            m[SALES]["reports"] = json!([r]);
            m
        }),
        (
            code::REPORT,
            "sales",
            "/reports/0/layout",
            report(
                "layout",
                json!("<z-page><z-image asset=\"nope.png\" alt=\"Seal\"/></z-page>"),
            ),
        ),
    ]
}

#[test]
fn each_mistake_gives_exactly_its_finding() {
    let mut wrong = Vec::new();
    for (i, (code, module, pointer, m)) in cases().into_iter().enumerate() {
        let got = findings(m);
        if got != [(code, module.to_owned(), pointer.to_owned())] {
            wrong.push(format!("case {i} {code} {module} {pointer}: got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn clean_definitions_resolve() {
    let manifests: Vec<_> = clean().into_iter().map(manifest).collect();
    let reg = match Registry::load(&manifests, &Catalog::default()) {
        Ok(r) => r,
        Err(found) => panic!("the clean templates must load: {found:#?}"),
    };
    assert_eq!(findings(clean()), []);
    let report = reg.report("sales:quotation").expect("the report resolves");
    assert_eq!(report.records, ReportRecords::One);
    assert_eq!(report.roles.len(), 1);
    assert_eq!(report.customize.len(), 1);
    assert_eq!(report.filename.as_deref(), Some("Quotation {number}"));
    assert_eq!(report.assets, ["logo.png", "seal.svg"]);
    assert_eq!(reg.report("sales:nope").map(|r| r.id.as_str()), None);
    assert_eq!(reg.reports().len(), 1);
    assert_eq!(
        reg.partials()
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        ["sales:customer_card"]
    );
    assert_eq!(
        reg.template_patches()
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        ["sales_invoicing:quote_terms"]
    );
}

/// A module the template's module does not see may not patch it, and a module that does not see a
/// partial's module may not include it.
#[test]
fn templates_cross_modules_only_through_depends() {
    let mut m = clean();
    // invoicing does not depend on sales.
    m[2]["patches"] = json!([set(terms_patch(), "id", json!("invoicing:quote_terms"))]);
    assert_eq!(
        findings(m),
        [(
            code::TEMPLATE_BLOCK,
            "invoicing".to_owned(),
            "/patches/0/source".to_owned()
        )]
    );
    let mut m = clean();
    // A private partial is the module's own.
    m[SALES]["partials"] = json!([set(
        card(),
        "source",
        json!("<z-partial of=\"contacts:contact\"><p><z-field path=\"name\"/></p></z-partial>")
    )]);
    m[SALES_INVOICING]["mails"] = json!([set(
        set(quote(), "id", json!("sales_invoicing:card_sent")),
        "html",
        json!("<z-include partial=\"sales:customer_card\" of=\"customer\"/>")
    )]);
    // The recipients' email is a field of contacts.
    m[SALES_INVOICING]["module"]["depends"] = json!(["sales", "invoicing", "contacts"]);
    assert_eq!(
        findings(m),
        [(
            code::TEMPLATE_LOOP,
            "sales_invoicing".to_owned(),
            "/mails/0/html".to_owned()
        )]
    );
}

/// `capabilities.brand` sits on the company model and names a file logo and two string colours.
#[test]
fn the_brand_is_the_company_models() {
    let mut base = json(include_str!(
        "../../../spec/examples/base/dist/manifest.json"
    ));
    // The example keeps its `where` checks, which `zn check` refuses until the planner renders them.
    // The fixture's sales module holds the currencies, so base's model does not declare them too.
    for model in base["models"].as_array_mut().into_iter().flatten() {
        if let Some(list) = model.get_mut("constraints").and_then(Json::as_array_mut) {
            list.retain(|c| c["kind"] != "check");
        }
        if let Some(capabilities) = model.get_mut("capabilities").and_then(Json::as_object_mut) {
            capabilities.remove("currency");
        }
    }
    let company = base["models"]
        .as_array()
        .and_then(|ms| ms.iter().position(|m| m["id"] == "base:company"))
        .expect("the example has a company model");
    let fields = base["models"][company]["fields"]
        .as_array_mut()
        .expect("fields");
    for (name, id, kind) in [
        ("logo", 901, json!({"kind": "file"})),
        ("color", 902, json!({"kind": "string", "max": 7})),
        ("accent", 903, json!({"kind": "string", "max": 7})),
    ] {
        fields.push(json!({"name": name, "stable_id": id, "label": name, "help": "The brand", "type": kind, "pii": false}));
    }
    let install = |model: usize, brand: Json| {
        let mut b = base.clone();
        b["models"][model]["capabilities"]["brand"] = brand;
        let mut m = all_json();
        m.push(b);
        m
    };
    let brand = json!({"logo": "logo", "color": "color", "accent": "accent"});
    assert_eq!(findings(install(company, brand.clone())), []);
    let at = format!("/models/{company}/capabilities/brand");
    assert_eq!(
        findings(install(
            company,
            json!({"logo": "color", "color": "color", "accent": "accent"})
        )),
        [(code::REPORT, "base".to_owned(), format!("{at}/logo"))]
    );
    assert_eq!(
        findings(install(
            company,
            json!({"logo": "logo", "color": "logo", "accent": "accent"})
        )),
        [(code::REPORT, "base".to_owned(), format!("{at}/color"))]
    );
    assert_eq!(
        findings(install(
            company,
            json!({"logo": "logo", "color": "color", "accent": "nope"})
        )),
        [(code::REPORT, "base".to_owned(), format!("{at}/accent"))]
    );
    let other = usize::from(company == 0);
    let found = findings(install(other, brand));
    assert!(
        found
            .iter()
            .any(|f| f.0 == code::REPORT && f.2 == format!("/models/{other}/capabilities/brand")),
        "{found:?}"
    );
}

/// The clean installation with `n` partials in sales (the card first), and with `n` patches in
/// `sales_invoicing` (the terms patch first).
fn files(n: usize) -> (Vec<Json>, Vec<Json>) {
    let mut partials = vec![card()];
    let mut patches = vec![terms_patch()];
    for i in 1..n {
        partials.push(json!({"id": format!("sales:extra_{i}"),
            "source": "<z-partial of=\"contacts:contact\"><p>x</p></z-partial>"}));
        patches.push(json!({"id": format!("sales_invoicing:extra_{i}"),
            "source": "<z-patch template=\"sales:quote_sent\"><z-add block=\"greeting\" place=\"below\"><p>x</p></z-add></z-patch>"}));
    }
    let mut with_partials = clean();
    with_partials[SALES]["partials"] = Json::Array(partials);
    let mut with_patches = clean();
    with_patches[SALES_INVOICING]["patches"] = Json::Array(patches);
    (with_partials, with_patches)
}

/// `n` asset names, sorted.
fn assets(n: usize) -> Json {
    Json::Array((0..n).map(|i| json!(format!("a{i:03}.png"))).collect())
}

#[test]
fn template_files_at_their_limits_pass() {
    let (partials, patches) = files(MAX_TEMPLATE_FILES);
    assert_eq!(findings(partials), []);
    assert_eq!(findings(patches), []);
    assert_eq!(findings(report("assets", assets(MAX_REPORT_ASSETS))), []);
}
