//! Money and languages in the manifest (docs/decisions.md 7.20): each code at its pointer, beside the
//! case that passes. `ZN-E471` (a money target's result scale) has its scale table in `findings.rs`;
//! here it meets the currency cut.

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{Severity, check, code};
use zn_engine::manifest::Formula;
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;

/// Fixture indices of `all_json`.
const SALES: usize = 1;
const INVOICING: usize = 2;
const BRIDGE: usize = 3;

const FORMULAS: &str = include_str!("fixtures/formulas.json");

fn formulas_json() -> Json {
    serde_json::from_str(FORMULAS).unwrap_or_else(|e| panic!("{e}"))
}

fn at<'a>(m: &'a mut Json, ptr: &str) -> &'a mut Json {
    m.pointer_mut(ptr)
        .unwrap_or_else(|| panic!("no {ptr} in the fixture"))
}

/// Replace the value at `ptr`, or add the key when the parent object lacks it.
fn set(m: &mut Json, ptr: &str, value: Json) {
    if let Some(slot) = m.pointer_mut(ptr) {
        *slot = value;
        return;
    }
    let (parent, key) = ptr
        .rsplit_once('/')
        .unwrap_or_else(|| panic!("not a pointer"));
    at(m, parent)
        .as_object_mut()
        .unwrap_or_else(|| panic!("not an object"))
        .insert(key.to_owned(), value);
}

fn remove(m: &mut Json, ptr: &str, key: &str) {
    at(m, ptr)
        .as_object_mut()
        .unwrap_or_else(|| panic!("not an object"))
        .remove(key);
}

/// The errors of an installation as `(code, module, pointer)`.
fn errors(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.severity == Severity::Error)
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

fn installed(m: Vec<Json>) -> Registry {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:#?}"))
}

fn field(name: &str) -> Json {
    json!({"field": name})
}

/// The position of field `name` in model `model` of `m`.
fn index(m: &Json, model: usize, name: &str) -> usize {
    m["models"][model]["fields"]
        .as_array()
        .and_then(|f| f.iter().position(|f| f["name"] == name))
        .unwrap_or_else(|| panic!("no field {name}"))
}

/// The formula fixture with `formula` as the compute of field `name` of model `model` (`depends`
/// derived from it as the build does), and its errors as `(code, pointer)`.
fn formula_errors(model: usize, name: &str, formula: &Json) -> Vec<(&'static str, String)> {
    compute_errors(formulas_json(), model, name, formula, None)
}

/// `/models/<model>/fields/<i>/compute/formula` of field `name`.
fn formula_at(model: usize, name: &str) -> String {
    let i = index(&formulas_json(), model, name);
    format!("/models/{model}/fields/{i}/compute/formula")
}

const RECORD: usize = 0;
const LINE: usize = 3;

/// An operator node `op` over `args`, with `scale` when given (the values moved in, not copied).
fn op(op: &str, args: Vec<Json>, scale: Option<Json>) -> Json {
    let mut node = serde_json::Map::new();
    node.insert("op".to_owned(), Json::from(op));
    node.insert("args".to_owned(), Json::Array(args));
    if let Some(scale) = scale {
        node.insert("scale".to_owned(), scale);
    }
    Json::Object(node)
}

fn cut(arg: Json, scale: Json) -> Json {
    op("round", vec![arg], Some(scale))
}

fn sum(path: &str, of: &str) -> Json {
    json!({"op": "sum", "path": path, "of": field(of)})
}

fn add(a: Json, b: Json) -> Json {
    op("add", vec![a, b], None)
}

// ── ZN-E470 and ZN-E471: the currency cut and a money target's scale ──

#[test]
fn a_currency_cut_needs_a_money_target() {
    // `taxed` is decimal(18,2), `total` money in the record's currency.
    let taxed = formula_at(RECORD, "taxed");
    assert_eq!(
        formula_errors(RECORD, "taxed", &cut(field("amount"), json!("currency"))),
        vec![(code::CURRENCY_CUT, format!("{taxed}/scale"))]
    );
    // A cut deep inside the formula is refused where it is written.
    let inner = add(
        cut(field("price"), json!("currency")),
        json!({"value": "1"}),
    );
    assert_eq!(
        formula_errors(RECORD, "taxed", &cut(inner, json!(2))),
        vec![(code::CURRENCY_CUT, format!("{taxed}/args/0/args/0/scale"))]
    );
    // Into money it is the cut part 5 designs, rendered in SQL since MO2.
    assert_eq!(
        formula_errors(RECORD, "total", &cut(field("amount"), json!("currency"))),
        vec![]
    );
    let inner = add(cut(field("fee"), json!("currency")), json!({"value": "1"}));
    assert_eq!(
        formula_errors(RECORD, "total", &cut(inner.clone(), json!("currency"))),
        vec![]
    );
    // Digits on top of it are digits again, and refused at the formula (ZN-E471).
    assert_eq!(
        formula_errors(RECORD, "total", &cut(inner, json!(2))),
        vec![(code::MONEY_TARGET, formula_at(RECORD, "total"))]
    );
}

