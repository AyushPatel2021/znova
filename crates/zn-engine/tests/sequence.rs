//! The sequence declarations (docs/decisions.md 7.17 part 2): one mistake on the fixture's numbered
//! `sales:order.number` gives exactly its `zn check` findings (`ZN-E430`-`ZN-E439`), the clean
//! declaration gives none, the registry carries the declaration with every default filled, and the
//! format parser and renderer pass the shared vectors (`spec/vectors/sequence.json`).

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::manifest::{Assign, Date, Format, FormatError, Manifest, Reset, SequenceKind};
use zn_engine::physical::Catalog;
use zn_engine::registry::{DateFill, Field, Model, Registry};

const SALES: usize = 1;
const ORDER: &str = "/models/1";
const LINE: &str = "/models/2";
/// `sales:order.number`, the numbered field.
const NUMBER: &str = "/models/1/fields/0";
const STATE: &str = "/models/1/fields/2";

fn at(rest: &str) -> String {
    format!("{NUMBER}/sequence{rest}")
}

/// The fixture installation with the order's number numbered as the sales example numbers it, less the
/// company scope the fixture has no field for: `required` and the `number_unique` rule gone.
fn numbered() -> Vec<Json> {
    let mut m = all_json();
    let number = &mut m[SALES]["models"][1]["fields"][0];
    obj(number).remove("required");
    obj(number).insert("sequence".to_owned(), sequence());
    m[SALES]["models"][1]["constraints"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("no constraints"))
        .remove(0);
    m
}

fn sequence() -> Json {
    json!({
        "kind": "gapless", "format": "SO-{yy}{month}-{n:4}", "reset": "month",
        "scope": ["customer"], "date": "ordered_on",
        "assign": {"when": {"state": ["confirmed"]}}, "start": 1
    })
}

fn obj(value: &mut Json) -> &mut serde_json::Map<String, Json> {
    value
        .as_object_mut()
        .unwrap_or_else(|| panic!("not an object"))
}

/// The value at `ptr` of the sales fixture, created when its parent is an object.
fn set(m: &mut [Json], ptr: &str, value: Json) {
    if let Some(slot) = m[SALES].pointer_mut(ptr) {
        *slot = value;
        return;
    }
    let (parent, key) = ptr
        .rsplit_once('/')
        .unwrap_or_else(|| panic!("{ptr} is not a pointer"));
    let parent = m[SALES]
        .pointer_mut(parent)
        .unwrap_or_else(|| panic!("no object at {parent}"));
    obj(parent).insert(key.to_owned(), value);
}

/// Append a field to a model of the sales fixture.
fn add_field(m: &mut [Json], model: &str, field: Json) {
    m[SALES]
        .pointer_mut(&format!("{model}/fields"))
        .and_then(Json::as_array_mut)
        .unwrap_or_else(|| panic!("{model} has no fields"))
        .push(field);
}

fn manifests(m: Vec<Json>) -> Vec<Manifest> {
    m.into_iter().map(manifest).collect()
}

/// The sequence findings (`ZN-E43x`) as (code, module, pointer), sorted.
fn findings(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let mut found: Vec<_> = check(&manifests(m))
        .into_iter()
        .filter(|f| f.code.starts_with("ZN-E43"))
        .map(|f| (f.code, f.module, f.pointer))
        .collect();
    found.sort();
    found
}

