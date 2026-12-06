//! One case per finding code: a single mistake in the clean fixture installation must produce exactly
//! that finding, at exactly that pointer, and nothing else (no cascades).

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{Severity, check, code};
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;

/// Fixture indices.
const CONTACTS: usize = 0;
const SALES: usize = 1;
const INVOICING: usize = 2;
const BRIDGE: usize = 3;

fn at<'a>(m: &'a mut [Json], i: usize, ptr: &str) -> &'a mut Json {
    m[i].pointer_mut(ptr)
        .unwrap_or_else(|| panic!("fixture {i} has no {ptr}"))
}

/// Replace the value at `ptr`, or add the key when the employer object lacks it.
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

fn module(name: &str) -> Json {
    json!({"format": 1, "module": {"name": name, "version": "0.1.0", "framework": "^0.1",
           "label": "Extra", "summary": "Extra module"}})
}

fn model(id: &str, stable_id: u32) -> Json {
    json!({"id": id, "stable_id": stable_id, "label": "Note", "help": "A note",
           "fields": [{"name": "body", "stable_id": 1, "label": "Body", "help": "Text",
                       "type": {"kind": "text"}, "pii": false}]})
}

fn role(id: &str) -> Json {
    json!({"id": id, "label": "Admin", "help": "Administers"})
}

fn rule_filter(m: &mut [Json], filter: Json) {
    set(m, CONTACTS, "/rules/1/filter", filter);
}

