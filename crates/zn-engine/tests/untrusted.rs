//! The AI contract's `untrusted` field flag (docs/decisions.md 7.19 part 6): on a field of every kind
//! of the fixture installation, alone, a kind that holds text is clean and every other kind gives
//! exactly one `ZN-E251`; a text field whose value module code or the framework gives (a secret, a
//! compute stored or not, a function default, a sequence) gives exactly one `ZN-E450`; the clean flag
//! reaches the registry, and a manifest without it serializes as before.

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;

const CONTACTS: usize = 0;
const SALES: usize = 1;
const SALES_INVOICING: usize = 3;
/// `contacts:contact`, whose fields cover most kinds.
const CONTACT: &str = "/models/1";
/// The index a field appended to `contacts:contact` gets (the fixture has 16).
const PROBE: usize = 16;

fn manifests(m: Vec<Json>) -> Vec<Manifest> {
    m.into_iter().map(manifest).collect()
}

fn findings(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let mut found: Vec<_> = check(&manifests(m))
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS && f.code != code::CHECK_NOT_PLANNED)
        .map(|f| (f.code, f.module, f.pointer))
        .collect();
    found.sort();
    found
}

fn obj(value: &mut Json) -> &mut serde_json::Map<String, Json> {
    value
        .as_object_mut()
        .unwrap_or_else(|| panic!("not an object"))
}

/// The fixture installation with field `i` of model `model` of module `module` flagged untrusted.
fn flagged(module: usize, model: &str, i: usize) -> Vec<Json> {
    let mut m = all_json();
    let field = m[module]
        .pointer_mut(&format!("{model}/fields/{i}"))
        .unwrap_or_else(|| panic!("no field {model}/fields/{i}"));
    obj(field).insert("untrusted".to_owned(), json!(true));
    m
}

/// The fixture installation with an untrusted field `probe` of `kind`, with `extra` keys, appended to
/// `contacts:contact`.
fn probe(kind: &Json, extra: &Json) -> Vec<Json> {
    let mut m = all_json();
    let mut field = json!({"name": "probe", "stable_id": 99, "label": "Probe",
                           "help": "A field under test", "type": kind, "untrusted": true});
    for (key, value) in extra.as_object().into_iter().flatten() {
        obj(&mut field).insert(key.clone(), value.clone());
    }
    m[CONTACTS]
        .pointer_mut(&format!("{CONTACT}/fields"))
        .and_then(Json::as_array_mut)
        .unwrap_or_else(|| panic!("no fields"))
        .push(field);
    m
}

fn at(model: &str, i: usize) -> String {
    format!("{model}/fields/{i}/untrusted")
}

