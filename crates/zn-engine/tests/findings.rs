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
    (code::SYSTEM_COLUMN, "contacts", "/models/1/fields/14/name", |m| set(m, CONTACTS, "/models/1/fields/14/name", json!("set"))),
    (code::SYSTEM_COLUMN, "contacts", "/models/1/fields/14/name", |m| set(m, CONTACTS, "/models/1/fields/14/name", json!("constructor"))),
    (code::SYSTEM_COLUMN, "sales", "/extensions/0/fields/1/name", |m| set(m, SALES, "/extensions/0/fields/1/name", json!("set"))),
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
    (code::CHECK_SAME_ROW, "contacts", "/models/1/constraints/0/filter/0", |m| set(m, CONTACTS, "/models/1/constraints/0", credit_check(&json!(["employer.credit_limit", ">=", 0])))),
    (code::CHECK_SAME_ROW, "contacts", "/models/1/constraints/0/filter/2", |m| set(m, CONTACTS, "/models/1/constraints/0", credit_check(&json!(["owner", "=", {"$ctx": "user"}])))),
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
    (code::CHECK_SAME_ROW, "contacts", "/models/1/constraints/0/filter/0", |m| set(m, CONTACTS, "/models/1/constraints/0", credit_check(&json!(["employees", "=", null])))),
    (code::CHECK_SAME_ROW, "contacts", "/models/1/constraints/0/filter/0", |m| set(m, CONTACTS, "/models/1/constraints/0", credit_check(&json!(["tags", "in", [1]])))),
    (code::UNKNOWN_TARGET, "contacts", "/models/1/fields/5/type/target", |m| set(m, CONTACTS, "/models/1/fields/5/type/target", json!("contacts:nobody"))),
    (code::TARGET_NOT_VISIBLE, "contacts", "/models/1/fields/5/type/target", |m| set(m, CONTACTS, "/models/1/fields/5/type", json!({"kind": "children", "target": "sales:order", "inverse": "customer"}))),
    (code::FOREIGN_ROLE_ACCESS, "invoicing", "/access/1/role", |m| push(m, INVOICING, "/access", json!({"model": "invoicing:invoice", "role": "contacts:user", "read": true}))),
    (code::FIELD_NOT_VISIBLE, "contacts", "/rules/1/filter/0", |m| rule_filter(m, json!(["sale_warning", "=", "x"]))),
    (code::DISPLAY, "contacts", "/models/1/display", |m| set(m, CONTACTS, "/models/1/display", json!("sale_warning"))),
    (code::SEARCH_FIELD, "contacts", "/models/1/capabilities/search/0", |m| set(m, CONTACTS, "/models/1/capabilities/search/0", json!("sale_warning"))),
    (code::ORDER, "contacts", "/models/1/order/0/field", |m| set(m, CONTACTS, "/models/1/order/0/field", json!("sale_warning"))),
    (code::COMPUTE_DEPENDS, "contacts", "/models/1/fields/15/compute/depends/0", |m| set(m, CONTACTS, "/models/1/fields/15/compute/depends/0", json!("sale_warning"))),
    (code::UNINDEXED_PATH, "contacts", "/models/1/order/0/field", |m| set(m, CONTACTS, "/models/1/order/0/field", json!("notes"))),
    (code::UNINDEXED_PATH, "contacts", "/rules/1/filter/0", |m| rule_filter(m, json!(["notes", "=", "x"]))),
    (code::SUBSTRING_PATH, "contacts", "/rules/1/filter/0", |m| rule_filter(m, json!(["name", "starts_with", "x"]))),
    (code::RESERVED_MODULE, "zn", "/module/name", |m| { let mut zn = module("zn"); zn["models"] = json!([model("zn:tenant_change", 1)]); m.push(zn); }),
    (code::RESERVED_MODULE, "zn_tenant", "/module/name", |m| { let mut zn = module("zn_tenant"); zn["models"] = json!([model("zn_tenant:change", 1)]); m.push(zn); }),
    (code::RESERVED_MODULE, "zn_x", "/module/name", |m| m.push(module("zn_x"))),
    (code::RESERVED_MODULE, "pg", "/module/name", |m| { let mut pg = module("pg"); pg["models"] = json!([model("pg:class", 1)]); m.push(pg); }),
    (code::RESERVED_MODULE, "pg_stat", "/module/name", |m| { let mut pg = module("pg_stat"); pg["models"] = json!([model("pg_stat:activity", 1)]); m.push(pg); }),
];