#[test]
fn a_money_target_takes_its_currency_or_a_whole_number() {
    let total = formula_at(RECORD, "total");
    let charges = sum("lines", "charge");
    // A sum of the children's money has no known scale: cut it, to the currency or to a whole number.
    assert_eq!(
        formula_errors(RECORD, "total", &charges),
        vec![(code::MONEY_TARGET, total.clone())]
    );
    assert_eq!(
        formula_errors(RECORD, "total", &cut(charges.clone(), json!("currency"))),
        vec![]
    );
    assert_eq!(
        formula_errors(RECORD, "total", &cut(charges.clone(), json!(0))),
        vec![]
    );
    assert_eq!(
        formula_errors(RECORD, "total", &cut(charges, json!(2))),
        vec![(code::MONEY_TARGET, total.clone())]
    );
    // The record's own money in its currency keeps the currency's scale, also added up, and times
    // a whole number.
    assert_eq!(formula_errors(RECORD, "total", &field("fee")), vec![]);
    assert_eq!(
        formula_errors(RECORD, "total", &add(field("fee"), field("fee"))),
        vec![]
    );
    let times = json!({"op": "mul", "args": [field("fee"), field("quantity")]});
    assert_eq!(formula_errors(RECORD, "total", &times), vec![]);
    // Times a rate it is no longer known.
    let rated = json!({"op": "mul", "args": [field("fee"), field("rate")]});
    assert_eq!(
        formula_errors(RECORD, "total", &rated),
        vec![(code::MONEY_TARGET, total)]
    );
    // Into a decimal, money has no known scale (`ZN-E270`) until it is cut to digits.
    assert_eq!(
        formula_errors(RECORD, "taxed", &field("fee")),
        vec![(code::FORMULA_SCALE, formula_at(RECORD, "taxed"))]
    );
    assert_eq!(
        formula_errors(RECORD, "taxed", &cut(field("fee"), json!(2))),
        vec![]
    );
}

// ── ZN-E472: money of two currencies ──

#[test]
fn a_formula_reads_money_of_one_currency() {
    // Into money, the children's money in a sum counts as the target's currency (D5).
    let both = cut(add(field("fee"), sum("lines", "charge")), json!("currency"));
    assert_eq!(formula_errors(RECORD, "total", &both), vec![]);
    // Into a decimal, it counts as its own currency field, which is not the record's.
    let taxed = formula_at(RECORD, "taxed");
    let mixed = cut(add(sum("lines", "charge"), field("fee")), json!(2));
    assert_eq!(
        formula_errors(RECORD, "taxed", &mixed),
        vec![(code::MONEY_MIX, format!("{taxed}/args/0/args/1"))]
    );
    // The same currency twice is fine, on the record or in one sum.
    let twice = cut(add(field("fee"), field("fee")), json!(2));
    assert_eq!(formula_errors(RECORD, "taxed", &twice), vec![]);
    let summed = cut(
        add(sum("lines", "charge"), sum("lines", "charge")),
        json!(2),
    );
    assert_eq!(formula_errors(RECORD, "taxed", &summed), vec![]);
    // Money through a reference is in that record's currency.
    let charge = formula_at(LINE, "charge");
    assert_eq!(
        formula_errors(LINE, "charge", &cut(field("record.fee"), json!("currency"))),
        vec![(code::MONEY_MIX, format!("{charge}/args/0"))]
    );
    // A formula into an int is refused as such (`ZN-E230`), its money not checked again.
    let mixed = cut(add(field("charge"), field("record.fee")), json!(0));
    assert_eq!(
        formula_errors(LINE, "count", &mixed),
        vec![(code::FORMULA, formula_at(LINE, "count"))]
    );
}

// ── ZN-E473: a money field's currency reference ──

#[test]
fn the_fixtures_are_clean_and_resolve_the_currency() {
    assert_eq!(errors(all_json()), vec![]);
    assert_eq!(errors(vec![formulas_json()]), vec![]);
    let reg = installed(all_json());
    let currency = reg.currency().unwrap_or_else(|| panic!("no currency"));
    assert_eq!(
        reg.get(currency.model).map(|m| m.id.as_str()),
        Some("sales:currency")
    );
    assert_eq!(
        (
            currency.code.as_str(),
            currency.decimals.as_str(),
            currency.symbol.as_deref()
        ),
        ("code", "decimals", None)
    );
}

