//! The module logic contract and the principal declaration (docs/decisions.md sections 2.2 and 7.1):
//! one mistake in the fixture installation (plus module `people`, which declares the principal) gives
//! exactly its finding at exactly its pointer, and a clean installation resolves into the registry.

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::manifest::{Ai, Records};
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;

const CONTACTS: usize = 0;
const SALES: usize = 1;
const PEOPLE: usize = 4;

fn people() -> Json {
    let text = |name: &str, id: u32| {
        json!({"name": name, "stable_id": id, "label": "Text", "help": "Text",
               "type": {"kind": "string"}, "required": true, "pii": false})
    };
    let mut key = text("key", 1);
    key["readonly"] = json!(true);
    json!({"format": 1,
        "module": {"name": "people", "version": "0.1.0", "framework": "^0.1", "label": "People",
                   "summary": "Users of the fixtures"},
        "models": [
            {"id": "people:company", "stable_id": 1, "label": "Company", "help": "A company",
             "display": "name", "fields": [text("name", 1)]},
            {"id": "people:role", "stable_id": 2, "label": "Role", "help": "A role users hold",
             "display": "label", "fields": [key, text("label", 2)],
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
                 "type": {"kind": "ref_many", "target": "people:company"}},
                {"name": "zone", "stable_id": 6, "label": "Time zone", "help": "IANA time zone",
                 "type": {"kind": "string", "max": 64}, "pii": false}],
             "constraints": [{"kind": "unique", "name": "login_unique", "fields": ["login"],
                              "message": "Each login once"}]}],
        "principal": {"model": "people:user", "login": "login", "active": "active",
                      "roles": "roles.key", "company": "company", "companies": "companies",
                      "tz": "zone"}})
}

fn installation() -> Vec<Json> {
    let mut m = all_json();
    m.push(people());
    m
}

fn at<'a>(m: &'a mut [Json], i: usize, ptr: &str) -> &'a mut Json {
    m[i].pointer_mut(ptr)
        .unwrap_or_else(|| panic!("module {i} has no {ptr}"))
}

/// Replace the value at `ptr`, or add the key when the parent object lacks it.
fn set(m: &mut [Json], i: usize, ptr: &str, value: Json) {
    if let Some(slot) = m[i].pointer_mut(ptr) {
        *slot = value;
        return;
    }
    let (parent, key) = ptr
        .rsplit_once('/')
        .unwrap_or_else(|| panic!("not a pointer"));
    at(m, i, parent)
        .as_object_mut()
        .unwrap_or_else(|| panic!("not an object"))
        .insert(key.to_owned(), value);
}

fn push(m: &mut [Json], i: usize, ptr: &str, value: Json) {
    at(m, i, ptr)
        .as_array_mut()
        .unwrap_or_else(|| panic!("not an array"))
        .push(value);
}

fn remove(m: &mut [Json], i: usize, ptr: &str, key: &str) {
    at(m, i, ptr)
        .as_object_mut()
        .unwrap_or_else(|| panic!("not an object"))
        .remove(key);
}