/// The warnings a case's mistake also gives, by case index: a field made secret, unsortable or
/// unindexable leaves a declared path no planned index covers (`ZN-E330`), and a filter changed to a
/// substring match one no index serves (`ZN-E331`). `(case, its code, warning, module, pointer)`.
const CASCADES: &[(usize, &str, &str, &str, &str)] = &[
    (
        59,
        code::SECRET_MISUSE,
        code::UNINDEXED_PATH,
        "contacts",
        "/rules/1/filter/0",
    ),
    (
        59,
        code::SECRET_MISUSE,
        code::UNINDEXED_PATH,
        "sales",
        "/rules/0/filter/0",
    ),
    (
        62,
        code::SECRET_MISUSE,
        code::UNINDEXED_PATH,
        "contacts",
        "/models/1/order/0/field",
    ),
    (
        96,
        code::OPERATOR,
        code::SUBSTRING_PATH,
        "contacts",
        "/rules/1/filter/0",
    ),
    (
        99,
        code::VALUE_TYPE,
        code::UNINDEXED_PATH,
        "contacts",
        "/rules/1/filter/0",
    ),
    (
        102,
        code::VALUE_TYPE,
        code::SUBSTRING_PATH,
        "contacts",
        "/rules/1/filter/0",
    ),
    (
        119,
        code::FIELD_NOT_VISIBLE,
        code::UNINDEXED_PATH,
        "contacts",
        "/rules/1/filter/0",
    ),
    (
        122,
        code::ORDER,
        code::UNINDEXED_PATH,
        "contacts",
        "/models/1/order/0/field",
    ),
];

/// A `where` check constraint over the contacts' credit limit, replacing the fixture's first constraint.
fn credit_check(filter: &Json) -> Json {
    json!({"kind": "check", "name": "credit_positive", "filter": filter,
           "message": "The credit limit cannot be negative"})
}

fn findings_of(mutate: fn(&mut Vec<Json>)) -> Vec<(&'static str, Severity, String, String)> {
    let mut m = all_json();
    mutate(&mut m);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        // The same-row cases mutate in a `where` check, also refused as not plannable yet; that refusal
        // has its own test below.
        .filter(|f| f.code != code::CHECK_NOT_PLANNED)
        .map(|f| (f.code, f.severity, f.module, f.pointer))
        .collect()
}

/// A `where` check is refused by `zn check`, as the planner refuses it at install (`ZN-M060`), with the
/// planner's fix text; unique and logic constraints are not.
#[test]
fn a_where_check_is_refused_at_check_time() {
    let mut m = all_json();
    set(
        &mut m,
        CONTACTS,
        "/models/1/constraints/0",
        credit_check(&json!(["credit_limit", ">=", 0])),
    );
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let found: Vec<_> = check(&manifests)
        .into_iter()
        .filter(|f| f.code == code::CHECK_NOT_PLANNED)
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    let f = &found[0];
    assert!(f.is_error());
    assert_eq!(
        (f.module.as_str(), f.pointer.as_str()),
        ("contacts", "/models/1/constraints/0")
    );
    assert!(f.message.contains("ZN-M060"), "{}", f.message);
    assert_eq!(
        f.fix.as_deref(),
        Some(zn_engine::manifest::CHECK_UNPLANNED_FIX)
    );
}

#[test]
fn only_a_where_check_is_unplanned() {
    use zn_engine::manifest::Constraint;
    let unique = Constraint::Unique {
        name: "u".into(),
        fields: vec![],
        message: String::new(),
    };
    let logic = Constraint::Logic {
        name: "l".into(),
        function: "f".into(),
        depends: vec![],
        message: String::new(),
    };
    let check = Constraint::Check {
        name: "c".into(),
        filter: serde_json::from_value(json!(["a", "=", 1])).unwrap_or_else(|e| panic!("{e}")),
        message: String::new(),
    };
    assert!(unique.planner_renders() && logic.planner_renders() && !check.planner_renders());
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
        let mut want = vec![(*code, (*module).to_owned(), (*pointer).to_owned())];
        for (case, case_code, extra, extra_module, extra_pointer) in CASCADES {
            if *case == i {
                assert_eq!(case_code, code, "case {i} moved");
                want.push((
                    extra,
                    (*extra_module).to_owned(),
                    (*extra_pointer).to_owned(),
                ));
            }
        }
        // `zn check` sorts by module, pointer and code.
        want.sort_by(|a, b| (&a.1, &a.2, a.0).cmp(&(&b.1, &b.2, b.0)));
        if found != want {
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
        code::UNINDEXED_PATH,
        code::SUBSTRING_PATH,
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
        include_str!("mail.rs"),
        include_str!("privacy.rs"),
        include_str!("sequence.rs"),
        include_str!("templates.rs"),
        include_str!("views.rs"),
        include_str!("view_tree.rs"),
        include_str!("view_patches.rs"),
        include_str!("callers.rs"),
        include_str!("money.rs"),
        include_str!("untrusted.rs"),
        include_str!("targets.rs"),
        include_str!("../src/check/view_options/tests.rs"),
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

// ── Formula scale and size (ZN-E270, ZN-E271, ZN-E273) on the formula fixture ──

const FORMULAS: &str = include_str!("fixtures/formulas.json");

fn formulas_json() -> Json {
    serde_json::from_str(FORMULAS).unwrap_or_else(|e| panic!("{e}"))
}

/// The record field `name` of the formula fixture.
fn record_field<'a>(m: &'a mut Json, name: &str) -> &'a mut Json {
    m["models"][0]["fields"]
        .as_array_mut()
        .and_then(|f| f.iter_mut().find(|f| f["name"] == name))
        .unwrap_or_else(|| panic!("no field {name}"))
}