#[test]
fn a_money_currency_is_a_required_reference_to_the_currency_model() {
    let total = "/models/1/fields/5/type/currency".to_owned();
    let mut m = all_json();
    remove(&mut m[SALES], "/models/1/fields/4", "required");
    assert_eq!(
        errors(m),
        vec![(code::CURRENCY_REF, "sales".to_owned(), total.clone())]
    );
    let mut m = all_json();
    set(
        &mut m[SALES],
        "/models/1/fields/4/type/target",
        json!("contacts:contact"),
    );
    assert_eq!(
        errors(m),
        vec![(code::CURRENCY_REF, "sales".to_owned(), total.clone())]
    );
    // No model declares the capability: every money field says so.
    let mut m = all_json();
    remove(&mut m[SALES], "/models/0", "capabilities");
    assert_eq!(
        errors(m),
        vec![
            (code::CURRENCY_REF, "sales".to_owned(), total),
            (
                code::CURRENCY_REF,
                "sales".to_owned(),
                "/models/2/fields/4/type/currency".to_owned()
            ),
        ]
    );
}

#[test]
fn a_money_argument_names_a_required_currency_argument() {
    let params = |required: bool, target: &str| {
        let mut m = all_json();
        set(
            &mut m[SALES],
            "/models/1/actions/0/params",
            json!([
                {"name": "currency", "label": "Currency", "help": "Of the fee", "required": required,
                 "type": {"kind": "ref", "target": target}},
                {"name": "fee", "label": "Fee", "help": "A fee",
                 "type": {"kind": "money", "currency": "currency"}}
            ]),
        );
        errors(m)
    };
    assert_eq!(params(true, "sales:currency"), vec![]);
    let at = "/models/1/actions/0/params/1/type/currency".to_owned();
    assert_eq!(
        params(false, "sales:currency"),
        vec![(code::CURRENCY_REF, "sales".to_owned(), at.clone())]
    );
    assert_eq!(
        params(true, "contacts:contact"),
        vec![(code::CURRENCY_REF, "sales".to_owned(), at)]
    );
}

// ── ZN-E474: the currency capability ──

#[test]
fn one_model_declares_the_currency_capability() {
    let mut m = all_json();
    let mut copy = m[SALES]["models"][0].clone();
    set(&mut copy, "/id", json!("sales:coin"));
    set(&mut copy, "/stable_id", json!(9));
    at(&mut m[SALES], "/models")
        .as_array_mut()
        .unwrap_or_else(|| panic!("no models"))
        .push(copy);
    // The second is refused; the money fields stay quiet (the capability is the mistake).
    assert_eq!(
        errors(m),
        vec![(
            code::CURRENCY_CAPABILITY,
            "sales".to_owned(),
            "/models/3/capabilities/currency".to_owned()
        )]
    );
    // Neither is the currency then.
    let mut m = all_json();
    let capability = m[SALES]["models"][0]["capabilities"].clone();
    set(&mut m[INVOICING], "/models/0/capabilities", capability);
    let found = errors(m);
    assert!(
        found
            .iter()
            .all(|(c, _, _)| *c == code::CURRENCY_CAPABILITY),
        "{found:?}"
    );
}

#[test]
fn the_capability_names_fields_that_fit_their_keys() {
    let refused = |change: fn(&mut Json), key: &str| {
        let mut m = all_json();
        change(&mut m[SALES]);
        assert_eq!(
            errors(m),
            vec![(
                code::CURRENCY_CAPABILITY,
                "sales".to_owned(),
                format!("/models/0/capabilities/currency/{key}")
            )],
            "{key}"
        );
    };
    refused(
        |s| set(s, "/models/0/capabilities/currency/code", json!("nope")),
        "code",
    );
    refused(|s| remove(s, "/models/0", "constraints"), "code");
    refused(|s| remove(s, "/models/0/fields/0", "required"), "code");
    refused(|s| remove(s, "/models/0/fields/1", "required"), "decimals");
    refused(
        |s| {
            set(s, "/models/0/fields/1/type", json!({"kind": "string"}));
            set(s, "/models/0/fields/1/pii", json!(false));
            remove(s, "/models/0/fields/1", "default");
        },
        "decimals",
    );
    refused(
        |s| {
            set(s, "/models/0/fields/1/readonly", json!(true));
            set(
                s,
                "/models/0/fields/1/compute",
                json!({"function": "computeTotal", "depends": ["code"], "store": true}),
            );
            remove(s, "/models/0/fields/1", "default");
        },
        "decimals",
    );
    refused(
        |s| {
            set(
                s,
                "/models/0/capabilities/currency/symbol",
                json!("decimals"),
            );
        },
        "symbol",
    );
    let mut m = all_json();
    set(
        &mut m[SALES],
        "/models/0/capabilities/currency/symbol",
        json!("code"),
    );
    assert_eq!(errors(m.clone()), vec![]);
    let reg = installed(m);
    assert_eq!(
        reg.currency().and_then(|c| c.symbol.as_deref()),
        Some("code")
    );
}