fn sales(list: &[(&'static str, &str)]) -> Vec<(&'static str, String, String)> {
    let mut out: Vec<_> = list
        .iter()
        .map(|(c, p)| (*c, "sales".to_owned(), (*p).to_owned()))
        .collect();
    out.sort();
    out
}

/// One change to the numbered fixture and the findings it gives.
fn one(change: impl FnOnce(&mut Vec<Json>)) -> Vec<(&'static str, String, String)> {
    let mut m = numbered();
    change(&mut m);
    findings(m)
}

#[test]
fn the_numbered_fixture_is_clean_and_the_registry_carries_the_declaration() {
    let m = numbered();
    let plain: Vec<_> = check(&manifests(all_json()))
        .into_iter()
        .map(|f| (f.code, f.pointer))
        .collect();
    let with: Vec<_> = check(&manifests(m.clone()))
        .into_iter()
        .map(|f| (f.code, f.pointer))
        .collect();
    assert_eq!(with, plain, "numbering the order adds no finding");
    let reg = Registry::load(&manifests(m), &Catalog::default())
        .unwrap_or_else(|f| panic!("the numbered fixture loads: {f:#?}"));
    let order = reg
        .model("sales:order")
        .unwrap_or_else(|| panic!("sales:order"));
    let seq = order
        .field("number")
        .and_then(|f| f.sequence.clone())
        .unwrap_or_else(|| panic!("number is numbered"));
    assert_eq!(seq.kind, SequenceKind::Gapless);
    assert_eq!(seq.reset, Reset::Month);
    assert_eq!(seq.scope, ["customer"]);
    assert_eq!(seq.date.as_deref(), Some("ordered_on"));
    assert!(matches!(&seq.assign, Assign::When(w) if w["state"] == ["confirmed"]));
    assert_eq!(seq.start, 1);
    assert!(
        order
            .field("customer")
            .is_some_and(|f| f.sequence.is_none())
    );
}

#[test]
fn only_a_string_field_is_numbered_and_start_is_in_range() {
    let found = one(|m| {
        set(m, &format!("{STATE}/sequence"), sequence());
    });
    assert_eq!(
        found,
        sales(&[(code::SEQUENCE, &format!("{STATE}/sequence"))])
    );
    for start in [0_u64, 1_000_000_000_000_000_000] {
        let found = one(|m| set(m, &at("/start"), json!(start)));
        assert_eq!(found, sales(&[(code::SEQUENCE, &at("/start"))]), "{start}");
    }
    let top = one(|m| set(m, &at("/start"), json!(999_999_999_999_999_999_u64)));
    assert_eq!(top, sales(&[]));
}

#[test]
fn a_malformed_format_is_refused_once() {
    for format in [
        "SO-{x}",
        "SO",
        "{n}{n}",
        "{n:0}",
        "{n:19}",
        "A{",
        "A}",
        "A\u{7}{n}",
    ] {
        let found = one(|m| {
            set(m, &at("/format"), json!(format));
            set(m, &at("/reset"), json!("never"));
        });
        assert_eq!(
            found,
            sales(&[(code::SEQUENCE_FORMAT, &at("/format"))]),
            "{format}"
        );
    }
    // 64 characters is the most a format may have.
    for (letters, want) in [
        (61, vec![]),
        (62, vec![(code::SEQUENCE_FORMAT, at("/format"))]),
    ] {
        let long = format!("{}{{n}}", "A".repeat(letters));
        let found = one(|m| {
            set(m, &at("/format"), json!(long));
            set(m, &at("/reset"), json!("never"));
            obj(m[SALES]
                .pointer_mut(&format!("{NUMBER}/type"))
                .unwrap_or_else(|| panic!("type")))
            .remove("max");
        });
        let want: Vec<(&str, &str)> = want.iter().map(|(c, p)| (*c, p.as_str())).collect();
        assert_eq!(found, sales(&want), "{letters}");
    }
}

#[test]
fn the_format_shows_the_period_it_resets_in() {
    for (format, reset) in [
        ("SO-{n}", "year"),
        ("SO-{month}-{n}", "month"),
        ("SO-{yy}-{n}", "month"),
        ("SO-{year}{month}-{n}", "day"),
    ] {
        let found = one(|m| {
            set(m, &at("/format"), json!(format));
            set(m, &at("/reset"), json!(reset));
        });
        assert_eq!(
            found,
            sales(&[(code::SEQUENCE_RESET, &at("/reset"))]),
            "{format} {reset}"
        );
    }
    for (format, reset) in [
        ("{n}", "never"),
        ("{yy}{n}", "year"),
        ("{year}{month}{day}{n}", "day"),
    ] {
        let found = one(|m| {
            set(m, &at("/format"), json!(format));
            set(m, &at("/reset"), json!(reset));
        });
        assert_eq!(found, sales(&[]), "{format} {reset}");
    }
}

#[test]
fn the_length_holds_the_widest_number() {
    // "SO-{yy}{month}-{n:4}" is 3 + 2 + 2 + 1 + 18 = 26 characters at its widest.
    let found = one(|m| set(m, &format!("{NUMBER}/type/max"), json!(25)));
    assert_eq!(found, sales(&[(code::SEQUENCE_LENGTH, &at(""))]));
    let found = one(|m| set(m, &format!("{NUMBER}/type/max"), json!(26)));
    assert_eq!(found, sales(&[]));
}

#[test]
fn a_scope_field_must_pick_a_series() {
    for name in ["nope", "number", "total", "lines", "invoices"] {
        let found = one(|m| set(m, &at("/scope"), json!([name])));
        assert_eq!(
            found,
            sales(&[(code::SEQUENCE_SCOPE, &at("/scope/0"))]),
            "{name}"
        );
    }
    let found = one(|m| set(m, &at("/scope"), json!(["customer", "customer"])));
    assert_eq!(found, sales(&[(code::SEQUENCE_SCOPE, &at("/scope/1"))]));
    let found = one(|m| {
        set(
            m,
            &at("/scope"),
            json!(["customer", "state", "currency", "ordered_on", "number"]),
        );
    });
    // Five fields, and three of them cannot pick a series (`state` numbers the record).
    assert_eq!(
        found,
        sales(&[
            (code::SEQUENCE_SCOPE, &at("/scope")),
            (code::SEQUENCE_SCOPE, &at("/scope/1")),
            (code::SEQUENCE_SCOPE, &at("/scope/3")),
            (code::SEQUENCE_SCOPE, &at("/scope/4")),
        ])
    );
    let found = one(|m| {
        add_field(
            m,
            ORDER,
            json!({"name": "code", "stable_id": 8, "label": "Code", "help": "A code",
            "type": {"kind": "string"}, "pii": true}),
        );
        set(m, &at("/scope"), json!(["code"]));
    });
    assert_eq!(
        found,
        sales(&[(code::SEQUENCE_SCOPE, &at("/scope/0"))]),
        "personal"
    );
    let ok = one(|m| set(m, &at("/scope"), json!(["customer", "currency"])));
    assert_eq!(ok, sales(&[]));
}

#[test]
fn a_sequence_of_either_kind_cannot_be_scoped_by_a_formula() {
    let weight = json!({"name": "weight", "stable_id": 8, "label": "Weight", "help": "A weight",
        "type": {"kind": "int"}, "readonly": true,
        "compute": {"function": "computeWeight", "depends": ["state"], "store": true,
                    "formula": {"field": "state"}}});
    let found = one(|m| {
        add_field(m, ORDER, weight.clone());
        set(m, &at("/kind"), json!("fast"));
        set(m, &at("/assign"), json!("create"));
        set(m, &at("/scope"), json!(["weight"]));
    });
    assert_eq!(found, sales(&[(code::SEQUENCE_SCOPE, &at("/scope/0"))]));
    let gapless = one(|m| {
        add_field(m, ORDER, weight);
        set(m, &at("/scope"), json!(["weight"]));
    });
    assert_eq!(
        gapless,
        sales(&[(code::SEQUENCE_SCOPE, &at("/scope/0"))]),
        "a recompute would move the series of a gapless number too (#558)"
    );
}

#[test]
fn the_series_date_is_a_stored_plain_date() {
    for name in ["nope", "state", "total"] {
        let found = one(|m| set(m, &at("/date"), json!(name)));
        assert_eq!(
            found,
            sales(&[(code::SEQUENCE_DATE, &at("/date"))]),
            "{name}"
        );
    }
    let found = one(|m| {
        set(
            m,
            &format!("{ORDER}/fields/3/compute"),
            json!({"function": "computeOrderedOn", "depends": ["state"], "store": true}),
        );
        obj(m[SALES]
            .pointer_mut(&format!("{ORDER}/fields/3"))
            .unwrap_or_else(|| panic!("f")))
        .remove("default_function");
    });
    assert_eq!(
        found,
        sales(&[(code::SEQUENCE_DATE, &at("/date"))]),
        "computed"
    );
    let found = one(|m| set(m, &format!("{ORDER}/fields/3/type/kind"), json!("datetime")));
    assert_eq!(
        found,
        sales(&[(code::SEQUENCE_DATE, &at("/date"))]),
        "datetime"
    );
    let none = one(|m| set(m, &at("/date"), Json::Null));
    assert_eq!(none, sales(&[]));
}

#[test]
fn assign_when_names_one_stored_enum_and_its_values() {
    let found = one(|m| set(m, &at("/kind"), json!("fast")));
    assert_eq!(found, sales(&[(code::SEQUENCE_ASSIGN, &at("/assign"))]));
    let found = one(|m| {
        set(
            m,
            &at("/assign"),
            json!({"when": {"state": ["confirmed"], "currency": ["x"]}}),
        );
    });
    // Two fields, and `currency` is no enum.
    assert_eq!(
        found,
        sales(&[
            (code::SEQUENCE_ASSIGN, &at("/assign/when")),
            (code::SEQUENCE_ASSIGN, &at("/assign/when/currency")),
        ])
    );
    let nine: Vec<String> = (0..9).map(|k| format!("v{k}")).collect();
    for values in [json!([]), json!(nine), json!(["confirmed", "confirmed"])] {
        let found = one(|m| set(m, &at("/assign/when/state"), values.clone()));
        let mut want = vec![(code::SEQUENCE_ASSIGN, at("/assign/when/state"))];
        if values.as_array().is_some_and(|v| v.len() == 9) {
            want.extend((0..9).map(|k| {
                (
                    code::SEQUENCE_ASSIGN,
                    at(&format!("/assign/when/state/{k}")),
                )
            }));
        }
        let want: Vec<(&str, &str)> = want.iter().map(|(c, p)| (*c, p.as_str())).collect();
        assert_eq!(found, sales(&want), "{values}");
    }
    let found = one(|m| set(m, &at("/assign"), json!({"when": {"state": ["shipped"]}})));
    assert_eq!(
        found,
        sales(&[(code::SEQUENCE_ASSIGN, &at("/assign/when/state/0"))])
    );
    for name in ["nope", "ordered_on", "invoices"] {
        let found = one(|m| set(m, &at("/assign"), json!({"when": {name: ["x"]}})));
        assert_eq!(
            found,
            sales(&[(code::SEQUENCE_ASSIGN, &at(&format!("/assign/when/{name}")))]),
            "{name}"
        );
    }
    let create = one(|m| {
        set(m, &at("/kind"), json!("fast"));
        set(m, &at("/assign"), json!("create"));
    });
    assert_eq!(create, sales(&[]));
}

#[test]
fn a_numbered_field_declares_nothing_the_framework_fills() {
    let flags = [
        ("required", json!(true)),
        ("default", json!("SO-1")),
        ("default_function", json!("nextNumber")),
        (
            "compute",
            json!({"function": "computeNumber", "depends": ["state"], "store": true}),
        ),
        ("pii", json!(true)),
        ("sensitive", json!(true)),
        ("lookup", json!(true)),
    ];
    for (key, value) in flags {
        let found = one(|m| set(m, &format!("{NUMBER}/{key}"), value.clone()));
        assert_eq!(found, sales(&[(code::SEQUENCE_ALSO, &at(""))]), "{key}");
    }
    let found = one(|m| {
        m[SALES]["models"][1]["constraints"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("constraints"))
            .push(
                json!({"kind": "unique", "name": "number_unique", "fields": ["customer", "number"],
                         "message": "Order numbers are unique"}),
            );
    });
    assert_eq!(
        found,
        sales(&[(code::SEQUENCE_ALSO, &format!("{ORDER}/constraints/1"))])
    );
}

#[test]
fn nothing_stored_is_computed_from_a_number() {
    let reads = |depends: Json, store: bool| {
        json!({"name": "order_number", "stable_id": 6, "label": "Order number", "help": "Copied",
            "type": {"kind": "string"}, "pii": false, "readonly": true,
            "compute": {"function": "computeOrderNumber", "depends": depends, "store": store}})
    };
    let pointer = format!("{LINE}/fields/5/compute/depends/0");
    let found = one(|m| add_field(m, LINE, reads(json!(["order.number"]), true)));
    assert_eq!(
        found,
        sales(&[(code::SEQUENCE_COMPUTED, &pointer)]),
        "through a reference"
    );
    let label = json!({"name": "label", "stable_id": 8, "label": "Label", "help": "Shown",
        "type": {"kind": "string"}, "pii": false, "readonly": true,
        "compute": {"function": "computeLabel", "depends": ["state", "number"]}});
    let found = one(|m| {
        add_field(m, ORDER, label.clone());
        add_field(m, LINE, reads(json!(["order.label"]), true));
    });
    assert_eq!(
        found,
        sales(&[(code::SEQUENCE_COMPUTED, &pointer)]),
        "through a compute on read"
    );
    let shown = one(|m| {
        add_field(m, ORDER, label);
        add_field(m, LINE, reads(json!(["order.number"]), false));
    });
    assert_eq!(shown, sales(&[]), "computed on read only");
    // Two computes on read reading each other end the walk; a broken path is ZN-E137's.
    let cycle = one(|m| {
        for (name, other, id) in [("a", "b", 8), ("b", "a", 9)] {
            add_field(
                m,
                ORDER,
                json!({"name": name, "stable_id": id, "label": name, "help": "x",
                "type": {"kind": "string"}, "pii": false, "readonly": true,
                "compute": {"function": format!("compute{id}"), "depends": [other]}}),
            );
        }
        add_field(
            m,
            LINE,
            reads(json!(["order.a", "order.nope", "nope.x"]), true),
        );
    });
    assert_eq!(cycle, sales(&[]));
    let unnumbered = findings({
        let mut m = all_json();
        add_field(&mut m, LINE, reads(json!(["order.number"]), true));
        m
    });
    assert_eq!(unnumbered, sales(&[]), "no numbered field, nothing to read");
}

// ── The shared vectors (spec/vectors/sequence.json) ──

const VECTORS: &str = include_str!("../../../spec/vectors/sequence.json");

fn vectors(section: &str) -> Vec<Json> {
    let all: Json = serde_json::from_str(VECTORS).unwrap_or_else(|e| panic!("vectors: {e}"));
    all[section]
        .as_array()
        .unwrap_or_else(|| panic!("vectors have no {section}"))
        .clone()
}

fn text<'a>(case: &'a Json, key: &str) -> &'a str {
    case[key]
        .as_str()
        .unwrap_or_else(|| panic!("{case} has no {key}"))
}