fn errors(m: Json) -> Vec<(&'static str, String)> {
    check(&[manifest(m)])
        .into_iter()
        .filter(|f| f.severity == Severity::Error)
        .map(|f| (f.code, f.pointer))
        .collect()
}

/// The formula fixture with each `(field, formula)` on `calc:record` (`depends` derived from it, as
/// the build does), and its errors as `(code, pointer)`.
fn formula_findings(changes: &[(&str, Json)]) -> Vec<(&'static str, String)> {
    let mut m = formulas_json();
    for (name, formula) in changes {
        let parsed: zn_engine::manifest::Formula =
            serde_json::from_value(formula.clone()).unwrap_or_else(|e| panic!("{formula}: {e}"));
        let field = record_field(&mut m, name);
        field["compute"]["formula"] = formula.clone();
        field["compute"]["depends"] = json!(derived(&parsed, field));
    }
    errors(m)
}

/// `/models/0/fields/<i>/compute/formula` of the fixture's record field `name`.
fn formula_at(name: &str) -> String {
    let i = formulas_json()["models"][0]["fields"]
        .as_array()
        .and_then(|f| f.iter().position(|f| f["name"] == name))
        .unwrap_or_else(|| panic!("no field {name}"));
    format!("/models/0/fields/{i}/compute/formula")
}

fn field(name: &str) -> Json {
    json!({"field": name})
}

/// A balanced `add` tree over `leaves` (depth log2, far below the nesting limit).
fn added(leaves: &[Json]) -> Json {
    if let [one] = leaves {
        return one.clone();
    }
    let (a, b) = leaves.split_at(leaves.len() / 2);
    json!({"op": "add", "args": [added(a), added(b)]})
}

#[test]
fn the_formula_fixture_is_clean() {
    assert_eq!(formula_findings(&[]), vec![]);
}

#[test]
fn a_formula_keeps_at_most_the_decimals_of_its_field() {
    // `amount` is decimal(16,2).
    let at = formula_at("amount");
    let price = field("price");
    let cases = [
        (
            json!({"op": "mul", "args": [field("quantity"), price]}),
            true,
        ),
        (
            json!({"op": "mul", "args": [price, {"value": "1.5"}]}),
            false,
        ),
        (
            json!({"op": "mul", "args": [price, {"value": "1.5"}], "scale": 2}),
            true,
        ),
        (
            json!({"op": "round", "args": [field("rate")], "scale": 2}),
            true,
        ),
        (field("rate"), false),
        (
            json!({"op": "add", "args": [price, {"value": "0.001"}]}),
            false,
        ),
        (
            json!({"op": "div", "args": [price, field("quantity")], "scale": 3}),
            false,
        ),
        (field("fee"), false),
        (
            json!({"op": "round", "args": [field("fee")], "scale": 2}),
            true,
        ),
        (
            json!({"op": "sum", "path": "lines", "of": field("weight")}),
            false,
        ),
        (
            json!({"op": "sum", "path": "lines", "of": field("amount")}),
            true,
        ),
        (
            json!({"op": "sub", "args": [field("id"), field("quantity")]}),
            true,
        ),
    ];
    for (formula, fits) in cases {
        let want = if fits {
            vec![]
        } else {
            vec![(code::FORMULA_SCALE, at.clone())]
        };
        assert_eq!(
            formula_findings(&[("amount", formula.clone())]),
            want,
            "{formula}"
        );
    }
}