#[test]
fn an_extension_field_is_not_the_capability_s_own() {
    let mut m = all_json();
    let extension = json!({"target": "sales:currency", "fields": [
        {"name": "iso", "stable_id": 2, "label": "ISO", "help": "The code again",
         "type": {"kind": "string", "max": 3}, "required": true, "pii": false}]});
    at(&mut m[BRIDGE], "/extensions")
        .as_array_mut()
        .unwrap_or_else(|| panic!("no extensions"))
        .push(extension);
    set(
        &mut m[SALES],
        "/models/0/capabilities/currency/code",
        json!("iso"),
    );
    let found = errors(m);
    assert!(
        found.contains(&(
            code::CURRENCY_CAPABILITY,
            "sales".to_owned(),
            "/models/0/capabilities/currency/code".to_owned()
        )),
        "{found:?}"
    );
}

// ── ZN-E478: where the principal's language is read ──

fn text(name: &str, id: u32) -> Json {
    json!({"name": name, "stable_id": id, "label": "Text", "help": "Text",
           "type": {"kind": "string"}, "required": true, "pii": false})
}

fn key() -> Json {
    let mut key = text("key", 1);
    key["readonly"] = json!(true);
    key
}

/// A module of users with a preference row per user that points at a language.
fn people() -> Json {
    json!({"format": 1,
        "module": {"name": "people", "version": "0.1.0", "framework": "^0.1", "label": "People",
                   "summary": "Users and their languages"},
        "models": [
            {"id": "people:company", "stable_id": 1, "label": "Company", "help": "A company",
             "display": "name", "fields": [text("name", 1)]},
            {"id": "people:role", "stable_id": 2, "label": "Role", "help": "A role users hold",
             "display": "key", "fields": [key()],
             "constraints": [{"kind": "unique", "name": "key_unique", "fields": ["key"],
                              "message": "Each role once"}]},
            {"id": "people:user", "stable_id": 3, "label": "User", "help": "A person who signs in",
             "fields": [
                {"name": "login", "stable_id": 1, "label": "Login", "help": "Sign-in name",
                 "type": {"kind": "email"}, "required": true, "pii": true},
                {"name": "active", "stable_id": 2, "label": "Active", "help": "Can sign in",
                 "type": {"kind": "bool"}, "default": true},
                {"name": "roles", "stable_id": 3, "label": "Roles", "help": "Roles held",
                 "type": {"kind": "ref_many", "target": "people:role"}},
                {"name": "company", "stable_id": 4, "label": "Company", "help": "Current company",
                 "type": {"kind": "ref", "target": "people:company"}},
                {"name": "companies", "stable_id": 5, "label": "Companies", "help": "Allowed companies",
                 "type": {"kind": "ref_many", "target": "people:company"}}],
             "constraints": [{"kind": "unique", "name": "login_unique", "fields": ["login"],
                              "message": "Each login once"}]},
            {"id": "people:language", "stable_id": 4, "label": "Language", "help": "A language",
             "display": "code", "fields": [
                text("code", 1),
                {"name": "secret_code", "stable_id": 2, "label": "Hidden", "help": "Not shown",
                 "type": {"kind": "string"}, "secret": true, "pii": false},
                {"name": "parent", "stable_id": 3, "label": "Parent", "help": "Falls back to",
                 "type": {"kind": "ref", "target": "people:language"}},
                {"name": "shown", "stable_id": 4, "label": "Shown", "help": "Computed on read",
                 "type": {"kind": "string"}, "readonly": true, "pii": false,
                 "compute": {"function": "shown", "depends": ["code"]}}]},
            {"id": "people:preference", "stable_id": 5, "label": "Preference",
             "help": "A user's settings", "fields": [
                {"name": "user", "stable_id": 1, "label": "User", "help": "Whose",
                 "type": {"kind": "ref", "target": "people:user"}, "required": true},
                {"name": "language", "stable_id": 2, "label": "Language", "help": "Reads in",
                 "type": {"kind": "ref", "target": "people:language"}},
                {"name": "other", "stable_id": 3, "label": "Other", "help": "Another user",
                 "type": {"kind": "ref", "target": "people:user"}},
                {"name": "note", "stable_id": 4, "label": "Note", "help": "Free text",
                 "type": {"kind": "string"}, "pii": false}],
             "constraints": [{"kind": "unique", "name": "user_unique", "fields": ["user"],
                              "message": "One row per user"}]}],
        "logic": {"file": "dist/logic.js", "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                  "exports": ["shown"], "files": [{"path": "logic/language.ts", "line": 1}]},
        "principal": {"model": "people:user", "login": "login", "active": "active",
                      "roles": "roles.key", "company": "company", "companies": "companies",
                      "language": {"model": "people:preference", "user": "user",
                                   "path": "language.code"}}})
}

fn with_people(change: impl FnOnce(&mut Json)) -> Vec<Json> {
    let mut m = all_json();
    let mut p = people();
    change(&mut p);
    m.push(p);
    m
}

#[test]
fn the_principal_language_resolves() {
    let m = with_people(|_| {});
    assert_eq!(errors(m.clone()), vec![]);
    let reg = installed(m);
    let language = reg
        .principal()
        .and_then(|p| p.language.as_ref())
        .unwrap_or_else(|| panic!("no language"));
    assert_eq!(
        reg.get(language.model).map(|m| m.id.as_str()),
        Some("people:preference")
    );
    assert_eq!(
        (language.user.as_str(), language.path.as_str()),
        ("user", "language.code")
    );
    // Two hops is the most, and a string on the row itself is a path too.
    for path in ["language.parent.code", "note"] {
        let m = with_people(|p| set(p, "/principal/language/path", json!(path)));
        assert_eq!(errors(m), vec![], "{path}");
    }
    // Without a language the principal still resolves.
    let reg = installed(with_people(|p| remove(p, "/principal", "language")));
    assert!(reg.principal().is_some_and(|p| p.language.is_none()));
}

#[test]
fn the_principal_language_is_refused_at_its_key() {
    let refused = |change: fn(&mut Json), key: &str| {
        let found = errors(with_people(change));
        assert_eq!(
            found,
            vec![(
                code::PRINCIPAL_LANGUAGE,
                "people".to_owned(),
                format!("/principal/language/{key}")
            )],
            "{key}"
        );
    };
    refused(
        |p| set(p, "/principal/language/model", json!("contacts:contact")),
        "model",
    );
    refused(
        |p| set(p, "/principal/language/model", json!("people:nope")),
        "model",
    );
    refused(
        |p| set(p, "/principal/language/user", json!("other")),
        "user",
    );
    refused(
        |p| set(p, "/principal/language/user", json!("language")),
        "user",
    );
    refused(
        |p| set(p, "/principal/language/user", json!("missing")),
        "user",
    );
    refused(|p| remove(p, "/models/4/fields/0", "required"), "user");
    refused(|p| remove(p, "/models/4", "constraints"), "user");
    refused(
        |p| {
            set(
                p,
                "/principal/language/path",
                json!("language.parent.parent.code"),
            );
        },
        "path",
    );
    refused(
        |p| set(p, "/principal/language/path", json!("language")),
        "path",
    );
    refused(
        |p| set(p, "/principal/language/path", json!("note.code")),
        "path",
    );
    refused(
        |p| set(p, "/principal/language/path", json!("language.nope")),
        "path",
    );
    refused(
        |p| set(p, "/principal/language/path", json!("language.secret_code")),
        "path",
    );
    refused(
        |p| set(p, "/principal/language/path", json!("language.shown")),
        "path",
    );
    // Both keys wrong are both reported.
    let found = errors(with_people(|p| {
        set(p, "/principal/language/user", json!("other"));
        set(p, "/principal/language/path", json!("nope"));
    }));
    let mut pointers: Vec<_> = found.iter().map(|(_, _, p)| p.as_str()).collect();
    pointers.sort_unstable();
    assert_eq!(
        pointers,
        ["/principal/language/path", "/principal/language/user"]
    );
}

// ── ZN-E479: a module's source language ──

#[test]
fn a_module_language_is_a_tag_other_than_en() {
    let with = |tag: &str| {
        let mut m = formulas_json();
        set(&mut m, "/module/language", json!(tag));
        errors(vec![m])
    };
    for tag in [
        "fr",
        "pt-BR",
        "sr-Latn",
        "es-419",
        "de-CH-1996",
        "sr-Latn-RS",
        "haw",
    ] {
        assert_eq!(with(tag), vec![], "{tag}");
    }
    let long = format!("de-{}", ["abcde"; 6].join("-"));
    for tag in [
        "en", "EN", "e", "english1", "pt-br", "pt_BR", "fr-", "-fr", "sr-latn", "de-1", &long,
    ] {
        assert_eq!(
            with(tag),
            vec![(
                code::MODULE_LANGUAGE,
                "calc".to_owned(),
                "/module/language".to_owned()
            )],
            "{tag}"
        );
    }
}

// ── A cut's decimals in depends and money in a nested sum (MO1, docs/decisions.md 7.20 part 5) ──

/// `fixture` with `formula` as the compute of field `name` of model `model`, and its errors as
/// `(code, pointer)`. `depends` as given, else derived as the build derives them: the formula's
/// paths, for a sum of the lines' `charge` their currency and into money the record's, and for a
/// cut to the currency into money its currency's decimals last.
fn compute_errors(
    mut m: Json,
    model: usize,
    name: &str,
    formula: &Json,
    depends: Option<Vec<String>>,
) -> Vec<(&'static str, String)> {
    let i = index(&m, model, name);
    let parsed: Formula =
        serde_json::from_value(formula.clone()).unwrap_or_else(|e| panic!("{formula}: {e}"));
    let decimals = m["models"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find_map(|x| x["capabilities"]["currency"]["decimals"].as_str())
        })
        .map(str::to_owned);
    let slot = at(&mut m, &format!("/models/{model}/fields/{i}"));
    let depends = depends.unwrap_or_else(|| {
        let mut paths = parsed.paths();
        if paths.iter().any(|p| p == "lines.charge") {
            paths.push("lines.currency".to_owned());
            paths.extend(slot["type"]["currency"].as_str().map(str::to_owned));
        }
        if let (true, Some(currency), Some(decimals)) = (
            parsed.has_currency_cut(),
            slot["type"]["currency"].as_str(),
            decimals.as_deref(),
        ) {
            paths.push(format!("{currency}.{decimals}"));
        }
        paths
    });
    let function = match slot["compute"]["function"].as_str() {
        Some(f) => f.to_owned(),
        None => format!("calc$compute${name}"),
    };
    set(slot, "/readonly", json!(true));
    set(
        slot,
        "/compute",
        json!({"function": function, "depends": depends, "formula": formula, "store": true}),
    );
    let exports = at(&mut m, "/logic/exports")
        .as_array_mut()
        .unwrap_or_else(|| panic!("no exports"));
    if !exports.contains(&json!(function)) {
        exports.push(json!(function));
        exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    }
    errors(vec![m])
        .into_iter()
        .map(|(code, _, pointer)| (code, pointer))
        .collect()
}

