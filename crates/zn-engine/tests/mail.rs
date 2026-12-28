//! Mail definitions, the actions that send them, mailboxes and the timeline (docs/decisions.md
//! section 4 "Mail definitions"): one mistake in a valid mail of the fixture `sales` gives exactly its
//! finding at exactly its pointer, and the clean definitions resolve into the registry.

mod common;

use common::{all_json, json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::manifest::{Accept, MailFrom, MailRecords, Stream, Timeline};
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;

const SALES: usize = 1;
const SALES_INVOICING: usize = 3;
/// `sales:order` is the second model of the fixture; its first action is `confirm`.
const ORDER: usize = 1;
const AT: &str = "/mails/0";
const BOX: &str = "/mailboxes/0";
const ACTION: &str = "/models/1/actions/0";

/// A quote mail on orders, sent to the customer by a salesperson.
fn quote() -> Json {
    json!({"id": "sales:quote_sent", "label": "Quote sent", "help": "Sends the quote to the customer",
           "model": "sales:order", "records": "one", "stream": "transactional",
           "to": ["customer.email"], "roles": ["sales:user"], "subject": "Quote {number}",
           "reads": ["customer.name", "number"], "ai": "confirm",
           "html": "<p>Quote <z-field path=\"number\"/> for <z-field path=\"customer.name\"/></p>",
           "css": ""})
}

/// A campaign over orders, sent by people only.
fn campaign() -> Json {
    json!({"id": "sales:season_offer", "label": "Season offer", "help": "Tells customers about the season",
           "model": "sales:order", "records": "many", "stream": "campaign",
           "to": ["customer.email"], "roles": ["sales:manager"], "subject": "Our offer",
           "list": "offers", "ai": "never", "html": "<p>Our offer</p>", "css": ""})
}

/// A mailbox turning messages into draft orders. It writes no text, so no field needs `untrusted`.
fn orders_in() -> Json {
    json!({"id": "sales:orders_in", "label": "Orders in", "help": "Turns mail into draft orders",
           "model": "sales:order", "role": "sales:user", "create": "confirmOrders",
           "writes": ["customer", "state"]})
}

fn with(mails: &[Json], mailboxes: &[Json]) -> Vec<Json> {
    let mut m = all_json();
    m[SALES]["mails"] = Json::Array(mails.to_vec());
    m[SALES]["mailboxes"] = Json::Array(mailboxes.to_vec());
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

/// `quote()` with one key changed, alone in the installation.
fn changed(key: &str, value: Json) -> Vec<Json> {
    with(&[set(quote(), key, value)], &[])
}

/// `orders_in()` with one key changed, beside a clean quote mail.
fn mailbox(key: &str, value: Json) -> Vec<Json> {
    with(&[quote()], &[set(orders_in(), key, value)])
}

/// `orders_in()` writing only `field`, added to orders, with no mail.
fn inbound_to(field: Json) -> Vec<Json> {
    let name = field["name"].clone();
    let mut m = with(&[], &[set(orders_in(), "writes", json!([name]))]);
    let fields = m[SALES]["models"][ORDER]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("no order fields"));
    fields.push(field);
    m
}

/// The quote mail, with the fixture's `confirm` action of orders changed.
fn action(key: &str, value: Json) -> Vec<Json> {
    let mut m = with(&[quote(), campaign()], &[]);
    let a = &mut m[SALES]["models"][ORDER]["actions"][0];
    a["sends"] = json!(["sales:quote_sent"]);
    a[key] = value;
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

/// Each case: the code, its pointer, and the installation holding that one mistake.
#[allow(clippy::too_many_lines, reason = "one flat table of cases")]
fn cases() -> Vec<(&'static str, String, Vec<Json>)> {
    let p = |key: &str| format!("{AT}/{key}");
    let b = |key: &str| format!("{BOX}/{key}");
    vec![
        // Paths (ZN-E300).
        (
            code::MAIL_PATH,
            p("to/0"),
            changed("to", json!(["customer.nope"])),
        ),
        (code::MAIL_PATH, p("to/0"), changed("to", json!(["number"]))),
        (
            code::MAIL_PATH,
            p("to/0"),
            changed("to", json!(["customer.api_token"])),
        ),
        (
            code::MAIL_PATH,
            p("to/0"),
            changed("to", json!(["customer.employer.employer.employer.email"])),
        ),
        (code::MAIL_PATH, p("to/0"), changed("to", json!(["id"]))),
        (
            code::MAIL_PATH,
            p("reads/0"),
            changed("reads", json!(["nope", "number"])),
        ),
        (
            code::MAIL_PATH,
            p("reads/1"),
            changed("reads", json!(["number", "customer.api_token"])),
        ),
        // 65 paths, one over what one read may load.
        (
            code::MAIL_PATH,
            p("reads"),
            changed("reads", json!(vec!["number"; 65])),
        ),
        (
            code::MAIL_PATH,
            p("language"),
            changed("language", json!("total")),
        ),
        (
            code::MAIL_PATH,
            p("company"),
            changed("company", json!("number")),
        ),
        (
            code::MAIL_PATH,
            p("from/path"),
            changed("from", json!({"path": "customer.name"})),
        ),
        // The subject is a text template (ZN-E496, docs/decisions.md 7.24 part 3): its slots need no
        // listing in `reads`, but each is a readable path of the model.
        (
            code::TEMPLATE_EXPR,
            p("subject"),
            changed("subject", json!("Quote {nope}")),
        ),
        (
            code::TEMPLATE_EXPR,
            p("subject"),
            changed("subject", json!("Quote {number")),
        ),
        (
            code::TEMPLATE_EXPR,
            p("subject"),
            changed("subject", json!("Quote number}")),
        ),
        (
            code::TEMPLATE_EXPR,
            p("subject"),
            changed("subject", json!("Quote {Number}")),
        ),
        (
            code::TEMPLATE_EXPR,
            p("subject"),
            changed("subject", json!("Quote {}")),
        ),
        // Shape (ZN-E301).
        (
            code::MAIL_SHAPE,
            p("id"),
            changed("id", json!("contacts:quote_sent")),
        ),
        (
            code::MAIL_SHAPE,
            p("id"),
            changed("id", json!("sales:QuoteSent")),
        ),
        (
            code::MAIL_SHAPE,
            p("id"),
            changed("id", json!(format!("sales:q{}", "_x".repeat(32)))),
        ),
        (
            code::MAIL_SHAPE,
            "/mails/1/id".into(),
            with(&[quote(), quote()], &[]),
        ),
        (
            code::MAIL_SHAPE,
            p("records"),
            changed("records", json!("many")),
        ),
        (
            code::MAIL_SHAPE,
            p("records"),
            with(&[set(campaign(), "records", json!("one"))], &[]),
        ),
        (
            code::MAIL_SHAPE,
            p("extra"),
            with(&[set(campaign(), "extra", json!(["sales:manager"]))], &[]),
        ),
        (
            code::MAIL_SHAPE,
            p("list"),
            changed("list", json!("offers")),
        ),
        (
            code::MAIL_SHAPE,
            p("list"),
            with(&[set(campaign(), "list", json!("Offers"))], &[]),
        ),
        (code::MAIL_SHAPE, p("ai"), changed("ai", json!("auto"))),
        (
            code::MAIL_SHAPE,
            p("ai"),
            with(&[set(campaign(), "ai", json!("confirm"))], &[]),
        ),
        (code::MAIL_SHAPE, p("to"), changed("to", json!([]))),
        (
            code::MAIL_SHAPE,
            p("to"),
            changed("to", json!(vec!["customer.email"; 11])),
        ),
        (code::MAIL_SHAPE, p("roles"), changed("roles", json!([]))),
        (
            code::MAIL_SHAPE,
            p("subject"),
            changed("subject", json!(" ")),
        ),
        (code::BLANK_TEXT, p("help"), changed("help", json!(" "))),
        // Expiry (ZN-E302): 72 hours at most.
        (
            code::MAIL_EXPIRES,
            p("expires_s"),
            changed("expires_s", json!(0)),
        ),
        (
            code::MAIL_EXPIRES,
            p("expires_s"),
            changed("expires_s", json!(72 * 3600 + 1)),
        ),
        // Model and roles (ZN-E303).
        (
            code::MAIL_REFERENCE,
            p("model"),
            changed("model", json!("sales:nope")),
        ),
        (
            code::MAIL_REFERENCE,
            p("model"),
            changed("model", json!("invoicing:invoice")),
        ),
        (
            code::MAIL_REFERENCE,
            p("roles/0"),
            changed("roles", json!(["sales:nobody"])),
        ),
        (
            code::MAIL_REFERENCE,
            p("extra/0"),
            changed("extra", json!(["invoicing:user"])),
        ),
        (
            code::MAIL_REFERENCE,
            b("model"),
            mailbox("model", json!("sales:nope")),
        ),
        (
            code::MAIL_REFERENCE,
            b("role"),
            mailbox("role", json!("invoicing:user")),
        ),
        (
            code::MAIL_REFERENCE,
            "/models/1/capabilities/timeline/post".into(),
            {
                let mut m = with(&[], &[]);
                m[SALES]["models"][ORDER]["capabilities"]["timeline"] =
                    json!({"post": "sales:nobody"});
                m
            },
        ),
        (
            code::MAIL_REFERENCE,
            "/models/1/capabilities/timeline/internal".into(),
            {
                let mut m = with(&[], &[]);
                m[SALES]["models"][ORDER]["capabilities"]["timeline"] =
                    json!({"post": "sales:user", "internal": "invoicing:user"});
                m
            },
        ),
        // An action's sends (ZN-E304) and its AI mode (ZN-E305).
        (
            code::ACTION_SENDS,
            format!("{ACTION}/sends"),
            action("sends", json!([])),
        ),
        (
            code::ACTION_SENDS,
            format!("{ACTION}/sends/0"),
            action("sends", json!(["sales:nope"])),
        ),
        (
            code::ACTION_SENDS,
            format!("{ACTION}/sends/1"),
            action("sends", json!(["sales:quote_sent", "sales:season_offer"])),
        ),
        (code::ACTION_SENDS, format!("{ACTION}/sends/0"), {
            let mut m = action("sends", json!(["sales:quote_sent"]));
            m[SALES]["mails"] = json!([]);
            m
        }),
        (
            code::SENDS_AI,
            format!("{ACTION}/ai"),
            action("ai", json!("auto")),
        ),
        (code::SENDS_AI, format!("{ACTION}/sends/0"), {
            let mut m = action("ai", json!("confirm"));
            m[SALES]["mails"][0]["ai"] = json!("never");
            m
        }),
        // A send no role of the action can make is warned about (ZN-E308).
        (code::SENDS_ROLES, format!("{ACTION}/sends/0"), {
            let mut m = action("sends", json!(["sales:quote_sent"]));
            m[SALES]["mails"][0]["roles"] = json!(["sales:manager"]);
            m
        }),
        // Mailboxes (ZN-E306).
        (code::MAILBOX, b("writes"), mailbox("writes", json!([]))),
        (
            code::MAILBOX,
            b("writes/0"),
            mailbox("writes", json!(["nope"])),
        ),
        (
            code::MAILBOX,
            b("writes/0"),
            mailbox("writes", json!(["total"])),
        ),
        (
            code::MAILBOX,
            b("writes/0"),
            mailbox("writes", json!(["lines"])),
        ),
        (
            code::MAILBOX,
            b("role"),
            with(
                &[],
                &[set(
                    set(orders_in(), "model", json!("sales:currency")),
                    "writes",
                    json!(["decimals"]),
                )],
            ),
        ),
        (
            code::MAILBOX,
            b("acknowledge"),
            mailbox("acknowledge", json!("sales:nope")),
        ),
        (code::MAILBOX, b("acknowledge"), {
            let mut m = mailbox("acknowledge", json!("sales:season_offer"));
            m[SALES]["mails"] = json!([quote(), campaign()]);
            m
        }),
        (code::MAILBOX, b("acknowledge"), {
            let line = set(
                set(
                    set(quote(), "model", json!("sales:order_line")),
                    "to",
                    json!(["order.customer.email"]),
                ),
                "reads",
                Json::Null,
            );
            let line = set(
                set(
                    set(line, "subject", json!("Line")),
                    "html",
                    json!("<p>Line</p>"),
                ),
                "id",
                json!("sales:line_noted"),
            );
            let mut m = mailbox("acknowledge", json!("sales:line_noted"));
            m[SALES]["mails"] = json!([line]);
            m
        }),
        // Inbound text goes only to a field declared untrusted (ZN-E307); the ref and the enum beside
        // it hold no text and need nothing.
        (
            code::MAILBOX_UNTRUSTED,
            b("writes/1"),
            mailbox("writes", json!(["customer", "number", "state"])),
        ),
        (
            code::MAILBOX_UNTRUSTED,
            b("writes/0"),
            with(
                &[],
                &[set(
                    set(orders_in(), "model", json!("sales:order_line")),
                    "writes",
                    json!(["product"]),
                )],
            ),
        ),
        // A text field that inbound mail cannot write at all is ZN-E306 alone, never also ZN-E307: a
        // secret, a computed, a file and an unseen module's field.
        (
            code::MAILBOX,
            b("writes/0"),
            inbound_to(
                json!({"name": "pin", "stable_id": 8, "label": "Pin", "help": "Pin",
                              "type": {"kind": "string"}, "pii": false, "secret": true}),
            ),
        ),
        (
            code::MAILBOX,
            b("writes/0"),
            inbound_to(
                json!({"name": "summary", "stable_id": 8, "label": "Summary", "help": "Summary",
                              "type": {"kind": "text"}, "pii": false, "readonly": true,
                              "compute": {"function": "computeTotal", "depends": ["number"], "store": true}}),
            ),
        ),
        (
            code::MAILBOX,
            b("writes/0"),
            inbound_to(
                json!({"name": "scan", "stable_id": 8, "label": "Scan", "help": "Scan",
                              "type": {"kind": "file"}, "pii": false}),
            ),
        ),
        (code::MAILBOX, b("writes/0"), {
            let mut m = with(&[], &[set(orders_in(), "writes", json!(["billing_note"]))]);
            let fields = m[SALES_INVOICING]["extensions"][0]["fields"]
                .as_array_mut()
                .unwrap_or_else(|| panic!("no extension fields"));
            fields.push(
                json!({"name": "billing_note", "stable_id": 2, "label": "Billing note",
                               "help": "Billing note", "type": {"kind": "text"}, "pii": false}),
            );
            m
        }),
        // A reply on a thread changes the record, so the role needs update (ZN-E306).
        (code::MAILBOX, b("reply"), {
            let mut m = mailbox("reply", json!("confirmOrders"));
            m[SALES]["access"][0]["update"] = json!(false);
            m
        }),
        // Functions against the bundle.
        (
            code::NOT_EXPORTED,
            p("data"),
            changed("data", json!("nope")),
        ),
        (
            code::NOT_EXPORTED,
            b("create"),
            mailbox("create", json!("nope")),
        ),
        (
            code::NOT_EXPORTED,
            b("reply"),
            mailbox("reply", json!("nope")),
        ),
    ]
}

#[test]
fn each_mistake_gives_exactly_its_finding() {
    let mut wrong = Vec::new();
    for (i, (code, pointer, m)) in cases().into_iter().enumerate() {
        let found = findings(m);
        if found != [(code, "sales".to_owned(), pointer.clone())] {
            wrong.push(format!("case {i} {code} {pointer}: got {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Everything the cases change, at its clean value, passes without a finding; the mailbox writes a
/// text field declared `untrusted`, so `MAILBOX_UNTRUSTED` stays quiet.
#[test]
fn clean_definitions_resolve() {
    let full = json!({"id": "sales:quote_sent", "label": "Quote sent", "help": "Sends the quote",
                      "model": "sales:order", "records": "one", "stream": "transactional",
                      "to": ["customer.email", "customer.employer.email"], "language": "customer.name",
                      "company": "currency", "from": {"path": "customer.email"}, "replies": "recipients",
                      "roles": ["sales:user"], "extra": ["sales:manager"],
                      "subject": "Quote {number} in {state}", "reads": ["customer.name", "number"],
                      "data": "computeTotal", "expires_s": 72 * 3600, "timeline": true, "ai": "confirm",
                      "customize": ["sales:manager"],
                      "html": "<p class=\"lead\">Quote <z-field path=\"number\"/></p>",
                      "css": ".lead { color: var(--z-brand-accent); }", "text": "Quote <z-field path=\"number\"/>"});
    let mut m = with(
        &[full, campaign()],
        &[set(
            set(
                set(orders_in(), "acknowledge", json!("sales:quote_sent")),
                "reply",
                json!("confirmOrders"),
            ),
            "writes",
            json!(["customer", "number", "state"]),
        )],
    );
    m[SALES]["models"][ORDER]["actions"][0]["sends"] = json!(["sales:quote_sent"]);
    m[SALES]["models"][ORDER]["fields"][0]["untrusted"] = json!(true);
    m[SALES]["models"][ORDER]["capabilities"]["timeline"] =
        json!({"post": "sales:user", "internal": "sales:manager"});
    let found = findings(m.clone());
    assert!(found.is_empty(), "{found:?}");
    assert!(!found.iter().any(|f| f.0 == code::MAILBOX_UNTRUSTED));

    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let reg = Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:#?}"));
    let order = reg
        .model("sales:order")
        .map(zn_engine::registry::Model::handle);
    let quote = reg
        .mail("sales:quote_sent")
        .unwrap_or_else(|| panic!("no quote mail"));
    assert_eq!(Some(quote.model), order);
    assert_eq!(
        (quote.records, quote.stream),
        (MailRecords::One, Stream::Transactional)
    );
    assert_eq!(quote.from, MailFrom::Path("customer.email".into()));
    assert_eq!(
        quote.roles,
        [reg.role("sales:user").unwrap_or_else(|| panic!("role"))]
    );
    assert_eq!(
        quote.extra,
        [reg.role("sales:manager").unwrap_or_else(|| panic!("role"))]
    );
    assert_eq!((quote.expires_s, quote.timeline), (Some(72 * 3600), true));
    assert_eq!(quote.origin.pointer, AT);
    let offer = reg
        .mail("sales:season_offer")
        .unwrap_or_else(|| panic!("no campaign"));
    assert_eq!(
        (offer.stream, offer.list.as_deref()),
        (Stream::Campaign, Some("offers"))
    );
    assert_eq!(reg.mails().len(), 2);
    assert!(reg.mail("sales:nope").is_none());

    let [inbox] = reg.mailboxes() else {
        panic!("one mailbox")
    };
    assert_eq!(
        (inbox.id.as_str(), Some(inbox.model)),
        ("sales:orders_in", order)
    );
    assert_eq!(Some(inbox.role), reg.role("sales:user"));
    assert_eq!(inbox.accept, Accept::Anyone);
    assert_eq!(inbox.acknowledge.as_deref(), Some("sales:quote_sent"));
    assert_eq!(inbox.writes, ["customer", "number", "state"]);

    let model = reg
        .model("sales:order")
        .unwrap_or_else(|| panic!("no orders"));
    assert!(model.field("number").is_some_and(|f| f.untrusted));
    let confirm = model
        .actions
        .iter()
        .find(|a| a.name == "confirm")
        .unwrap_or_else(|| panic!("no confirm"));
    assert_eq!(
        confirm.sends.as_deref(),
        Some(&["sales:quote_sent".to_owned()][..])
    );
    assert_eq!(
        model.capabilities.timeline,
        Some(Timeline {
            post: Some("sales:user".into()),
            internal: Some("sales:manager".into())
        })
    );
}

/// The fixture's older `"timeline": true` still reads, as a timeline with no roles; `false` as none.
#[test]
fn a_timeline_flag_reads_as_no_roles() {
    let reg = common::registry();
    let order = reg
        .model("sales:order")
        .unwrap_or_else(|| panic!("no orders"));
    assert_eq!(order.capabilities.timeline, Some(Timeline::default()));
    let contact = reg
        .model("contacts:contact")
        .unwrap_or_else(|| panic!("no contacts"));
    assert_eq!(contact.capabilities.timeline, None);
    let mut m = all_json();
    m[SALES]["models"][ORDER]["capabilities"]["timeline"] = json!(false);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let reg = Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:#?}"));
    let order = reg
        .model("sales:order")
        .unwrap_or_else(|| panic!("no orders"));
    assert_eq!(order.capabilities.timeline, None);
}

/// The limits a definition may sit on: ten `to` paths, 64 `reads`, a 64-character name.
#[test]
fn definitions_at_their_limits_are_clean() {
    let name = format!("sales:q{}x", "_x".repeat(31));
    assert_eq!(name.len(), "sales:".len() + 64);
    let mut at = quote();
    at["id"] = json!(name);
    at["to"] = json!(vec!["customer.email"; 10]);
    at["reads"] = json!(vec!["number"; 64]);
    let found = findings(with(&[at], &[]));
    assert!(found.is_empty(), "{found:?}");
}

/// With a principal declared, `company` must end in a ref to the company model it points to.
#[test]
fn a_mail_company_is_a_ref_to_the_company_model() {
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
    let install = |company: &str| {
        let mut m = with(&[set(quote(), "company", json!(company))], &[]);
        m[SALES]["module"]["depends"] = json!(["contacts", "base"]);
        let fields = m[SALES]["models"][ORDER]["fields"].as_array_mut();
        if let Some(f) = fields {
            f.push(json!({"name": "company", "stable_id": 90, "label": "Company", "help": "Which company sells",
                          "type": {"kind": "ref", "target": "base:company"}}));
        }
        m.push(base.clone());
        m
    };
    assert_eq!(findings(install("company")), []);
    assert_eq!(
        findings(install("currency")),
        [(
            code::MAIL_COMPANY,
            "sales".to_owned(),
            format!("{AT}/company")
        )]
    );
}