#[test]
fn a_money_formula_needs_a_known_scale() {
    // `total` is money: an unknown scale is `ZN-E471` (docs/decisions.md 7.20 part 5), and cut to
    // the currency it is known.
    let at = formula_at("total");
    let charges = json!({"op": "sum", "path": "lines", "of": field("charge")});
    assert_eq!(
        formula_findings(&[("total", charges.clone())]),
        vec![(code::MONEY_TARGET, at)]
    );
    let rounded = json!({"op": "round", "args": [charges], "scale": "currency"});
    assert_eq!(formula_findings(&[("total", rounded)]), vec![]);
}

#[test]
fn a_formula_scale_is_at_most_255() {
    let at = formula_at("total");
    let cut = |scale: u32| json!({"op": "round", "args": [field("price")], "scale": scale});
    // 255 is a scale, one money refuses for its decimals; 256 is none.
    assert_eq!(
        formula_findings(&[("total", cut(255))]),
        vec![(code::MONEY_TARGET, at.clone())]
    );
    assert_eq!(
        formula_findings(&[("total", cut(256))]),
        vec![(code::FORMULA_SCALE_MAX, format!("{at}/scale"))]
    );
    // An exact product past 255 decimals has no known scale (ZN-E471 on money), cut or not: every
    // intermediate value stays at 255 decimals or fewer, so no evaluator can differ.
    let wide = format!("0.{}", "1".repeat(39));
    let product = (0..6).fold(
        json!({"value": wide}),
        |acc, _| json!({"op": "mul", "args": [acc, {"value": wide}]}),
    );
    assert_eq!(
        formula_findings(&[("total", product.clone())]),
        vec![(code::MONEY_TARGET, at.clone())]
    );
    let cut_product = json!({"op": "round", "args": [product], "scale": "currency"});
    assert_eq!(
        formula_findings(&[("total", cut_product)]),
        vec![(code::MONEY_TARGET, at)]
    );
    // At 255 exactly, the cut product is fine: 6 x 39 + 21.
    let at_limit = (0..6).fold(
        json!({"value": format!("0.{}", "1".repeat(21))}),
        |acc, _| json!({"op": "mul", "args": [acc, {"value": wide}]}),
    );
    let cut_at_limit = json!({"op": "round", "args": [at_limit], "scale": "currency"});
    assert_eq!(formula_findings(&[("total", cut_at_limit)]), vec![]);
}

#[test]
fn a_formula_fits_one_statement_at_the_limits_and_not_one_above() {
    let at = formula_at("doubled");
    let size = |formula: Json| formula_findings(&[("doubled", formula)]);
    let refused = vec![(code::FORMULA_SIZE, at)];
    // Literals: 32, then 33.
    let ones = |n: usize| added(&vec![json!({"value": "1"}); n]);
    assert_eq!(size(ones(32)), vec![]);
    assert_eq!(size(ones(33)), refused);
    // Rendered nodes: a tree of 128 fields is 255 nodes, a round (half_up, no fence) makes 256.
    let fields = |n: usize| added(&vec![field("quantity"); n]);
    assert_eq!(
        size(json!({"op": "round", "args": [fields(128)], "scale": 0})),
        vec![]
    );
    assert_eq!(
        size(json!({"op": "round", "args": [fields(129)], "scale": 0})),
        refused
    );
    // A ref path counts its hops: `customer.region.factor` is 5 nodes (two hops of two, the column).
    let factors = |n: usize| added(&vec![field("customer.region.factor"); n]);
    let down = |f: Json| json!({"op": "round", "args": [f], "scale": 3, "mode": "down"});
    assert_eq!(size(down(factors(42))), vec![], "42 * 5 + 41 + 1 = 252");
    assert_eq!(size(down(factors(43))), refused, "43 * 5 + 42 + 1 = 258");
    // Fenced subqueries: 16 divisions are 32, a half_even round one more.
    let div = json!({"op": "div", "args": [field("quantity"), field("quantity")], "scale": 0});
    let divs = added(&vec![div; 16]);
    assert_eq!(size(divs.clone()), vec![]);
    assert_eq!(
        size(json!({"op": "round", "args": [divs], "scale": 0, "mode": "half_even"})),
        refused
    );
}