fn date(case: &Json) -> Date {
    Date::parse(text(case, "date")).unwrap_or_else(|| panic!("{case}: a valid date"))
}

fn reset(case: &Json) -> Reset {
    serde_json::from_value(case["reset"].clone()).unwrap_or_else(|e| panic!("{case}: {e}"))
}

fn format(case: &Json) -> Format {
    Format::parse(text(case, "format")).unwrap_or_else(|e| panic!("{case}: {e}"))
}

#[test]
fn every_vector_renders_refuses_and_keys_alike() {
    for case in vectors("render") {
        let n: u64 = text(&case, "n")
            .parse()
            .unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(
            format(&case).render(n, date(&case)),
            text(&case, "text"),
            "{case}"
        );
    }
    for case in vectors("refused") {
        let why = match Format::parse(text(&case, "format")) {
            Ok(_) => panic!("{case} parsed"),
            Err(FormatError::TooLong(_)) => "too_long",
            Err(FormatError::NotPrintable(_)) => "not_printable",
            Err(FormatError::UnpairedBrace) => "unpaired_brace",
            Err(FormatError::UnknownPart(_)) => "unknown_part",
            Err(FormatError::Width(_)) => "width",
            Err(FormatError::NoCounter) => "no_counter",
            Err(FormatError::TwoCounters) => "two_counters",
        };
        assert_eq!(why, text(&case, "error"), "{case}");
    }
    for case in vectors("resets") {
        assert_eq!(
            Some(format(&case).shows(reset(&case))),
            case["shows"].as_bool(),
            "{case}"
        );
    }
    for case in vectors("widest") {
        assert_eq!(
            u64::try_from(format(&case).widest()).ok(),
            case["chars"].as_u64(),
            "{case}"
        );
    }
    for case in vectors("periods") {
        assert_eq!(
            reset(&case).period(date(&case)),
            text(&case, "key"),
            "{case}"
        );
    }
    for case in vectors("dates") {
        assert_eq!(
            Some(Date::parse(text(&case, "date")).is_some()),
            case["valid"].as_bool(),
            "{case}"
        );
    }
    assert!(
        !vectors("scopes").is_empty(),
        "the scope keys are SQ1's to render in SQL"
    );
}