type Case = (&'static str, &'static str, &'static str, fn(&mut Vec<Json>));

#[rustfmt::skip]
const CASES: &[Case] = &[
    (code::FORMAT, "contacts", "/format", |m| set(m, CONTACTS, "/format", json!(2))),
    (code::MODULE_NAME, "bad__name", "/module/name", |m| m.push(module("bad__name"))),
    (code::MODEL_ID, "contacts", "/models/2/id", |m| push(m, CONTACTS, "/models", model("contacts:raw__note", 9))),
    (code::DUPLICATE_MODULE, "invoicing", "/module/name", |m| { let copy = m[INVOICING].clone(); m.push(copy); }),
    (code::VERSION, "contacts", "/module/version", |m| set(m, CONTACTS, "/module/version", json!("1.0"))),
    (code::FRAMEWORK, "contacts", "/module/framework", |m| set(m, CONTACTS, "/module/framework", json!("latest"))),
    (code::MISSING_DEPENDENCY, "invoicing", "/module/depends/1", |m| push(m, INVOICING, "/module/depends", json!("crm"))),
    (code::DEPENDENCY_CYCLE, "contacts", "/module/depends/0", |m| set(m, CONTACTS, "/module/depends", json!(["sales"]))),
    (code::DEPENDS_ENTRY, "invoicing", "/module/depends/1", |m| push(m, INVOICING, "/module/depends", json!("contacts"))),
    (code::DEPENDS_ENTRY, "invoicing", "/module/depends/1", |m| push(m, INVOICING, "/module/depends", json!("invoicing"))),
    (code::BRIDGE_DEPENDS, "lone", "/module/bridge", |m| { let mut b = module("lone"); b["module"]["bridge"] = json!(true); b["module"]["depends"] = json!(["contacts"]); m.push(b); }),
    (code::BRIDGE_INACTIVE, "sales_invoicing", "/module/bridge", |m| { m.remove(INVOICING); }),
    (code::MODEL_ID, "contacts", "/models/2/id", |m| push(m, CONTACTS, "/models", model("contacts_note", 9))),
    (code::MODEL_OWNER, "contacts", "/models/2/id", |m| push(m, CONTACTS, "/models", model("sales:note", 9))),
    (code::DUPLICATE_MODEL, "contacts", "/models/2/id", |m| push(m, CONTACTS, "/models", model("contacts:tag", 9))),
    (code::DUPLICATE_MODEL_STABLE_ID, "contacts", "/models/2/stable_id", |m| push(m, CONTACTS, "/models", model("contacts:note", 1))),
    (code::TABLE_NAME, "contacts", "/models/2/id", |m| push(m, CONTACTS, "/models", model(&format!("contacts:{}", "a".repeat(60)), 9))),
    (code::TABLE_COLLISION, "a_b", "/models/0/id", |m| {
        let mut a = module("a"); a["models"] = json!([model("a:b_c", 1)]); m.push(a);
        let mut ab = module("a_b"); ab["models"] = json!([model("a_b:c", 1)]); m.push(ab);
    }),
    (code::DISPLAY, "contacts", "/models/1/display", |m| set(m, CONTACTS, "/models/1/display", json!("nope"))),
    (code::DISPLAY, "contacts", "/models/1/display", |m| set(m, CONTACTS, "/models/1/display", json!("data"))),
    (code::ORDER, "contacts", "/models/1/order/0/field", |m| set(m, CONTACTS, "/models/1/order/0/field", json!("tags"))),
    (code::BLANK_TEXT, "contacts", "/models/0/label", |m| set(m, CONTACTS, "/models/0/label", json!(""))),
    (code::BLANK_TEXT, "contacts", "/models/1/fields/3/type/values/0/label", |m| set(m, CONTACTS, "/models/1/fields/3/type/values/0/label", json!(" "))),
    (code::FIELD_NAME, "contacts", "/models/1/fields/14/name", |m| set(m, CONTACTS, "/models/1/fields/14/name", json!("Data"))),
    (code::FIELD_NAME, "contacts", "/models/1/fields/14/name", |m| set(m, CONTACTS, "/models/1/fields/14/name", json!("raw__data"))),
    (code::SYSTEM_COLUMN, "contacts", "/models/1/fields/14/name", |m| set(m, CONTACTS, "/models/1/fields/14/name", json!("xmin"))),
    (code::FIELD_NAME, "contacts", "/models/1/fields/14/name", |m| set(m, CONTACTS, "/models/1/fields/14/name", json!("a".repeat(64)))),
    (code::DUPLICATE_FIELD, "contacts", "/models/1/fields/14/name", |m| set(m, CONTACTS, "/models/1/fields/14/name", json!("email"))),
    (code::DUPLICATE_FIELD, "sales", "/extensions/0/fields/1/name", |m| set(m, SALES, "/extensions/0/fields/1/name", json!("email"))),
    (code::SYSTEM_COLUMN, "contacts", "/models/1/fields/14/name", |m| set(m, CONTACTS, "/models/1/fields/14/name", json!("created_at"))),
    (code::DUPLICATE_FIELD_STABLE_ID, "contacts", "/models/1/fields/14/stable_id", |m| set(m, CONTACTS, "/models/1/fields/14/stable_id", json!(1))),
    (code::REF_ID_SUFFIX, "invoicing", "/models/0/fields/1/name", |m| set(m, INVOICING, "/models/0/fields/1/name", json!("customer_id"))),
    (code::REF_ID_SUFFIX, "contacts", "/models/1/fields/2/name", |m| set(m, CONTACTS, "/models/1/fields/2/name", json!("flag_id"))),
    (code::REF_ID_SUFFIX, "sales", "/extensions/0/fields/0/name", |m| set(m, SALES, "/extensions/0/fields/0/name", json!("order_ids"))),
    (code::PII_MISSING, "contacts", "/models/1/fields/10/pii", |m| remove(m, CONTACTS, "/models/1/fields/10", "pii")),
    (code::PII_MISSING, "contacts", "/models/1/fields/14/pii", |m| remove(m, CONTACTS, "/models/1/fields/14", "pii")),
    (code::PII_MISSING, "contacts", "/models/1/fields/9/pii", |m| remove(m, CONTACTS, "/models/1/fields/9", "pii")),
    (code::PII_MISSING, "contacts", "/models/1/fields/8/pii", |m| remove(m, CONTACTS, "/models/1/fields/8", "pii")),
    (code::PII_MISSING, "contacts", "/models/1/fields/14/pii", |m| set(m, CONTACTS, "/models/1/fields/14", json!({"name": "data", "stable_id": 15, "label": "Data", "help": "A scan", "type": {"kind": "file"}}))),
    (code::DECIMAL_OPTIONS, "contacts", "/models/1/fields/7/type", |m| set(m, CONTACTS, "/models/1/fields/7/type/scale", json!(20))),
    (code::STRING_MAX, "contacts", "/models/0/fields/0/type/max", |m| set(m, CONTACTS, "/models/0/fields/0/type/max", json!(0))),
    (code::MONEY_CURRENCY, "sales", "/models/2/fields/4/type/currency", |m| set(m, SALES, "/models/2/fields/4/type/currency", json!("quantity"))),
    (code::ENUM_VALUES, "contacts", "/models/1/fields/3/type/values/1/key", |m| set(m, CONTACTS, "/models/1/fields/3/type/values/1/key", json!("person"))),
    (code::UNKNOWN_TARGET, "invoicing", "/models/0/fields/1/type/target", |m| set(m, INVOICING, "/models/0/fields/1/type/target", json!("contacts:people"))),
    (code::TARGET_NOT_VISIBLE, "invoicing", "/models/0/fields/3/type/target", |m| push(m, INVOICING, "/models/0/fields", json!({"name": "sale", "stable_id": 4, "label": "Sale", "help": "Order", "type": {"kind": "ref", "target": "sales:order"}}))),
    (code::CHILDREN_INVERSE, "contacts", "/models/1/fields/5/type/inverse", |m| set(m, CONTACTS, "/models/1/fields/5/type/inverse", json!("name"))),
    (code::SET_NULL_REQUIRED, "contacts", "/models/1/fields/4/type/on_delete", |m| set(m, CONTACTS, "/models/1/fields/4/required", json!(true))),
    (code::DEFAULT_MISMATCH, "contacts", "/models/1/fields/2/default", |m| set(m, CONTACTS, "/models/1/fields/2/default", json!("yes"))),
    (code::DEFAULT_MISMATCH, "contacts", "/models/1/fields/3/default", |m| set(m, CONTACTS, "/models/1/fields/3/default", json!("robot"))),
    (code::DEFAULT_NOT_ALLOWED, "contacts", "/models/1/fields/4/default", |m| set(m, CONTACTS, "/models/1/fields/4/default", json!(1))),
    (code::COMPUTE_FUNCTION, "contacts", "/models/1/fields/15/compute/function", |m| set(m, CONTACTS, "/models/1/fields/15/compute/function", json!("compute-score"))),
    (code::COMPUTE_DEPENDS, "contacts", "/models/1/fields/15/compute/depends/1", |m| set(m, CONTACTS, "/models/1/fields/15/compute/depends/1", json!("employees.nope"))),
    (code::COMPUTE_DEPENDS, "contacts", "/models/1/fields/15/compute/depends/0", |m| set(m, CONTACTS, "/models/1/fields/15/compute/depends/0", json!("owner.name"))),
    (code::FILE_OPTIONS, "contacts", "/models/1/fields/14/type/max_bytes", |m| set(m, CONTACTS, "/models/1/fields/14/type", json!({"kind": "file", "max_bytes": 0}))),
    (code::FILE_OPTIONS, "contacts", "/models/1/fields/14/type/mime/0", |m| set(m, CONTACTS, "/models/1/fields/14/type", json!({"kind": "file", "mime": ["pdf"]}))),
    (code::SECRET_MISUSE, "contacts", "/models/1/fields/13/secret", |m| set(m, CONTACTS, "/models/1/fields/13/index", json!(true))),
    (code::SECRET_MISUSE, "contacts", "/models/1/fields/11/secret", |m| set(m, CONTACTS, "/models/1/fields/11/secret", json!(true))),
    (code::SECRET_MISUSE, "contacts", "/models/1/capabilities/search/2", |m| push(m, CONTACTS, "/models/1/capabilities/search", json!("api_token"))),
    (code::SECRET_MISUSE, "contacts", "/models/1/display", |m| set(m, CONTACTS, "/models/1/display", json!("api_token"))),
    (code::SECRET_MISUSE, "contacts", "/models/1/order/0/field", |m| set(m, CONTACTS, "/models/1/order/0/field", json!("api_token"))),
    (code::SECRET_MISUSE, "contacts", "/models/1/capabilities/embed/2", |m| push(m, CONTACTS, "/models/1/capabilities/embed", json!("api_token"))),
    (code::SEARCH_FIELD, "contacts", "/models/1/capabilities/search/0", |m| set(m, CONTACTS, "/models/1/capabilities/search/0", json!("credit_limit"))),
    (code::EMBED_PATH, "contacts", "/models/1/capabilities/embed/1", |m| set(m, CONTACTS, "/models/1/capabilities/embed/1", json!("employer.nope"))),
    (code::CONSTRAINT_NAME, "contacts", "/models/1/constraints/0/name", |m| set(m, CONTACTS, "/models/1/constraints/0/name", json!("Bad"))),
    (code::UNIQUE_FIELDS, "sales", "/models/1/constraints/0/fields/0", |m| set(m, SALES, "/models/1/constraints/0/fields/0", json!("lines"))),
    (code::UNIQUE_FIELDS, "sales", "/models/1/constraints/0/fields", |m| set(m, SALES, "/models/1/constraints/0/fields", json!([]))),
    (code::CHECK_SAME_ROW, "contacts", "/models/1/constraints/0/filter/0", |m| set(m, CONTACTS, "/models/1/constraints/0/filter/0", json!("employer.credit_limit"))),
    (code::CHECK_SAME_ROW, "contacts", "/models/1/constraints/0/filter/2", |m| set(m, CONTACTS, "/models/1/constraints/0/filter", json!(["owner", "=", {"$ctx": "user"}]))),
    (code::EXTENSION_TARGET, "sales", "/extensions/0/target", |m| set(m, SALES, "/extensions/0/target", json!("contacts:people"))),
    (code::EXTENSION_NOT_VISIBLE, "invoicing", "/extensions/0/target", |m| set(m, INVOICING, "/extensions", json!([{"target": "sales:order", "fields": [{"name": "paid", "stable_id": 1, "label": "Paid", "help": "Paid", "type": {"kind": "bool"}}]}]))),
    (code::EXTENSION_OWN_MODEL, "sales", "/extensions/0/target", |m| { set(m, SALES, "/extensions/0/target", json!("sales:currency")); set(m, SALES, "/extensions/0/fields", json!([])); push(m, SALES, "/extensions/0/fields", json!({"name": "symbol", "stable_id": 1, "label": "Symbol", "help": "Sign", "type": {"kind": "string"}, "pii": false})); }),
    (code::EXTENSION_EMPTY, "sales_invoicing", "/extensions/1/fields", |m| set(m, BRIDGE, "/extensions/1/fields", json!([]))),
    (code::ROLE_ID, "contacts", "/roles/2/id", |m| push(m, CONTACTS, "/roles", role("sales:admin"))),
    (code::DUPLICATE_ROLE, "contacts", "/roles/2/id", |m| push(m, CONTACTS, "/roles", role("contacts:user"))),
    (code::ROLE_IMPLIES, "contacts", "/roles/1/implies/0", |m| set(m, CONTACTS, "/roles/1/implies/0", json!("contacts:nobody"))),
    (code::ROLE_IMPLIES, "contacts", "/roles/1/implies/0", |m| set(m, CONTACTS, "/roles/1/implies/0", json!("sales:user"))),
    (code::ROLE_CYCLE, "contacts", "/roles/0/implies/0", |m| set(m, CONTACTS, "/roles/0/implies", json!(["contacts:manager"]))),
    (code::ACCESS_MODEL, "contacts", "/access/0/model", |m| set(m, CONTACTS, "/access/0/model", json!("contacts:people"))),
    (code::ACCESS_MODEL, "invoicing", "/access/1/model", |m| push(m, INVOICING, "/access", json!({"model": "sales:order", "role": "invoicing:user", "read": true}))),
    (code::ACCESS_ROLE, "contacts", "/access/0/role", |m| set(m, CONTACTS, "/access/0/role", json!("contacts:nobody"))),
    (code::ACCESS_EMPTY, "contacts", "/access/2", |m| set(m, CONTACTS, "/access/2/read", json!(false))),
    (code::DUPLICATE_ACCESS, "contacts", "/access/4", |m| { let copy = m[CONTACTS]["access"][0].clone(); push(m, CONTACTS, "/access", copy); }),
    (code::RULE_NAME, "contacts", "/rules/0/name", |m| set(m, CONTACTS, "/rules/0/name", json!("Own"))),
    (code::DUPLICATE_RULE, "contacts", "/rules/1/name", |m| set(m, CONTACTS, "/rules/1/name", json!("own_company"))),
    (code::DUPLICATE_RULE, "sales", "/rules/1/name", |m| push(m, SALES, "/rules", json!({"name": "own_contacts", "model": "contacts:contact", "filter": ["sale_warning", "!=", null], "ops": {"read": true}}))),
    (code::RULE_MODEL, "contacts", "/rules/0/model", |m| set(m, CONTACTS, "/rules/0/model", json!("contacts:people"))),
    (code::RULE_ROLE, "contacts", "/rules/1/roles/0", |m| set(m, CONTACTS, "/rules/1/roles/0", json!("contacts:nobody"))),
    (code::RULE_OPS, "contacts", "/rules/0/ops", |m| set(m, CONTACTS, "/rules/0/ops", json!({}))),
    (code::NO_ACCESS, "contacts", "/models/0", |m| { let access = at(m, CONTACTS, "/access").as_array_mut().unwrap_or_else(|| panic!("not an array")); access.truncate(2); }),
    (code::UNKNOWN_FIELD, "contacts", "/rules/1/filter/0", |m| rule_filter(m, json!(["nope", "=", 1]))),
    (code::UNKNOWN_FIELD, "contacts", "/rules/1/filter/and/1/not/0", |m| rule_filter(m, json!({"and": [["owner", "=", 1], {"not": ["nope", "=", 1]}]}))),
    (code::NOT_A_RELATION, "contacts", "/rules/1/filter/0", |m| rule_filter(m, json!(["owner.name", "=", 1]))),
    (code::NOT_A_RELATION, "contacts", "/rules/1/filter/0", |m| rule_filter(m, json!(["id.name", "=", 1]))),
    (code::OPERATOR, "contacts", "/rules/1/filter/1", |m| rule_filter(m, json!(["kind", "contains", "p"]))),
    (code::OPERATOR, "contacts", "/rules/1/filter/1", |m| rule_filter(m, json!(["tags", ">", 1]))),
    (code::VALUE_TYPE, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["owner", "=", "seven"]))),
    (code::VALUE_TYPE, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["data", "=", "x"]))),
    (code::VALUE_TYPE, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["owner", "=", {"$date": "today"}]))),
    (code::VALUE_TYPE, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["credit_limit", ">", 1e20]))),
    (code::VALUE_TYPE, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["name", "contains", 5]))),
    (code::ENUM_KEY, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["kind", "=", "robot"]))),
    (code::ENUM_KEY, "sales", "/models/1/capabilities/immutable_when/2", |m| set(m, SALES, "/models/1/capabilities/immutable_when/2", json!("closed"))),
    (code::DATE_EXPR, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["birthday", ">", {"$date": "yesterday"}]))),
    (code::CTX_KIND, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["name", "=", {"$ctx": "user"}]))),
    (code::CTX_KIND, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["owner", "=", {"$ctx": "companies"}]))),
    (code::NOT_STORED, "contacts", "/rules/1/filter/0", |m| rule_filter(m, json!(["score", ">", 1]))),
    (code::PATH_DEPTH, "contacts", "/rules/1/filter/0", |m| rule_filter(m, json!(["employer.employer.employer.employer.employer.name", "=", "x"]))),
    (code::NULL_IN_LIST, "contacts", "/rules/1/filter/2/1", |m| rule_filter(m, json!(["owner", "in", [1, null]]))),
    (code::VALUE_TYPE, "sales", "/rules/0/filter/2/0", |m| set(m, SALES, "/rules/0/filter", json!(["customer.tags", "in", ["vip"]]))),
    (code::VALUE_TYPE, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["birthday", "=", "2024-02-30"]))),
    (code::VALUE_TYPE, "contacts", "/rules/1/filter/2", |m| rule_filter(m, json!(["last_contacted", ">", "2024-01-10T25:00:00Z"]))),
    (code::CHECK_SAME_ROW, "contacts", "/models/1/constraints/0/filter/0", |m| set(m, CONTACTS, "/models/1/constraints/0/filter", json!(["employees", "=", null]))),
    (code::CHECK_SAME_ROW, "contacts", "/models/1/constraints/0/filter/0", |m| set(m, CONTACTS, "/models/1/constraints/0/filter", json!(["tags", "in", [1]]))),
    (code::UNKNOWN_TARGET, "contacts", "/models/1/fields/5/type/target", |m| set(m, CONTACTS, "/models/1/fields/5/type/target", json!("contacts:nobody"))),
    (code::TARGET_NOT_VISIBLE, "contacts", "/models/1/fields/5/type/target", |m| set(m, CONTACTS, "/models/1/fields/5/type", json!({"kind": "children", "target": "sales:order", "inverse": "customer"}))),
    (code::FOREIGN_ROLE_ACCESS, "invoicing", "/access/1/role", |m| push(m, INVOICING, "/access", json!({"model": "invoicing:invoice", "role": "contacts:user", "read": true}))),
    (code::FIELD_NOT_VISIBLE, "contacts", "/rules/1/filter/0", |m| rule_filter(m, json!(["sale_warning", "=", "x"]))),
    (code::DISPLAY, "contacts", "/models/1/display", |m| set(m, CONTACTS, "/models/1/display", json!("sale_warning"))),
    (code::SEARCH_FIELD, "contacts", "/models/1/capabilities/search/0", |m| set(m, CONTACTS, "/models/1/capabilities/search/0", json!("sale_warning"))),
    (code::ORDER, "contacts", "/models/1/order/0/field", |m| set(m, CONTACTS, "/models/1/order/0/field", json!("sale_warning"))),
    (code::COMPUTE_DEPENDS, "contacts", "/models/1/fields/15/compute/depends/0", |m| set(m, CONTACTS, "/models/1/fields/15/compute/depends/0", json!("sale_warning"))),
];