#[test]
fn a_currency_cut_depends_on_its_currencys_decimals_last() {
    let total = formula_at(RECORD, "total");
    let depends = total.replace("/formula", "/depends");
    let rated = cut(
        json!({"op": "mul", "args": [field("fee"), field("rate")]}),
        json!("currency"),
    );
    let paths = |p: &[&str]| Some(p.iter().map(|s| (*s).to_owned()).collect());
    // The decimals last: clean.
    assert_eq!(
        compute_errors(
            formulas_json(),
            RECORD,
            "total",
            &rated,
            paths(&["fee", "rate", "currency.decimals"])
        ),
        vec![]
    );
    // Without them, or not last: depends are not what the build derives (`ZN-E230`).
    for wrong in [
        paths(&["fee", "rate"]),
        paths(&["currency.decimals", "fee", "rate"]),
    ] {
        let found = compute_errors(formulas_json(), RECORD, "total", &rated, wrong);
        assert_eq!(found, vec![(code::FORMULA, depends.clone())]);
    }
    // A path the formula reads already is not listed twice.
    let reads = cut(
        add(field("fee"), field("currency.decimals")),
        json!("currency"),
    );
    assert_eq!(
        compute_errors(
            formulas_json(),
            RECORD,
            "total",
            &reads,
            paths(&["fee", "currency.decimals"])
        ),
        vec![]
    );
    // Read first, it stays where the formula reads it: never moved last (rv853 S2).
    let first = cut(
        add(field("currency.decimals"), field("fee")),
        json!("currency"),
    );
    assert_eq!(
        compute_errors(
            formulas_json(),
            RECORD,
            "total",
            &first,
            paths(&["currency.decimals", "fee"])
        ),
        vec![]
    );
    let moved = compute_errors(
        formulas_json(),
        RECORD,
        "total",
        &first,
        paths(&["fee", "currency.decimals"]),
    );
    assert_eq!(moved, vec![(code::FORMULA, depends.clone())]);
    // A formula without a cut lists only what it reads.
    assert_eq!(
        compute_errors(
            formulas_json(),
            RECORD,
            "total",
            &field("fee"),
            paths(&["fee", "currency.decimals"])
        ),
        vec![(code::FORMULA, depends)]
    );
}