// ── Review of the contract | sequences SQ0 ──

/// `sales_invoicing`, the bridge module extending `sales:order` (extension 0) and `invoicing:invoice`
/// (extension 1).
const BRIDGE: usize = 3;

/// The sequence findings with their messages, as (code, module, pointer, message), sorted.
fn messages(m: Vec<Json>) -> Vec<(&'static str, String, String, String)> {
    let mut found: Vec<_> = check(&manifests(m))
        .into_iter()
        .filter(|f| f.code.starts_with("ZN-E43"))
        .map(|f| (f.code, f.module, f.pointer, f.message))
        .collect();
    found.sort();
    found
}

#[test]
fn a_personal_or_sensitive_date_or_when_field_is_refused() {
    let date = format!("{ORDER}/fields/3");
    for flags in [
        json!({"pii": true}),
        json!({"pii": true, "sensitive": true}),
    ] {
        let found = one(|m| {
            for (k, v) in flags.as_object().unwrap_or_else(|| panic!("flags")) {
                set(m, &format!("{date}/{k}"), v.clone());
            }
        });
        assert_eq!(
            found,
            sales(&[(code::SEQUENCE_DATE, &at("/date"))]),
            "date {flags}"
        );
        let found = one(|m| {
            for (k, v) in flags.as_object().unwrap_or_else(|| panic!("flags")) {
                set(m, &format!("{STATE}/{k}"), v.clone());
            }
        });
        assert_eq!(
            found,
            sales(&[(code::SEQUENCE_ASSIGN, &at("/assign/when/state"))]),
            "when {flags}"
        );
    }
}