/// Every kind but a text-holding one gives exactly one `ZN-E251` at the flag's pointer.
#[test]
fn a_kind_without_text_is_refused() {
    let no_pii = json!({});
    let contact = |i: usize| (flagged(CONTACTS, CONTACT, i), at(CONTACT, i), "contacts");
    let cases = [
        // bool, enum, ref, children, ref_many, decimal, date, datetime, int, as the fixture has them.
        contact(2),
        contact(3),
        contact(4),
        contact(5),
        contact(6),
        contact(7),
        contact(8),
        contact(9),
        contact(11),
        // A computed int: the kind comes first, so ZN-E251 and not ZN-E450.
        contact(15),
        // money, on an order line.
        (flagged(SALES, "/models/2", 4), at("/models/2", 4), "sales"),
        // A date with a function default: the kind again first.
        (flagged(SALES, "/models/1", 3), at("/models/1", 3), "sales"),
        // An extension field (a link) points into the extension.
        (
            flagged(SALES_INVOICING, "/extensions/0", 0),
            at("/extensions/0", 0),
            "sales_invoicing",
        ),
    ];
    let mut wrong = Vec::new();
    for (m, pointer, module) in cases {
        let found = findings(m);
        if found != [(code::UNTRUSTED_KIND, module.to_owned(), pointer.clone())] {
            wrong.push(format!("{pointer}: got {found:?}"));
        }
    }
    let found = findings(probe(
        &json!({"kind": "money", "currency": "nope"}),
        &no_pii,
    ));
    assert!(
        found
            .iter()
            .any(|f| f.0 == code::UNTRUSTED_KIND && f.2 == at(CONTACT, PROBE)),
        "{found:?}"
    );
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Every kind that holds text passes with the flag alone, beside `pii`, `ai`, `sensitive`, `readonly`,
/// `required` and a literal default.
#[test]
fn a_kind_with_text_is_clean() {
    let mut cases = vec![
        // string, email, text (pii and ai), json, as the fixture has them.
        flagged(CONTACTS, CONTACT, 0),
        flagged(CONTACTS, CONTACT, 1),
        flagged(CONTACTS, CONTACT, 10),
        flagged(CONTACTS, CONTACT, 14),
    ];
    for kind in [
        json!({"kind": "rich_text"}),
        json!({"kind": "phone"}),
        json!({"kind": "url"}),
        json!({"kind": "file"}),
        json!({"kind": "string", "max": 40}),
    ] {
        cases.push(probe(&kind, &json!({"pii": true})));
    }
    cases.push(probe(
        &json!({"kind": "string"}),
        &json!({"pii": true, "sensitive": true}),
    ));
    cases.push(probe(
        &json!({"kind": "text"}),
        &json!({"pii": false, "readonly": true, "required": true, "default": "none"}),
    ));
    for (i, m) in cases.into_iter().enumerate() {
        let found = findings(m);
        assert!(found.is_empty(), "case {i}: {found:?}");
    }
}

/// A text field whose value comes from module code or the framework gives exactly one `ZN-E450`.
#[test]
fn a_value_from_code_is_refused() {
    let probe_at = at(CONTACT, PROBE);
    let mut numbered = flagged(SALES, "/models/1", 0);
    obj(&mut numbered[SALES]["models"][1]["fields"][0]).remove("required");
    numbered[SALES]["models"][1]["fields"][0]["sequence"] = json!({
        "kind": "gapless", "format": "SO-{n:4}", "reset": "never", "scope": [], "date": null,
        "assign": "create", "start": 1
    });
    obj(&mut numbered[SALES]["models"][1])
        .get_mut("constraints")
        .and_then(Json::as_array_mut)
        .unwrap_or_else(|| panic!("no constraints"))
        .remove(0);
    let mut defaulted = all_json();
    defaulted[SALES]["models"][1]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("no fields"))
        .push(
            json!({"name": "reference", "stable_id": 99, "label": "Reference",
                     "help": "Given when the order is made", "type": {"kind": "string"},
                     "pii": false, "default_function": "today", "untrusted": true}),
        );
    let cases = [
        // A secret, as the fixture has it.
        (flagged(CONTACTS, CONTACT, 13), at(CONTACT, 13), "contacts"),
        (
            probe(
                &json!({"kind": "string"}),
                &json!({"pii": false, "readonly": true,
                        "compute": {"function": "computeScore", "depends": ["tags"], "store": true}}),
            ),
            probe_at.clone(),
            "contacts",
        ),
        (
            probe(
                &json!({"kind": "text"}),
                &json!({"pii": false, "readonly": true,
                        "compute": {"function": "computeScore", "depends": ["tags"]}}),
            ),
            probe_at,
            "contacts",
        ),
        (defaulted, at("/models/1", 7), "sales"),
        (numbered, at("/models/1", 0), "sales"),
    ];
    let mut wrong = Vec::new();
    for (m, pointer, module) in cases {
        let found = findings(m);
        if found != [(code::UNTRUSTED_SOURCE, module.to_owned(), pointer.clone())] {
            wrong.push(format!("{pointer}: got {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A secret of a kind that cannot hold one (`ZN-E139`) and holds no text gives `ZN-E251` and never
/// `ZN-E450`: one finding of the flag per field.
#[test]
fn one_finding_of_the_flag_per_field() {
    let found = findings(probe(&json!({"kind": "int"}), &json!({"secret": true})));
    let flag: Vec<_> = found
        .iter()
        .filter(|f| f.0 == code::UNTRUSTED_KIND || f.0 == code::UNTRUSTED_SOURCE)
        .collect();
    assert_eq!(
        flag,
        [&(
            code::UNTRUSTED_KIND,
            "contacts".to_owned(),
            at(CONTACT, PROBE)
        )],
        "{found:?}"
    );
}

/// The clean flag reaches `registry::Field::untrusted`; a field without it reads false.
#[test]
fn the_flag_reaches_the_registry() {
    let reg = Registry::load(
        &manifests(flagged(CONTACTS, CONTACT, 10)),
        &Catalog::default(),
    )
    .unwrap_or_else(|e| panic!("{e:#?}"));
    let contact = reg
        .model("contacts:contact")
        .unwrap_or_else(|| panic!("no contact model"));
    let notes = contact.field("notes").unwrap_or_else(|| panic!("no notes"));
    assert!(notes.untrusted);
    let name = contact.field("name").unwrap_or_else(|| panic!("no name"));
    assert!(!name.untrusted);
}

/// The flag is written only when set: a manifest without it serializes byte-identical, and one with it
/// round-trips.
#[test]
fn the_flag_is_written_only_when_set() {
    for src in [common::CONTACTS, common::SALES] {
        let read: Manifest = serde_json::from_str(src).unwrap_or_else(|e| panic!("{e}"));
        let text = serde_json::to_string(&read).unwrap_or_else(|e| panic!("{e}"));
        assert!(!text.contains("\"untrusted\""), "{text}");
        let again: Manifest = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(again, read);
    }
    let m = manifests(flagged(CONTACTS, CONTACT, 10));
    let contacts = m.first().unwrap_or_else(|| panic!("no manifest"));
    let value = serde_json::to_value(contacts).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(value["models"][1]["fields"][10]["untrusted"], json!(true));
    let none = serde_json::to_value(&manifests(all_json())[0]).unwrap_or_else(|e| panic!("{e}"));
    assert!(none["models"][1]["fields"][10].get("untrusted").is_none());
}