/// The formula fixture with money on the parts of a line (`price`, in the part's own `currency`).
fn priced_parts() -> Json {
    let mut m = formulas_json();
    at(&mut m, "/models/4/fields")
        .as_array_mut()
        .unwrap_or_else(|| panic!("no part fields"))
        .extend([
            json!({"name": "currency", "stable_id": 4, "label": "Currency", "help": "The currency",
                   "type": {"kind": "ref", "target": "calc:currency"}, "required": true}),
            json!({"name": "price", "stable_id": 5, "label": "Price", "help": "The price",
                   "type": {"kind": "money", "currency": "currency"}}),
        ]);
    m
}

#[test]
fn money_inside_a_sum_inside_a_sum_is_refused() {
    let parts = json!({"op": "sum", "path": "lines",
        "of": {"op": "sum", "path": "parts", "of": field("price")}});
    // The fixture with the money on parts is clean.
    assert_eq!(errors(vec![priced_parts()]), vec![]);
    for (name, scale) in [("total", json!("currency")), ("taxed", json!(2))] {
        let at = formula_at(RECORD, name);
        assert_eq!(
            compute_errors(
                priced_parts(),
                RECORD,
                name,
                &cut(parts.clone(), scale),
                None
            ),
            vec![(code::MONEY_MIX, format!("{at}/args/0/of/of"))],
            "{name}"
        );
    }
    // A decimal read there is not money: fine.
    let costs = json!({"op": "sum", "path": "lines",
        "of": {"op": "sum", "path": "parts", "of": field("cost")}});
    assert_eq!(
        compute_errors(priced_parts(), RECORD, "taxed", &cut(costs, json!(2)), None),
        vec![]
    );
}