#[test]
fn the_when_field_and_another_number_pick_no_series() {
    let found = one(|m| set(m, &at("/scope"), json!(["customer", "state"])));
    assert_eq!(found, sales(&[(code::SEQUENCE_SCOPE, &at("/scope/1"))]));
    let found = one(|m| {
        add_field(
            m,
            ORDER,
            json!({"name": "ref_code", "stable_id": 8, "label": "Reference", "help": "A reference",
            "type": {"kind": "string"}, "pii": false,
            "sequence": {"kind": "gapless", "format": "R{n}", "reset": "never", "scope": [],
                         "date": null, "assign": "create", "start": 1}}),
        );
        set(m, &at("/scope"), json!(["ref_code"]));
    });
    assert_eq!(found, sales(&[(code::SEQUENCE_SCOPE, &at("/scope/0"))]));
    // A field the module does not number may pick the series alongside one it does.
    let ok = one(|m| set(m, &at("/scope"), json!(["customer", "currency"])));
    assert_eq!(ok, sales(&[]));
}

#[test]
fn a_scope_field_of_a_module_not_in_depends_is_refused() {
    let mut m = numbered();
    m[BRIDGE]["extensions"][0]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("no extension fields"))
        .push(
            json!({"name": "channel", "stable_id": 2, "label": "Channel",
            "help": "Where the order came in",
            "type": {"kind": "enum", "values": [{"key": "shop", "label": "Shop"}]}}),
        );
    set(&mut m, &at("/scope"), json!(["channel"]));
    let found = messages(m);
    assert_eq!(found.len(), 1, "{found:#?}");
    let (code, module, pointer, message) = &found[0];
    assert_eq!(
        (*code, module.as_str(), pointer.as_str()),
        (code::SEQUENCE_SCOPE, "sales", at("/scope/0").as_str())
    );
    assert!(
        message.contains(
            r#""channel" is declared by "sales_invoicing", which "sales" does not list in depends"#
        ),
        "{message}"
    );
}