#[test]
fn a_formula_counts_the_same_row_formulas_it_reads_inlined() {
    // `amount` at 128 nodes passes alone; `taxed` reads it twice (1 + 2 * 128 = 257 nodes), and
    // so does `doubled`, through `half` (not stored, inlined itself: 1 + 2 * (1 + 128 + 1)).
    let tree = added(&vec![field("quantity"); 64]);
    let amount = json!({"op": "round", "args": [tree], "scale": 2, "mode": "down"});
    let twice = json!({"op": "add", "args": [field("amount"), field("amount")]});
    let doubled = (code::FORMULA_SIZE, formula_at("doubled"));
    assert_eq!(
        formula_findings(&[("amount", amount.clone())]),
        vec![doubled.clone()],
        "amount itself fits at 128 nodes"
    );
    assert_eq!(
        formula_findings(&[("amount", amount), ("taxed", twice)]),
        vec![(code::FORMULA_SIZE, formula_at("taxed")), doubled]
    );
}

#[test]
fn a_formula_reads_numbers_that_are_stored_or_formulas() {
    // A datetime system column is no number.
    let at = formula_at("amount");
    let created = json!({"op": "round", "args": [field("created_at")], "scale": 2});
    assert_eq!(
        formula_findings(&[("amount", created)]),
        vec![(code::FORMULA, format!("{at}/args/0/field"))]
    );
    // A compute logic runs on read has no column: `half` without its formula.
    let mut m = formulas_json();
    record_field(&mut m, "half")["compute"] =
        json!({"function": "calc$record$compute$half", "depends": ["amount"]});
    assert_eq!(
        errors(m),
        vec![
            (
                code::FORMULA,
                format!("{}/args/0/field", formula_at("doubled"))
            ),
            (
                code::FORMULA,
                format!("{}/args/1/field", formula_at("doubled"))
            )
        ]
    );
}

#[test]
fn a_stored_sum_reading_through_a_ref_is_warned_about() {
    let warnings = |changes: &[(&str, Json)]| -> Vec<(&'static str, String)> {
        let mut m = formulas_json();
        for (name, formula) in changes {
            let parsed: zn_engine::manifest::Formula = serde_json::from_value(formula.clone())
                .unwrap_or_else(|e| panic!("{formula}: {e}"));
            let field = record_field(&mut m, name);
            field["compute"]["formula"] = formula.clone();
            field["compute"]["depends"] = json!(derived(&parsed, field));
        }
        check(&[manifest(m)])
            .into_iter()
            .filter(|f| f.code == code::SUM_THROUGH_REF)
            .map(|f| {
                assert_eq!(f.severity, Severity::Warning);
                (f.code, f.pointer)
            })
            // `scaled` sums over the ref_many `tags`: warned about in every case (below).
            .filter(|(_, p)| !p.starts_with(&formula_at("scaled")))
            .collect()
    };
    // The fixture's `scaled` sums over a ref_many: a link change is no child write, so the owner
    // is recomputed in full.
    let all: Vec<_> = check(&[manifest(formulas_json())])
        .into_iter()
        .filter(|f| f.code == code::SUM_THROUGH_REF)
        .map(|f| f.pointer)
        .collect();
    assert_eq!(
        all,
        vec![
            format!("{}/args/1", formula_at("scaled")),
            formula_at("costs")
        ]
    );
    // The fixture's `costs`: sum over lines of count x product.cost.
    assert_eq!(
        warnings(&[]),
        vec![(code::SUM_THROUGH_REF, formula_at("costs"))]
    );
    // Without the ref: no warning.
    let own = json!({"op": "sum", "path": "lines", "of": {"op": "mul", "args": [field("count"), field("amount")]}});
    assert_eq!(warnings(&[("costs", own)]), vec![]);
    // Nested sums without a ref: no warning. Through a ref, the pointer names the sum.
    let nested = json!({"op": "round", "args": [{"op": "sum", "path": "lines", "of": {"op": "sum", "path": "parts",
        "of": {"op": "mul", "args": [field("units"), field("cost")]}}}], "scale": 2});
    assert_eq!(warnings(&[("costs", nested)]), vec![]);
    let through = json!({"op": "round", "args": [{"op": "sum", "path": "lines", "of": field("product.group.margin")}], "scale": 2});
    assert_eq!(
        warnings(&[("costs", through)]),
        vec![(
            code::SUM_THROUGH_REF,
            format!("{}/args/0", formula_at("costs"))
        )]
    );
    // Not stored: computed on read, nothing to keep up to date.
    let mut m = formulas_json();
    let costs = record_field(&mut m, "costs");
    costs["compute"]
        .as_object_mut()
        .unwrap_or_else(|| panic!("compute"))
        .remove("store");
    let found: Vec<_> = check(&[manifest(m)])
        .into_iter()
        .filter(|f| f.code == code::SUM_THROUGH_REF && f.pointer.starts_with(&formula_at("costs")))
        .collect();
    assert_eq!(found, vec![]);
}