// ── A computed money field follows its currency (ZN-E473, O5) ──

/// The formula fixture with `fee` computed by a logic function with `depends` (`store` as given).
fn computed_fee(depends: &[&str], store: bool) -> Vec<(&'static str, String)> {
    let mut m = formulas_json();
    let i = index(&m, RECORD, "fee");
    let slot = at(&mut m, &format!("/models/{RECORD}/fields/{i}"));
    set(slot, "/readonly", json!(true));
    set(
        slot,
        "/compute",
        json!({"function": "computeFee", "depends": depends, "store": store}),
    );
    let exports = at(&mut m, "/logic/exports")
        .as_array_mut()
        .unwrap_or_else(|| panic!("no exports"));
    exports.push(json!("computeFee"));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    errors(vec![m])
        .into_iter()
        .map(|(code, _, pointer)| (code, pointer))
        .collect()
}

#[test]
fn a_stored_money_compute_depends_on_its_currency() {
    let i = index(&formulas_json(), RECORD, "fee");
    let depends = format!("/models/{RECORD}/fields/{i}/compute/depends");
    assert_eq!(
        computed_fee(&["quantity", "price"], true),
        vec![(code::CURRENCY_REF, depends)]
    );
    // The reference itself or a path through it; a name that only starts with it is not.
    assert_eq!(computed_fee(&["quantity", "currency"], true), vec![]);
    assert_eq!(computed_fee(&["currency.decimals"], true), vec![]);
    assert_eq!(
        computed_fee(&["currencyish"], true).first().map(|f| f.0),
        Some(code::CURRENCY_REF)
    );
    // Not stored, nothing is written, so nothing needs re-fitting.
    assert_eq!(computed_fee(&["quantity"], false), vec![]);
}

// ── A sum of money in more than one currency | #996 ──

/// The errors of `formula` stored in the record's field `name` with these `depends`.
fn sum_errors(name: &str, formula: &Json, depends: &[&str]) -> Vec<(&'static str, String)> {
    let depends = depends.iter().map(|p| (*p).to_owned()).collect();
    compute_errors(formulas_json(), RECORD, name, formula, Some(depends))
}