#[test]
fn a_numbered_field_added_through_an_extension_is_checked() {
    let bill = |scope: Json| {
        json!({"name": "bill_code", "stable_id": 2, "label": "Bill code", "help": "The bill's number",
            "type": {"kind": "string", "max": 20}, "pii": false,
            "sequence": {"kind": "gapless", "format": "B-{n:5}", "reset": "never", "scope": scope,
                         "date": null, "assign": "create", "start": 1}})
    };
    let with = |field: Json| {
        let mut m = numbered();
        m[BRIDGE]["extensions"][1]["fields"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("no extension fields"))
            .push(field);
        m
    };
    let clean = with(bill(json!(["customer"])));
    assert_eq!(findings(clean.clone()), vec![]);
    let reg = Registry::load(&manifests(clean), &Catalog::default())
        .unwrap_or_else(|f| panic!("the extended fixture loads: {f:#?}"));
    let seq = reg
        .model("invoicing:invoice")
        .and_then(|m| m.field("bill_code"))
        .and_then(|f| f.sequence.clone())
        .unwrap_or_else(|| panic!("bill_code is numbered"));
    assert_eq!(seq.scope, ["customer"]);
    let found = findings(with(bill(json!(["nope"]))));
    assert_eq!(
        found,
        vec![(
            code::SEQUENCE_SCOPE,
            "sales_invoicing".to_owned(),
            "/extensions/1/fields/1/sequence/scope/0".to_owned()
        )]
    );
}

// ── the draw's kind | #557 ──

#[test]
fn the_draw_carries_the_declared_kind() {
    for (declared, want) in [
        ("gapless", zn_sql::sequence::Kind::Gapless),
        ("fast", zn_sql::sequence::Kind::Fast),
    ] {
        let mut m = numbered();
        set(&mut m, &at("/kind"), json!(declared));
        set(&mut m, &at("/assign"), json!("create"));
        let reg = Registry::load(&manifests(m), &Catalog::default())
            .unwrap_or_else(|f| panic!("{declared} loads: {f:#?}"));
        let order = reg
            .model("sales:order")
            .unwrap_or_else(|| panic!("sales:order"));
        let drawn = order.numbered().unwrap_or_else(|e| panic!("{e}"));
        let kinds: Vec<_> = drawn.iter().map(|(_, n)| n.kind).collect();
        assert_eq!(kinds, [want], "{declared}");
    }
}

// ── scope fields a write could move | #558 ──

/// The `ZN-E433` findings of one change to the numbered fixture, with their message and fix.
fn scope_findings(change: impl FnOnce(&mut Vec<Json>)) -> Vec<(String, String, String)> {
    let mut m = numbered();
    change(&mut m);
    check(&manifests(m))
        .into_iter()
        .filter(|f| f.code == code::SEQUENCE_SCOPE)
        .map(|f| (f.pointer, f.message, f.fix.unwrap_or_default()))
        .collect()
}

/// An int field of the order computed and stored, by logic alone or with a formula.
fn computed_scope(formula: bool) -> Json {
    let mut compute = json!({"function": "computeBand", "depends": ["state"], "store": true});
    if formula {
        obj(&mut compute).insert("formula".to_owned(), json!({"field": "state"}));
    }
    json!({"name": "band", "stable_id": 8, "label": "Band", "help": "A band",
        "type": {"kind": "int"}, "readonly": true, "compute": compute})
}

/// A reference of the order to a currency, deleted as `on_delete` says (the default when none).
fn currency_ref(on_delete: Option<&str>) -> Json {
    let mut kind = json!({"kind": "ref", "target": "sales:currency"});
    if let Some(on_delete) = on_delete {
        obj(&mut kind).insert("on_delete".to_owned(), json!(on_delete));
    }
    json!({"name": "billed_in", "stable_id": 8, "label": "Billed in", "help": "Currency billed in",
        "type": kind, "index": true})
}

#[test]
fn a_computed_scope_field_is_refused_for_a_gapless_sequence() {
    for formula in [false, true] {
        let found = scope_findings(|m| {
            add_field(m, ORDER, computed_scope(formula));
            set(m, &at("/scope"), json!(["customer", "band"]));
        });
        assert_eq!(found.len(), 1, "formula {formula}: {found:?}");
        let (pointer, message, fix) = &found[0];
        assert_eq!(pointer, &at("/scope/1"));
        assert!(
            message.contains("\"band\" is computed, so a recompute could move"),
            "{message}"
        );
        assert!(message.contains("give it a default function"), "{message}");
        assert!(fix.contains("customer") && !fix.contains("band"), "{fix}");
    }
}