fn findings_of(mutate: fn(&mut Vec<Json>)) -> Vec<(&'static str, Severity, String, String)> {
    let mut m = all_json();
    mutate(&mut m);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .map(|f| (f.code, f.severity, f.module, f.pointer))
        .collect()
}

#[test]
fn each_mistake_gives_exactly_its_finding() {
    let mut wrong = Vec::new();
    for (i, (code, module, pointer, mutate)) in CASES.iter().enumerate() {
        let found = findings_of(*mutate);
        let found: Vec<_> = found
            .into_iter()
            .filter(|f| f.0 == *code || f.0 != code::NO_ACCESS)
            .map(|(c, _, m, p)| (c, m, p))
            .collect();
        if found != [(*code, (*module).to_owned(), (*pointer).to_owned())] {
            wrong.push(format!("case {i} {code} {module} {pointer}: got {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn warnings_are_warnings_and_fixes_are_given() {
    let warnings = [
        code::BRIDGE_INACTIVE,
        code::ACCESS_EMPTY,
        code::NO_ACCESS,
        code::FOREIGN_ROLE_ACCESS,
    ];
    for (code, _, _, mutate) in CASES {
        let found = findings_of(*mutate);
        let want = if warnings.contains(code) {
            Severity::Warning
        } else {
            Severity::Error
        };
        assert!(
            found.iter().filter(|f| f.0 == *code).all(|f| f.1 == want),
            "{code}"
        );
    }
    let mut m = all_json();
    set(
        &mut m,
        INVOICING,
        "/models/0/fields/1/type/target",
        json!("contacts:people"),
    );
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let finding = check(&manifests).remove(0);
    assert_eq!(
        finding.fix.as_deref(),
        Some("use one of: contacts:contact, contacts:tag, invoicing:invoice")
    );
    assert!(finding.is_error());
}

/// SQL reserved words are valid module, model and field names: every identifier is quoted.
#[test]
fn reserved_words_are_accepted() {
    let mut m = all_json();
    let mut select = module("select");
    select["models"] = json!([{"id": "select:order", "stable_id": 1, "label": "Order", "help": "Order",
        "fields": [{"name": "user", "stable_id": 1, "label": "User", "help": "Who",
                    "type": {"kind": "int"}},
                   {"name": "group", "stable_id": 2, "label": "Group", "help": "Where",
                    "type": {"kind": "string"}, "pii": false}]}]);
    m.push(select);
    set(
        &mut m,
        CONTACTS,
        "/models/1/fields/14/name",
        json!("select"),
    );
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let errors: Vec<_> = check(&manifests)
        .into_iter()
        .filter(zn_engine::check::Finding::is_error)
        .collect();
    assert_eq!(errors, []);
    let reg =
        zn_engine::registry::Registry::load(&manifests, &zn_engine::physical::Catalog::default())
            .unwrap_or_else(|e| panic!("{e:?}"));
    let order = reg.model("select:order").unwrap_or_else(|| panic!("model"));
    assert!(order.field("user").is_some() && order.field("group").is_some());
    assert!(
        reg.model("contacts:contact")
            .is_some_and(|c| c.field("select").is_some())
    );
}

/// Mistakes in all three passes of one installation are all reported, none hiding another.
#[test]
fn every_pass_reports_in_one_run() {
    let found = findings_of(|m| {
        remove(m, CONTACTS, "/models/1/fields/10", "pii"); // per manifest
        set(
            m,
            INVOICING,
            "/models/0/fields/1/type/target",
            json!("contacts:people"),
        ); // while building
        set(m, CONTACTS, "/models/1/display", json!("nope")); // against the registry
        rule_filter(m, json!(["kind", "=", "robot"])); // filter compile
    });
    let found: Vec<_> = found.into_iter().map(|(c, _, m, p)| (c, m, p)).collect();
    let want = [
        (code::PII_MISSING, "contacts", "/models/1/fields/10/pii"),
        (code::DISPLAY, "contacts", "/models/1/display"),
        (code::ENUM_KEY, "contacts", "/rules/1/filter/2"),
        (
            code::UNKNOWN_TARGET,
            "invoicing",
            "/models/0/fields/1/type/target",
        ),
    ];
    for (code, module, pointer) in want {
        assert!(
            found.contains(&(code, module.to_owned(), pointer.to_owned())),
            "{code} {pointer} missing from {found:?}"
        );
    }
    assert_eq!(found.len(), want.len(), "{found:?}");
}

/// Every code `zn check` can emit is exercised by a case here or in the golden tests.
#[test]
fn every_code_has_a_test() {
    let source = include_str!("../src/check.rs");
    let tests = [
        include_str!("findings.rs"),
        include_str!("golden.rs"),
        include_str!("access.rs"),
        include_str!("registry.rs"),
        include_str!("logic.rs"),
        include_str!("disabled.rs"),
        include_str!("schedules.rs"),
        include_str!("authoring.rs"),
    ]
    .concat();
    let docs = include_str!("../../../docs/error-codes.md");
    for line in source
        .lines()
        .filter(|l| l.trim_start().starts_with("pub const "))
    {
        let name = line
            .trim_start()
            .trim_start_matches("pub const ")
            .split(':')
            .next()
            .unwrap_or_default();
        let value = line.split('"').nth(1).unwrap_or_default();
        assert!(
            tests.contains(&format!("code::{name}")),
            "{name} ({value}) has no test"
        );
        assert!(
            docs.contains(&format!("`{value}`")),
            "{value} is not in docs/error-codes.md"
        );
    }
}

/// A path segment the registry could not resolve compiles to `False` with no error, which a `not`
/// would turn into `TRUE`; that is safe only because `Registry::load` refuses every installation with
/// one. Each shape that marks a field or model broken, loaded for real (`ZN-E184` disabled targets in
/// `disabled.rs`, `ZN-E116` column collisions in `registry.rs`).
#[test]
fn broken_segments_never_load() {
    let broken = [
        code::UNKNOWN_TARGET,
        code::TARGET_NOT_VISIBLE,
        code::FIELD_NAME,
        code::SYSTEM_COLUMN,
        code::DUPLICATE_FIELD_STABLE_ID,
        code::DUPLICATE_MODEL_STABLE_ID,
        code::TABLE_COLLISION,
    ];
    let mut seen = Vec::new();
    for (i, (code, _, _, mutate)) in CASES.iter().enumerate() {
        if !broken.contains(code) {
            continue;
        }
        let mut m = all_json();
        mutate(&mut m);
        let manifests: Vec<_> = m.into_iter().map(manifest).collect();
        match Registry::load(&manifests, &Catalog::default()) {
            Ok(_) => panic!("case {i} {code} loaded"),
            Err(found) => assert!(found.iter().any(|f| f.code == *code), "case {i} {code}"),
        }
        seen.push(*code);
    }
    for code in broken {
        assert!(seen.contains(&code), "no case for {code}");
    }
}