#[test]
fn a_stored_sum_of_money_depends_on_the_currencies_it_compares() {
    let into_money = formula_at(RECORD, "total").replace("/formula", "/depends");
    let into_decimal = formula_at(RECORD, "taxed").replace("/formula", "/depends");
    let charges = cut(sum("lines", "charge"), json!(0));
    let derived = ["lines.charge", "lines.currency", "currency"];
    assert_eq!(sum_errors("total", &charges, &derived), vec![]);
    // A decimal target has no currency of its own.
    assert_eq!(sum_errors("taxed", &charges, &derived[..2]), vec![]);
    // One path left out, another order, or one too many: rebuild the module.
    for wrong in [
        &["lines.charge"][..],
        &["lines.charge", "lines.currency"],
        &["lines.charge", "currency"],
        &["lines.charge", "currency", "lines.currency"],
    ] {
        assert_eq!(
            sum_errors("total", &charges, wrong),
            vec![(code::FORMULA, into_money.clone())],
            "{wrong:?}"
        );
    }
    for wrong in [&derived[..1], &derived[..]] {
        assert_eq!(
            sum_errors("taxed", &charges, wrong),
            vec![(code::FORMULA, into_decimal.clone())],
            "{wrong:?}"
        );
    }
    // The decimals of a cut stay last.
    let cut_last = [
        "lines.charge",
        "lines.currency",
        "currency",
        "currency.decimals",
    ];
    let rounded = cut(sum("lines", "charge"), json!("currency"));
    assert_eq!(sum_errors("total", &rounded, &cut_last), vec![]);
    // A sum of a decimal compares nothing.
    let amounts = cut(sum("lines", "amount"), json!(0));
    assert_eq!(sum_errors("total", &amounts, &["lines.amount"]), vec![]);
}

#[test]
fn the_rows_of_one_relation_keep_one_currency_field() {
    // `extra` is money of the lines in `other`, their second currency.
    let mut m = formulas_json();
    at(&mut m, &format!("/models/{LINE}/fields"))
        .as_array_mut()
        .unwrap_or_else(|| panic!("no line fields"))
        .extend([
            json!({"name": "other", "stable_id": 90, "label": "Other currency", "help": "The currency of the extra",
                   "type": {"kind": "ref", "target": "calc:currency"}, "required": true}),
            json!({"name": "extra", "stable_id": 91, "label": "Extra", "help": "The extra",
                   "type": {"kind": "money", "currency": "other"}}),
        ]);
    assert_eq!(errors(vec![m.clone()]), vec![]);
    // The bundle compares one currency field per relation, so a second one would go unchecked.
    let total = formula_at(RECORD, "total");
    let two_sums = cut(
        add(sum("lines", "charge"), sum("lines", "extra")),
        json!("currency"),
    );
    let one_sum = cut(
        json!({"op": "sum", "path": "lines", "of": add(field("charge"), field("extra"))}),
        json!("currency"),
    );
    for (formula, place) in [
        (&two_sums, "/args/0/args/1/of"),
        (&one_sum, "/args/0/of/args/1"),
    ] {
        // The depends the build derives, the first currency field only: no rebuild is asked for.
        let depends = [
            "lines.charge",
            "lines.extra",
            "lines.currency",
            "currency",
            "currency.decimals",
        ];
        let depends = depends.map(str::to_owned).to_vec();
        let found = compute_errors(m.clone(), RECORD, "total", formula, Some(depends));
        assert_eq!(found, vec![(code::MONEY_MIX, format!("{total}{place}"))]);
    }
    // The way out: each sum in its own stored money field, whose own check covers it, and the two
    // added on the record.
    at(&mut m, "/models/0/fields")
        .as_array_mut()
        .unwrap_or_else(|| panic!("no record fields"))
        .extend([
            json!({"name": "charges", "stable_id": 90, "label": "Charges", "help": "The lines' charges",
                "type": {"kind": "money", "currency": "currency"}, "readonly": true,
                "compute": {"function": "calc$record$compute$charges", "store": true,
                    "depends": ["lines.charge", "lines.currency", "currency", "currency.decimals"],
                    "formula": cut(sum("lines", "charge"), json!("currency"))}}),
            json!({"name": "extras", "stable_id": 91, "label": "Extras", "help": "The lines' extras",
                "type": {"kind": "money", "currency": "currency"}, "readonly": true,
                "compute": {"function": "calc$record$compute$extras", "store": true,
                    "depends": ["lines.extra", "lines.other", "currency", "currency.decimals"],
                    "formula": cut(sum("lines", "extra"), json!("currency"))}}),
        ]);
    let exports = at(&mut m, "/logic/exports")
        .as_array_mut()
        .unwrap_or_else(|| panic!("no exports"));
    exports.extend(["charges", "extras"].map(|f| json!(format!("calc$record$compute${f}"))));
    exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    let both = add(field("charges"), field("extras"));
    let depends = ["charges", "extras"].map(str::to_owned).to_vec();
    let found = compute_errors(m, RECORD, "total", &both, Some(depends));
    assert_eq!(found, vec![]);
}