#[test]
fn a_fast_sequence_scoped_by_a_formula_is_refused_as_computed() {
    let found = scope_findings(|m| {
        add_field(m, ORDER, computed_scope(true));
        set(m, &at("/kind"), json!("fast"));
        set(m, &at("/assign"), json!("create"));
        set(m, &at("/scope"), json!(["band"]));
    });
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, at("/scope/0"));
    assert!(found[0].1.contains("is computed"), "{}", found[0].1);
}

#[test]
fn a_scope_reference_set_to_null_by_a_delete_is_refused() {
    let found = scope_findings(|m| {
        add_field(m, ORDER, currency_ref(Some("set_null")));
        set(m, &at("/scope"), json!(["billed_in"]));
    });
    assert_eq!(found.len(), 1, "{found:?}");
    let (pointer, message, fix) = &found[0];
    assert_eq!(pointer, &at("/scope/0"));
    assert!(
        message.contains("\"billed_in\" is set to null when the record it points at is deleted"),
        "{message}"
    );
    assert!(message.contains("use restrict or cascade"), "{message}");
    assert!(
        fix.contains("customer") && !fix.contains("billed_in"),
        "{fix}"
    );
}

#[test]
fn a_scope_reference_that_restricts_or_cascades_is_accepted() {
    for on_delete in [None, Some("restrict"), Some("cascade")] {
        let found = one(|m| {
            add_field(m, ORDER, currency_ref(on_delete));
            set(m, &at("/scope"), json!(["billed_in"]));
        });
        assert_eq!(found, sales(&[]), "{on_delete:?}");
    }
}

#[test]
fn a_computed_or_set_null_field_outside_the_scope_is_not_a_finding() {
    let found = one(|m| {
        add_field(m, ORDER, computed_scope(false));
        let mut billed = currency_ref(Some("set_null"));
        obj(&mut billed).insert("stable_id".to_owned(), json!(9));
        add_field(m, ORDER, billed);
    });
    assert_eq!(found, sales(&[]));
}

// ── the series dates a write fills | #1010 ──

/// The numbered order with `assign`, its registry loaded.
fn assigned(assign: &Json) -> Registry {
    let mut m = numbered();
    set(&mut m, &at("/assign"), assign.clone());
    Registry::load(&manifests(m), &Catalog::default())
        .unwrap_or_else(|f| panic!("{assign} loads: {f:#?}"))
}

/// An update fills the series date only when it writes the `when` enum at one of its values, and a
/// field numbered on create never at an update.
#[test]
fn an_update_fills_the_date_of_a_when_it_reaches() {
    let filled = |reg: &Registry, state: Option<&str>| {
        reg.model("sales:order")
            .unwrap_or_else(|| panic!("sales:order"))
            .date_fills(|name| state.filter(|_| name == "state"))
            .map(|f| (f.number.name.clone(), f.date.name.clone()))
            .collect::<Vec<_>>()
    };
    let on_state = assigned(&json!({"when": {"state": ["confirmed"]}}));
    assert_eq!(
        filled(&on_state, Some("confirmed")),
        [("number".to_owned(), "ordered_on".to_owned())]
    );
    for state in [None, Some("draft")] {
        assert!(filled(&on_state, state).is_empty(), "{state:?}");
    }
    let customer = on_state
        .model("sales:order")
        .unwrap_or_else(|| panic!("sales:order"))
        .date_fills(|name| (name == "customer").then_some("confirmed"))
        .count();
    assert_eq!(customer, 0, "another field at that key fills nothing");
    let on_create = assigned(&json!("create"));
    assert_eq!(
        filled(&on_create, Some("confirmed")),
        Vec::<(String, String)>::new()
    );
}

/// The fields to read with a record are the date and the number of every `when` field the update
/// writes, whatever the value; none for a field numbered on create.
#[test]
fn an_update_reads_the_date_and_number_of_the_when_fields_it_writes() {
    let reads = |reg: &Registry, writes: &str| {
        let order = reg
            .model("sales:order")
            .unwrap_or_else(|| panic!("sales:order"));
        let fills: Vec<DateFill<'_>> = order.date_fills_of(|name| name == writes).collect();
        DateFill::reads(&fills)
            .iter()
            .map(|f| f.name.clone())
            .collect::<Vec<_>>()
    };
    let on_state = assigned(&json!({"when": {"state": ["confirmed"]}}));
    assert_eq!(reads(&on_state, "state"), ["ordered_on", "number"]);
    assert_eq!(reads(&on_state, "ordered_on"), Vec::<String>::new());
    assert_eq!(
        reads(&assigned(&json!("create")), "state"),
        Vec::<String>::new()
    );
    // Two fields numbered from one date: the date is read once.
    let mut m = numbered();
    let mut second = m[SALES]["models"][1]["fields"][0].clone();
    obj(&mut second).insert("name".to_owned(), json!("file_number"));
    obj(&mut second).insert("stable_id".to_owned(), json!(90));
    add_field(&mut m, ORDER, second);
    let two = Registry::load(&manifests(m), &Catalog::default())
        .unwrap_or_else(|f| panic!("two numbers load: {f:#?}"));
    assert_eq!(
        reads(&two, "state"),
        ["ordered_on", "number", "file_number"]
    );
}