// ── Formula cycles (ZN-E275) and chains that would grow exponentially (ZN-E271) ──

/// The formula fixture with each record field in `virtual_fields` no longer stored.
fn without_store(m: &mut Json, virtual_fields: &[&str]) {
    for name in virtual_fields {
        record_field(m, name)["compute"]
            .as_object_mut()
            .unwrap_or_else(|| panic!("compute"))
            .remove("store");
    }
}

/// Errors of the formula fixture after `changes` (formulas, `depends` derived) with
/// `virtual_fields` not stored.
fn errors_with(changes: &[(&str, Json)], virtual_fields: &[&str]) -> Vec<(&'static str, String)> {
    let mut m = formulas_json();
    without_store(&mut m, virtual_fields);
    for (name, formula) in changes {
        let parsed: zn_engine::manifest::Formula =
            serde_json::from_value(formula.clone()).unwrap_or_else(|e| panic!("{formula}: {e}"));
        let field = record_field(&mut m, name);
        field["compute"]["formula"] = formula.clone();
        field["compute"]["depends"] = json!(derived(&parsed, field));
    }
    errors(m)
}

#[test]
fn a_formula_reading_itself_is_refused() {
    let plus_one = |name: &str| json!({"op": "add", "args": [field(name), {"value": "1"}]});
    let cycle = |name: &str| (code::FORMULA_CYCLE, formula_at(name));
    // Self, stored and not stored.
    assert_eq!(
        errors_with(&[("amount", plus_one("amount"))], &[]),
        vec![cycle("amount")]
    );
    assert_eq!(
        errors_with(&[("half", plus_one("half"))], &[]),
        vec![cycle("half")]
    );
    // Two fields, stored: `amount` reads `taxed`, `taxed` reads `amount`.
    // Findings are sorted by pointer: field 10 before field 9.
    let two = [("amount", plus_one("taxed")), ("taxed", plus_one("amount"))];
    assert_eq!(
        errors_with(&two, &[]),
        vec![cycle("taxed"), cycle("amount")],
    );
    // Two fields, not stored: `half` reads `doubled`, which reads `half`.
    let both_virtual = [("half", plus_one("doubled"))];
    assert_eq!(
        errors_with(&both_virtual, &["doubled"]),
        vec![cycle("half"), cycle("doubled")]
    );
    // A stored formula read through a ref, or summed, is a column: no cycle. `scaled` sums the
    // tags' points; `costs` reads the lines' products: both read stored values of other rows.
    assert_eq!(errors_with(&[], &[]), vec![]);
}

/// Forty fields `c0` to `c39` on the record, `c<i>` adding `c<i-1>` to itself (`c0` reads `quantity`):
/// inlined, `c<i>` has 2^(i+1) - 1 nodes.
fn doubling_chain(stored: bool) -> Json {
    let mut m = formulas_json();
    let fields = m["models"][0]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("fields"));
    for i in 0..40_u32 {
        let formula = if i == 0 {
            field("quantity")
        } else {
            let prev = format!("c{}", i - 1);
            json!({"op": "add", "args": [field(&prev), field(&prev)]})
        };
        let parsed: zn_engine::manifest::Formula =
            serde_json::from_value(formula.clone()).unwrap_or_else(|e| panic!("{e}"));
        let mut compute = json!({"function": "calc$record$compute$half", "depends": parsed.paths(), "formula": formula});
        if stored {
            compute["store"] = json!(true);
        }
        fields.push(
            json!({"name": format!("c{i}"), "stable_id": 100 + i, "label": format!("Chain {i}"),
            "help": "A doubling chain", "type": {"kind": "decimal", "precision": 30, "scale": 0},
            "readonly": true, "compute": compute}),
        );
    }
    m
}

#[test]
fn a_doubling_chain_of_forty_formulas_is_refused_fast_where_it_passes_the_limit() {
    for stored in [true, false] {
        let started = std::time::Instant::now();
        let found = errors(doubling_chain(stored));
        let elapsed = started.elapsed();
        assert!(elapsed.as_secs() < 5, "stored {stored}: {elapsed:?}");
        // `c7` has 255 nodes, `c8` 511: c8 to c39 are refused, each once, and nothing else.
        let refused: Vec<String> = found
            .iter()
            .map(|(c, p)| {
                assert_eq!(*c, code::FORMULA_SIZE, "stored {stored}: {found:?}");
                p.clone()
            })
            .collect();
        assert_eq!(refused.len(), 32, "stored {stored}: {found:?}");
        assert!(
            refused[0].contains("/fields/25/"),
            "c8 is field 17 + 8: {refused:?}"
        );
    }
}