type Case = (&'static str, &'static str, &'static str, fn(&mut Vec<Json>));

const ORDER: &str = "/models/1";

#[rustfmt::skip]
const CASES: &[Case] = &[
    (code::NOT_EXPORTED, "sales", "/models/1/actions/0/function", |m| set(m, SALES, "/models/1/actions/0/function", json!("confirmAll"))),
    (code::NOT_EXPORTED, "sales", "/models/1/constraints/1/function", |m| set(m, SALES, "/models/1/constraints/1/function", json!("creditCheck"))),
    (code::NOT_EXPORTED, "sales", "/models/1/fields/3/default_function", |m| set(m, SALES, "/models/1/fields/3/default_function", json!("now"))),
    (code::NOT_EXPORTED, "contacts", "/models/1/fields/15/compute/function", |m| remove(m, CONTACTS, "", "logic")),
    (code::LOGIC_ENTRY, "sales", "/logic/file", |m| set(m, SALES, "/logic/file", json!("logic.js"))),
    (code::LOGIC_ENTRY, "sales", "/logic/sha256", |m| set(m, SALES, "/logic/sha256", json!("ABC"))),
    (code::LOGIC_ENTRY, "sales", "/logic/exports/1", |m| set(m, SALES, "/logic/exports", json!(["today", "computeTotal", "confirmOrders", "withinCredit"]))),
    (code::LOGIC_ENTRY, "contacts", "/logic/exports/1", |m| push(m, CONTACTS, "/logic/exports", json!("compute-x"))),
    (code::LOGIC_ENTRY, "sales", "/logic/files", |m| set(m, SALES, "/logic/files", json!([]))),
    (code::LOGIC_ENTRY, "sales", "/logic/files/0/path", |m| set(m, SALES, "/logic/files/0/path", json!("src/order.ts"))),
    (code::LOGIC_ENTRY, "sales", "/logic/files/0/line", |m| set(m, SALES, "/logic/files/0/line", json!(2))),
    (code::LOGIC_ENTRY, "sales", "/logic/files/1/line", |m| push(m, SALES, "/logic/files", json!({"path": "logic/line.ts", "line": 1}))),
    (code::LOGIC_TARGET, "sales", "/models/1/fields/3/default_function", |m| set(m, SALES, "/models/1/fields/3/default", json!("2024-01-31"))),
    (code::LOGIC_TARGET, "sales", "/models/1/fields/5/default_function", |m| set(m, SALES, "/models/1/fields/5/default_function", json!("today"))),
    (code::LOGIC_TARGET, "sales", "/extensions/0/fields/0/compute", |m| set(m, SALES, "/extensions/0/fields/0/compute", json!({"function": "computeTotal", "depends": []}))),
    (code::LOGIC_TARGET, "sales", "/models/1/fields/6/default_function", |m| set(m, SALES, "/models/1/fields/6/default_function", json!("today"))),
    (code::SECRET_MISUSE, "contacts", "/models/1/fields/13/secret", |m| set(m, CONTACTS, "/models/1/fields/13/default_function", json!("computeScore"))),
    (code::ACTION_NAME, "sales", "/models/1/actions/0/name", |m| set(m, SALES, "/models/1/actions/0/name", json!("Confirm"))),
    (code::ACTION_NAME, "sales", "/models/1/actions/1/name", |m| { let copy = m[SALES]["models"][1]["actions"][0].clone(); push(m, SALES, "/models/1/actions", copy); }),
    (code::BLANK_TEXT, "sales", "/models/1/actions/0/help", |m| set(m, SALES, "/models/1/actions/0/help", json!(" "))),
    (code::COMPUTE_FUNCTION, "sales", "/models/1/actions/0/function", |m| set(m, SALES, "/models/1/actions/0/function", json!("confirm-orders"))),
    (code::COMPUTE_FUNCTION, "sales", "/models/1/constraints/1/function", |m| set(m, SALES, "/models/1/constraints/1/function", json!("1st"))),
    (code::ACTION_ROLE, "sales", "/models/1/actions/0/roles/0", |m| set(m, SALES, "/models/1/actions/0/roles/0", json!("sales:nobody"))),
    (code::ACTION_ROLE, "sales", "/models/1/actions/0/roles/0", |m| set(m, SALES, "/models/1/actions/0/roles/0", json!("people:nobody"))),
    (code::COMPUTE_DEPENDS, "sales", "/models/1/constraints/1/depends/1", |m| set(m, SALES, "/models/1/constraints/1/depends/1", json!("customer.nope"))),
    (code::COMPUTE_DEPENDS, "sales", "/models/1/actions/0/reads/1", |m| set(m, SALES, "/models/1/actions/0/reads/1", json!("lines.nope"))),
    (code::COMPUTE_DEPENDS, "sales", "/models/1/actions/0/reads", |m| set(m, SALES, "/models/1/actions/0/records", json!("none"))),
    (code::COMPUTE_DEPENDS, "sales", "/models/1/actions/0/reads/0", |m| {
        push(m, SALES, "/models/1/fields", json!({"name": "scan", "stable_id": 8, "label": "Scan", "help": "A scan", "type": {"kind": "file"}, "pii": false}));
        set(m, SALES, "/models/1/actions/0/reads/0", json!("scan"));
    }),
    (code::SECRET_MISUSE, "sales", "/models/1/actions/0/reads/2", |m| push(m, SALES, "/models/1/actions/0/reads", json!("customer.api_token"))),
    (code::SECRET_MISUSE, "sales", "/models/1/constraints/1/depends/1", |m| set(m, SALES, "/models/1/constraints/1/depends/1", json!("customer.api_token"))),
    (code::SECRET_MISUSE, "contacts", "/models/1/fields/15/compute/depends/0", |m| set(m, CONTACTS, "/models/1/fields/15/compute/depends/0", json!("api_token"))),
    (code::PRINCIPAL_TWICE, "staff", "/principal", |m| {
        let mut staff = people();
        staff["module"]["name"] = json!("staff");
        staff["module"]["depends"] = json!(["people"]);
        remove(std::slice::from_mut(&mut staff), 0, "", "models");
        m.push(staff);
    }),
    (code::PRINCIPAL_MODEL, "people", "/principal/model", |m| set(m, PEOPLE, "/principal/model", json!("contacts:contact"))),
    (code::PRINCIPAL_MODEL, "people", "/principal/model", |m| set(m, PEOPLE, "/principal/model", json!("people:member"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/login", |m| set(m, PEOPLE, "/principal/login", json!("active"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/login", |m| set(m, PEOPLE, "/models/2/constraints", json!([]))),
    (code::PRINCIPAL_FIELD, "people", "/principal/login", |m| set(m, PEOPLE, "/principal/login", json!("nope"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/active", |m| set(m, PEOPLE, "/principal/active", json!("login"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/roles", |m| set(m, PEOPLE, "/principal/roles", json!("companies.name"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/roles", |m| set(m, PEOPLE, "/principal/roles", json!("roles.label"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/roles", |m| set(m, PEOPLE, "/principal/roles", json!("company"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/roles", |m| push(m, PEOPLE, "/models/1/fields", json!({"name": "rank", "stable_id": 3, "label": "Rank", "help": "Rank", "type": {"kind": "int"}, "required": true}))),
    (code::PRINCIPAL_FIELD, "people", "/principal/roles", |m| {
        push(m, PEOPLE, "/models/1/fields", json!({"name": "rank", "stable_id": 3, "label": "Rank", "help": "Rank", "type": {"kind": "int"}, "default": 0}));
        set(m, PEOPLE, "/models/1/display", json!("rank"));
    }),
    (code::PRINCIPAL_FIELD, "people", "/principal/company", |m| set(m, PEOPLE, "/principal/company", json!("companies"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/companies", |m| set(m, PEOPLE, "/principal/companies", json!("roles"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/tz", |m| set(m, PEOPLE, "/principal/tz", json!("active"))),
    (code::PRINCIPAL_FIELD, "people", "/principal/roles", |m| remove(m, PEOPLE, "/models/1/fields/0", "readonly")),
    (code::PRINCIPAL_FIELD, "people", "/principal/login", |m| { set(m, PEOPLE, "/models/2/fields/0/type", json!({"kind": "string"})); set(m, PEOPLE, "/models/2/fields/0/secret", json!(true)); }),
    (code::PRINCIPAL_FIELD, "people", "/principal/login", |m| set(m, PEOPLE, "/models/2/fields/0/required", json!(false))),
    (code::PRINCIPAL_FIELD, "people", "/principal/login", |m| set(m, PEOPLE, "/models/2/constraints/0/fields", json!(["login", "active"]))),
    (code::PRINCIPAL_FIELD, "people", "/principal/tz", |m| {
        set(m, PEOPLE, "/models/2/fields/5/compute", json!({"function": "zoneOf", "depends": ["login"]}));
        set(m, PEOPLE, "/logic", json!({"file": "dist/logic.js", "sha256": "a".repeat(64), "exports": ["zoneOf"], "files": [{"path": "logic/user.ts", "line": 1}]}));
    }),
    (code::PRINCIPAL_FIELD, "people", "/principal/tz", |m| {
        let mut staff = people();
        staff["module"]["name"] = json!("staff");
        staff["module"]["depends"] = json!(["people"]);
        staff["models"] = json!([]);
        staff["extensions"] = json!([{"target": "people:user", "fields": [{"name": "region", "stable_id": 1, "label": "Region", "help": "Zone", "type": {"kind": "string"}, "pii": false}]}]);
        remove(std::slice::from_mut(&mut staff), 0, "", "principal");
        m.push(staff);
        set(m, PEOPLE, "/principal/tz", json!("region"));
    }),
    (code::PRINCIPAL_FIELD, "people", "/principal/roles", |m| {
        let mut staff = people();
        staff["module"]["name"] = json!("staff");
        staff["models"] = json!([staff["models"][1].clone()]);
        staff["models"][0]["id"] = json!("staff:role");
        remove(std::slice::from_mut(&mut staff), 0, "", "principal");
        m.push(staff);
        set(m, PEOPLE, "/module/depends", json!(["staff"]));
        set(m, PEOPLE, "/models/2/fields/2/type/target", json!("staff:role"));
    }),
    (code::ACTION_ROLE, "sales", "/models/1/actions/0/roles/0", |m| set(m, SALES, "/models/1/actions/0/roles/0", json!("invoicing:user"))),
    (code::LOGIC_ENTRY, "sales", "/logic/files/1/path", |m| push(m, SALES, "/logic/files", json!({"path": "logic/order.ts", "line": 9}))),
    (code::COMPUTE_DEPENDS, "sales", "/models/1/constraints/1/depends", |m| set(m, SALES, "/models/1/constraints/1/depends", json!([]))),
    (code::ACTION_PARAM, "sales", "/models/1/actions/0/params/1/type", |m| params(m, &[reason(), json!({"name": "scan", "label": "Scan", "help": "A scan", "type": {"kind": "file"}, "pii": false})])),
    (code::ACTION_PARAM, "sales", "/models/1/actions/0/params/0/type", |m| params(m, &[json!({"name": "lines", "label": "Lines", "help": "Lines", "type": {"kind": "ref_many", "target": "sales:order_line"}})])),
    (code::ACTION_PARAM, "sales", "/models/1/actions/0/params/0/type", |m| params(m, &[json!({"name": "lines", "label": "Lines", "help": "Lines", "type": {"kind": "children", "target": "sales:order_line", "inverse": "order"}})])),
    (code::ACTION_PARAM, "sales", "/models/1/actions/0/params/1/name", |m| params(m, &[reason(), reason()])),
    (code::MONEY_CURRENCY, "sales", "/models/1/actions/0/params/1/type/currency", |m| params(m, &[reason(), json!({"name": "fee", "label": "Fee", "help": "A fee", "type": {"kind": "money", "currency": "reason"}})])),
    (code::UNKNOWN_TARGET, "sales", "/models/1/actions/0/params/0/type/target", |m| params(m, &[json!({"name": "customer", "label": "Customer", "help": "Who", "type": {"kind": "ref", "target": "sales:nope"}})])),
    (code::TARGET_NOT_VISIBLE, "sales", "/models/1/actions/0/params/0/type/target", |m| params(m, &[json!({"name": "user", "label": "User", "help": "Who", "type": {"kind": "ref", "target": "people:user"}})])),
    (code::PII_MISSING, "sales", "/models/1/actions/0/params/0/pii", |m| { let mut r = reason(); r.as_object_mut().map(|o| o.remove("pii")); params(m, &[r]); }),
    (code::DEFAULT_MISMATCH, "sales", "/models/1/actions/0/params/0/default", |m| params(m, &[json!({"name": "copies", "label": "Copies", "help": "How many", "type": {"kind": "int"}, "default": "two"})])),
    (code::FIELD_NAME, "sales", "/models/1/actions/0/params/0/name", |m| { let mut r = reason(); r["name"] = json!("Reason"); params(m, &[r]); }),
    (code::BLANK_TEXT, "sales", "/models/1/actions/0/params/0/label", |m| { let mut r = reason(); r["label"] = json!(" "); params(m, &[r]); }),
    (code::ACTION_PARAM, "sales", "/models/1/actions/0/params/0/type/on_delete", |m| params(m, &[json!({"name": "customer", "label": "Customer", "help": "Who", "required": true, "type": {"kind": "ref", "target": "contacts:contact", "on_delete": "set_null"}})])),
    (code::LOGIC_ENTRY, "sales", "/logic/files/1/path", |m| push(m, SALES, "/logic/files", json!({"path": "@znova/sdk/Decimal", "line": 9}))),
    (code::ENUM_VALUES, "sales", "/models/1/actions/0/params/0/type/values", |m| params(m, &[json!({"name": "why", "label": "Why", "help": "Why", "type": {"kind": "enum", "values": []}, "pii": false})])),
    (code::PRINCIPAL_FIELD, "people", "/principal/login", |m| stored_compute(m, 0)),
    (code::PRINCIPAL_FIELD, "people", "/principal/active", |m| stored_compute(m, 1)),
];

/// A valid argument: a text the caller gives.
fn reason() -> Json {
    json!({"name": "reason", "label": "Reason", "help": "Why", "type": {"kind": "text"}, "pii": false})
}

/// Give the order's `confirm` action these arguments.
fn params(m: &mut [Json], list: &[Json]) {
    set(
        m,
        SALES,
        "/models/1/actions/0/params",
        Json::Array(list.to_vec()),
    );
}

/// The case removing `people:user`'s constraints (its login's unique index with them).
const LOGIN_UNIQUE_REMOVED: usize = 35;

fn findings_of(mutate: fn(&mut Vec<Json>)) -> Vec<(&'static str, String, String)> {
    let mut m = installation();
    mutate(&mut m);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

#[test]
fn each_mistake_gives_exactly_its_finding() {
    let mut wrong = Vec::new();
    for (i, (code, module, pointer, mutate)) in CASES.iter().enumerate() {
        let found = findings_of(*mutate);
        let mut want = vec![(*code, (*module).to_owned(), (*pointer).to_owned())];
        // Removing the login's unique constraint also leaves the (email) login unindexed.
        if i == LOGIN_UNIQUE_REMOVED {
            assert_eq!(*code, code::PRINCIPAL_FIELD, "the case moved");
            want.push((
                code::UNINDEXED_PATH,
                "people".into(),
                "/principal/login".into(),
            ));
        }
        if found != want {
            wrong.push(format!("case {i} {code} {module} {pointer}: got {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_clean_installation_resolves_logic_actions_and_the_principal() {
    let manifests: Vec<_> = installation().into_iter().map(manifest).collect();
    let reg = Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:#?}"));
    let principal = reg.principal().unwrap_or_else(|| panic!("no principal"));
    let user = reg.get(principal.model).map(|m| m.id.as_str());
    let roles = reg.get(principal.role_model).map(|m| m.id.as_str());
    assert_eq!((user, roles), (Some("people:user"), Some("people:role")));
    assert_eq!(
        [
            &principal.module,
            &principal.login,
            &principal.active,
            &principal.roles,
            &principal.role_key,
            &principal.company,
            &principal.companies
        ],
        [
            "people",
            "login",
            "active",
            "roles",
            "key",
            "company",
            "companies"
        ]
    );
    assert_eq!(principal.tz.as_deref(), Some("zone"));
    let order = reg
        .model("sales:order")
        .unwrap_or_else(|| panic!("no order"));
    let confirm = order
        .action("confirm")
        .unwrap_or_else(|| panic!("no action"));
    assert_eq!((confirm.ai, confirm.records), (Ai::Confirm, Records::Many));
    assert_eq!(
        confirm.roles,
        vec![reg.role("sales:user").unwrap_or_else(|| panic!("role"))]
    );
    assert_eq!(confirm.origin.pointer, format!("{ORDER}/actions/0"));
    assert!(order.action("cancel").is_none());
    let date = order
        .field("ordered_on")
        .and_then(|f| f.default_function.as_deref());
    assert_eq!(date, Some("today"));
    let logic = reg.logic("sales").unwrap_or_else(|| panic!("no logic"));
    assert_eq!(logic.exports.len(), 4);
    assert!(reg.logic("people").is_none());
}

/// An argument may not point at a model whose file its owner switched off (a dev build of `notes`).
#[test]
fn an_action_argument_may_not_name_a_disabled_model() {
    let mut m = installation();
    m.push(json!({"format": 1,
        "module": {"name": "notes", "version": "0.1.0", "framework": "^0.1", "label": "Notes",
                   "summary": "Notes", "disabled": ["models/note.ts"]}}));
    push(&mut m, SALES, "/module/depends", json!("notes"));
    params(
        &mut m,
        &[
            json!({"name": "note", "label": "Note", "help": "A note", "type": {"kind": "ref", "target": "notes:note"}}),
        ],
    );
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let disabled: Vec<_> = check(&manifests)
        .into_iter()
        .filter(|f| f.code == code::DISABLED_MODEL)
        .map(|f| (f.module, f.pointer))
        .collect();
    assert_eq!(
        disabled,
        [(
            "sales".to_owned(),
            "/models/1/actions/0/params/0/type/target".to_owned()
        )]
    );
}

#[test]
fn action_params_resolve_with_their_reference_targets() {
    let mut m = installation();
    params(
        &mut m,
        &[
            reason(),
            json!({"name": "customer", "label": "Customer", "help": "Who", "required": true,
                   "type": {"kind": "ref", "target": "contacts:contact"}}),
            json!({"name": "currency", "label": "Currency", "help": "Of the fee", "required": true,
                   "type": {"kind": "ref", "target": "sales:currency"}}),
            json!({"name": "fee", "label": "Fee", "help": "A fee", "default": "0.00",
                   "type": {"kind": "money", "currency": "currency"}}),
        ],
    );
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let found: Vec<_> = check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .collect();
    assert!(found.is_empty(), "{found:#?}");
    let reg = Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:#?}"));
    let confirm = reg
        .model("sales:order")
        .and_then(|o| o.action("confirm"))
        .unwrap_or_else(|| panic!("no action"));
    let names: Vec<_> = confirm.params.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["reason", "customer", "currency", "fee"]);
    let contact = reg
        .model("contacts:contact")
        .map(zn_engine::registry::Model::handle);
    assert_eq!(confirm.params[1].target, contact);
    assert!(confirm.params[1].required && !confirm.params[0].required);
    assert_eq!(
        (confirm.params[0].target, confirm.params[0].pii),
        (None, false)
    );
    assert_eq!(confirm.params[3].default, Some(json!("0.00")));
}

#[test]
fn without_a_declaration_nobody_signs_in() {
    let reg =
        Registry::load(&common::all(), &Catalog::default()).unwrap_or_else(|e| panic!("{e:#?}"));
    assert!(reg.principal().is_none());
}

/// A field may not be named like a record member (`set`, `constructor`), but an action argument may:
/// no record carries it, so nothing collides.
#[test]
fn an_argument_may_take_a_record_member_name() {
    let mut m = installation();
    let mut set = reason();
    set["name"] = json!("set");
    let mut constructor = reason();
    constructor["name"] = json!("constructor");
    params(&mut m, &[set, constructor]);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let found: Vec<_> = check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .collect();
    assert!(found.is_empty(), "{found:#?}");
}

/// Make field `index` of `people:user` a stored compute over the user's time zone: a recompute would
/// change who signs in past the account check, the user's audit and the sign-in cache, so `login`,
/// `active`, `roles` and `companies` are never computed (docs/decisions.md 7.9).
fn stored_compute(m: &mut [Json], index: usize) {
    if let Some(field) = at(m, PEOPLE, &format!("/models/2/fields/{index}")).as_object_mut() {
        field.remove("default");
    }
    set(
        m,
        PEOPLE,
        &format!("/models/2/fields/{index}/compute"),
        json!({"function": "fromZone", "depends": ["zone"], "store": true}),
    );
    set(
        m,
        PEOPLE,
        "/logic",
        json!({"file": "dist/logic.js", "sha256": "a".repeat(64), "exports": ["fromZone"],
               "files": [{"path": "logic/user.ts", "line": 1}]}),
    );
}

/// A compute on `roles` or `companies` is refused as a compute on a `ref_many` (`ZN-E178`), and the
/// principal refuses it too, so the gate holds even if computes on links ever arrive.
#[test]
fn a_computed_link_of_the_principal_is_refused_twice() {
    let roles: fn(&mut Vec<Json>) = |m| stored_compute(m, 2);
    let companies: fn(&mut Vec<Json>) = |m| stored_compute(m, 4);
    for (index, entry, mutate) in [(2, "roles", roles), (4, "companies", companies)] {
        assert_eq!(
            findings_of(mutate),
            [
                (
                    code::LOGIC_TARGET,
                    "people".to_owned(),
                    format!("/models/2/fields/{index}/compute")
                ),
                (
                    code::PRINCIPAL_FIELD,
                    "people".to_owned(),
                    format!("/principal/{entry}")
                ),
            ],
            "{entry}"
        );
    }
}