/// A created row draws at a `when` value, or always for a field numbered on create; a field without
/// a sequence never.
#[test]
fn a_create_draws_on_create_or_at_a_when_value() {
    let draws = |reg: &Registry, field: &str, state: Option<&str>| {
        reg.model("sales:order")
            .and_then(|m| m.field(field))
            .unwrap_or_else(|| panic!("{field}"))
            .sequence_draws(|name| state.filter(|_| name == "state"))
    };
    let on_state = assigned(&json!({"when": {"state": ["confirmed"]}}));
    assert!(draws(&on_state, "number", Some("confirmed")));
    assert!(!draws(&on_state, "number", Some("draft")));
    assert!(!draws(&on_state, "number", None));
    assert!(!draws(&on_state, "customer", Some("confirmed")));
    assert!(draws(&assigned(&json!("create")), "number", None));
}

/// An update fills the date of a record that has neither a date nor a number, and no other: one that
/// holds a number is not numbered again.
#[test]
fn a_date_is_filled_only_beside_a_null_number() {
    let reg = assigned(&json!({"when": {"state": ["confirmed"]}}));
    let fills = |order: &Model, null: &[&str]| {
        order
            .date_fills(|name| (name == "state").then_some("confirmed"))
            .filter(|f| f.fills(|field: &Field| null.contains(&field.name.as_str())))
            .count()
    };
    let order = reg
        .model("sales:order")
        .unwrap_or_else(|| panic!("sales:order"));
    for (null, filled) in [
        (&["ordered_on", "number"][..], 1),
        (&["ordered_on"][..], 0),
        (&["number"][..], 0),
        (&[][..], 0),
    ] {
        assert_eq!(fills(order, null), filled, "{null:?}");
    }
}

mod mutants {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const MUTANTS: [&str; 18] = [
        "size-no-top",
        "size-no-options",
        "size-any-class",
        "takes-any-type",
        "takes-every-size",
        "size-any-key",
        "judge-no-size-type",
        "judge-negative",
        "size-one-more",
        "fix-no-sizes",
        "target-any",
        "target-message",
        "blame-target",
        "blame-action",
        "unseen-action",
        "bound-code",
        "model-allowed",
        "not-a-reference",
    ];

    /// The newest `<dir>/<hash>/out/<name>-<hash>`.
    fn newest(dir: &Path, name: &str) -> PathBuf {
        let list = |d: &Path| -> Vec<PathBuf> {
            std::fs::read_dir(d).map_or_else(
                |_| Vec::new(),
                |r| r.filter_map(Result::ok).map(|f| f.path()).collect(),
            )
        };
        list(dir)
            .iter()
            .flat_map(|unit| list(&unit.join("out")))
            .filter(|p| {
                let file = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                p.extension().is_none()
                    && file.rsplit_once('-').is_some_and(|(stem, _)| stem == name)
            })
            .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
            .unwrap_or_else(|| panic!("no binary {name}"))
    }

    #[test]
    fn every_mutant_is_killed() {
        let exe = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));
        let dir = exe
            .ancestors()
            .nth(3)
            .unwrap_or_else(|| panic!("no folder"));
        let bins: Vec<PathBuf> = ["zn_engine", "views", "targets", "view_tree", "view_patches"]
            .iter()
            .map(|name| newest(dir, name))
            .collect();
        let killers = |mutant: &str| -> Vec<String> {
            let mut failed = Vec::new();
            for bin in &bins {
                let out = Command::new(bin)
                    .env("MUTANT", mutant)
                    .output()
                    .unwrap_or_else(|e| panic!("{e}"));
                let text = String::from_utf8_lossy(&out.stdout);
                let lines = text
                    .lines()
                    .filter(|l| l.ends_with("FAILED") && l.starts_with("test "));
                let names: Vec<String> = lines
                    .filter(|l| !l.starts_with("test result"))
                    .map(str::to_owned)
                    .collect();
                assert_eq!(names.is_empty(), out.status.success(), "{mutant}: {text}");
                failed.extend(names);
            }
            failed
        };
        assert_eq!(killers("none"), Vec::<String>::new());
        let report: Vec<String> = MUTANTS
            .iter()
            .map(|m| format!("{m}: {:?}", killers(m)))
            .collect();
        // Fails always, so that the report is in the log.
        panic!("REPORT\n{}", report.join("\n"));
    }
}