/// Module names next to the reserved `zn_` and `pg_` prefixes whose tables can never reach them pass.
#[test]
fn names_near_a_reserved_prefix_are_accepted() {
    let mut m = all_json();
    for name in ["znx", "z_n", "z", "zn1", "pgx", "p_g", "p"] {
        let mut near = module(name);
        near["models"] = json!([model(&format!("{name}:n_tenant_change"), 1)]);
        m.push(near);
    }
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let errors: Vec<_> = check(&manifests)
        .into_iter()
        .filter(zn_engine::check::Finding::is_error)
        .collect();
    assert_eq!(errors, []);
}

// ── the window filter in a declared filter | docs/decisions.md 4.2 part 3, #603 PR 0 ──

/// A change to the fixture manifests.
type Mutation = Box<dyn FnOnce(&mut Vec<Json>)>;

/// A window over `start`, a month of 2026.
fn window(start: &str) -> Json {
    json!({"window": {"start": start, "from": "2026-01-01", "to": "2026-02-01"}})
}

/// The errors of the fixtures after `mutate`, but the `where` check's own refusal.
fn window_errors(mutate: impl FnOnce(&mut Vec<Json>)) -> Vec<(&'static str, String, String)> {
    let mut m = all_json();
    mutate(&mut m);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.severity == Severity::Error && f.code != code::CHECK_NOT_PLANNED)
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

#[test]
fn a_window_in_every_declared_filter_is_one_f219_at_its_pointer() {
    let own = json!(["owner", "=", {"$ctx": "user"}]);
    let in_and = json!({"and": [own, window("last_contacted")]});
    let cases: Vec<(&str, &str, Mutation)> = vec![
        (
            "contacts",
            "/rules/1/filter/window",
            Box::new(|m| rule_filter(m, window("last_contacted"))),
        ),
        (
            "contacts",
            "/models/1/constraints/0/filter/window",
            Box::new(|m| {
                set(
                    m,
                    CONTACTS,
                    "/models/1/constraints/0",
                    credit_check(&window("birthday")),
                );
            }),
        ),
        (
            "contacts",
            "/models/1/constraints/1/filter/and/1/window",
            Box::new(move |m| {
                push(
                    m,
                    CONTACTS,
                    "/models/1/constraints",
                    json!({"kind": "caller", "name": "recent", "filter": in_and,
                           "message": "Only recent contacts", "field": "last_contacted"}),
                );
            }),
        ),
        (
            "sales",
            "/models/1/actions/0/when/window",
            Box::new(|m| set(m, SALES, "/models/1/actions/0/when", window("ordered_on"))),
        ),
        (
            "sales",
            "/models/1/capabilities/immutable_when/window",
            Box::new(|m| {
                set(
                    m,
                    SALES,
                    "/models/1/capabilities/immutable_when",
                    window("ordered_on"),
                );
            }),
        ),
        (
            "sales",
            "/schedules/0/filter/window",
            Box::new(|m| {
                m[SALES]["schedules"] = json!([{
                    "name": "nightly", "label": "Nightly", "help": "Looks at orders every night",
                    "cron": "0 2 * * *", "function": "confirmOrders", "run_as": "sales:manager",
                    "model": "sales:order", "filter": window("ordered_on"), "reads": ["state"]
                }]);
            }),
        ),
    ];
    assert_eq!(window_errors(|_| {}), [], "the fixtures are clean");
    for (module, pointer, mutate) in cases {
        assert_eq!(
            window_errors(mutate),
            [(code::WINDOW_DECLARED, module.to_owned(), pointer.to_owned())],
            "{pointer}"
        );
    }
}

/// The `depends` the build derives for `formula` stored in the record's `field`: a sum of the
/// lines' money compares their currency, and into money the record's; a cut to the currency reads
/// its decimals last (docs/decisions.md 7.20 part 5).
fn derived(formula: &zn_engine::manifest::Formula, field: &Json) -> Vec<String> {
    let mut paths = formula.paths();
    if paths.iter().any(|p| p == "lines.charge") {
        paths.push("lines.currency".to_owned());
        if field["type"]["kind"] == "money" {
            paths.push("currency".to_owned());
        }
    }
    if formula.has_currency_cut() && field["type"]["kind"] == "money" {
        paths.push("currency.decimals".to_owned());
    }
    paths
}

// ── A money formula with a fixed number of decimals | #1086 ──

/// The `ZN-E471` findings of the fixture with `formula` in its money field `total`, whole.
fn money_target_findings(formula: &Json) -> Vec<zn_engine::check::Finding> {
    let mut m = formulas_json();
    let parsed: zn_engine::manifest::Formula =
        serde_json::from_value(formula.clone()).unwrap_or_else(|e| panic!("{formula}: {e}"));
    let total = record_field(&mut m, "total");
    total["compute"]["formula"] = formula.clone();
    total["compute"]["depends"] = json!(derived(&parsed, total));
    let found = check(&[manifest(m)]);
    found
        .into_iter()
        .filter(|f| f.severity == Severity::Error)
        .collect()
}

#[test]
fn a_fixed_number_of_decimals_into_money_is_refused() {
    let round = |arg: Json, scale: u32| json!({"op": "round", "args": [arg], "scale": scale});
    let amounts = json!({"op": "sum", "path": "lines", "of": field("amount")});
    let charges = json!({"op": "sum", "path": "lines", "of": field("charge")});
    let cases = [
        (round(amounts.clone(), 1), 1),
        (round(amounts.clone(), 2), 2),
        (round(amounts.clone(), 18), 18),
        // Money too, and the record's own in the target's currency: two digits are not its decimals.
        (round(charges, 2), 2),
        (round(field("fee"), 2), 2),
        // Uncut: a decimal keeps its own digits, a product of two adds them up.
        (amounts, 2),
        (field("amount"), 2),
        (
            json!({"op": "mul", "args": [field("price"), field("rate")]}),
            6,
        ),
        (
            json!({"op": "div", "args": [field("price"), field("quantity")], "scale": 3}),
            3,
        ),
        (
            json!({"op": "add", "args": [field("quantity"), {"value": "0.5"}]}),
            1,
        ),
    ];
    for (formula, decimals) in cases {
        let found = money_target_findings(&formula);
        let [one] = found.as_slice() else {
            panic!("{formula}: {found:#?}");
        };
        assert_eq!(
            (one.code, one.pointer.as_str()),
            (code::MONEY_TARGET, formula_at("total").as_str()),
            "{formula}"
        );
        assert!(
            one.message
                .contains(&format!("always gives {decimals} decimals")),
            "{formula}: {}",
            one.message
        );
        assert_eq!(
            one.fix.as_deref(),
            Some("end it with round(\"currency\")"),
            "{formula}"
        );
    }
    // Digits added after the cut are not the currency's any more, whatever their number.
    let after = json!({"op": "add", "args": [
        {"op": "round", "args": [field("price")], "scale": "currency"}, {"value": "0.001"}]});
    assert_eq!(
        formula_findings(&[("total", after)]),
        vec![(code::MONEY_TARGET, formula_at("total"))]
    );
}

#[test]
fn a_money_field_not_stored_is_held_to_the_same_scale() {
    let two = json!({"op": "round", "args": [field("price")], "scale": 2});
    assert_eq!(
        errors_with(&[("total", two)], &["total"]),
        vec![(code::MONEY_TARGET, formula_at("total"))]
    );
}

#[test]
fn a_whole_number_into_money_passes() {
    // Every currency holds it, whatever its decimals.
    for formula in [
        json!({"op": "round", "args": [field("price")], "scale": 0}),
        json!({"op": "mul", "args": [field("quantity"), field("quantity")]}),
        json!({"op": "sub", "args": [field("id"), field("quantity")]}),
        json!({"op": "sum", "path": "lines", "of": field("count")}),
        json!({"value": "5"}),
    ] {
        assert_eq!(
            formula_findings(&[("total", formula.clone())]),
            vec![],
            "{formula}"
        );
    }
}

#[test]
fn a_fixed_number_of_decimals_into_a_decimal_still_passes() {
    // `taxed` is decimal(18,2): only the digits it does not keep are refused, as before.
    let round = |scale: u32| json!({"op": "round", "args": [field("rate")], "scale": scale});
    for scale in [0, 1, 2] {
        assert_eq!(formula_findings(&[("taxed", round(scale))]), vec![]);
    }
    assert_eq!(
        formula_findings(&[("taxed", round(3))]),
        vec![(code::FORMULA_SCALE, formula_at("taxed"))]
    );
}
