//! The privacy declarations (docs/decisions.md 7.11 part 1): one mistake in the fixture installation,
//! with `contacts:contact` a person model, gives exactly its findings (`ZN-E260`-`ZN-E269`, no
//! cascade), and the registry's person graph walks the edges, reaches the models and orders the deletes
//! as 7.11 part 3 says.

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::manifest::{Manifest, OnDelete, RetentionAction, Subject};
use zn_engine::physical::Catalog;
use zn_engine::registry::{Fate, Registry};

const CONTACTS: usize = 0;
const SALES: usize = 1;
const INVOICING: usize = 2;
/// `contacts:contact` in the contacts fixture, and the pointer of its fields.
const CONTACT: &str = "/models/1";

fn field(i: usize) -> String {
    format!("{CONTACT}/fields/{i}")
}

/// Fields of `contacts:contact` by name, as the fixture numbers them.
const NAME: usize = 0;
const EMAIL: usize = 1;
const IS_COMPANY: usize = 2;
const EMPLOYER: usize = 4;
const TAGS: usize = 6;
const CREDIT_LIMIT: usize = 7;
const BIRTHDAY: usize = 8;
const LAST_CONTACTED: usize = 9;
const NOTES: usize = 10;
const OWNER: usize = 11;
const API_TOKEN: usize = 13;
const SCORE: usize = 15;

fn set(m: &mut [Json], i: usize, ptr: &str, value: Json) {
    if let Some(slot) = m[i].pointer_mut(ptr) {
        *slot = value;
        return;
    }
    let (parent, key) = ptr
        .rsplit_once('/')
        .unwrap_or_else(|| panic!("{ptr} is not a pointer"));
    m[i].pointer_mut(parent)
        .and_then(Json::as_object_mut)
        .unwrap_or_else(|| panic!("fixture {i} has no object at {parent}"))
        .insert(key.to_owned(), value);
}

fn remove(m: &mut [Json], i: usize, ptr: &str) {
    let (parent, key) = ptr
        .rsplit_once('/')
        .unwrap_or_else(|| panic!("{ptr} is not a pointer"));
    m[i].pointer_mut(parent)
        .and_then(Json::as_object_mut)
        .unwrap_or_else(|| panic!("fixture {i} has no object at {parent}"))
        .remove(key);
}

/// Set flags on a field of `contacts:contact`.
fn flag(m: &mut [Json], i: usize, flags: &Json) {
    for (key, value) in flags.as_object().into_iter().flatten() {
        set(m, CONTACTS, &format!("{}/{key}", field(i)), value.clone());
    }
}

/// The fixture installation with `contacts:contact` a person model. Its `employer`, the inverse of its
/// own `employees`, retains (unanswered, it would follow its parent round a cycle: `ZN-E265`).
fn people() -> Vec<Json> {
    let mut m = all_json();
    set(&mut m, CONTACTS, &format!("{CONTACT}/person"), json!(true));
    flag(
        &mut m,
        EMPLOYER,
        &json!({"subject": {"retain": "Colleagues keep their own records"}}),
    );
    m
}

/// Email made sensitive with lookup, taken out of its index and out of search, so it may be compared.
fn sealed_email(m: &mut [Json]) {
    flag(m, EMAIL, &json!({"sensitive": true, "lookup": true}));
    remove(m, CONTACTS, &format!("{}/index", field(EMAIL)));
    set(
        m,
        CONTACTS,
        &format!("{CONTACT}/capabilities/search"),
        json!(["name"]),
    );
}

/// A check constraint `has_contact` on `contacts:contact` with `filter`, after its unique rule.
fn add_check(m: &mut [Json], filter: &Json) {
    m[CONTACTS]["models"][1]["constraints"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("no constraints"))
        .push(json!({"kind": "check", "name": "has_contact", "filter": filter, "message": "Reachable"}));
}

fn manifests(m: Vec<Json>) -> Vec<Manifest> {
    m.into_iter().map(manifest).collect()
}

/// Every finding but the advisory ones the fixture already has, as (code, module, pointer).
fn findings(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let mut found: Vec<_> = check(&manifests(m))
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS && f.code != code::CHECK_NOT_PLANNED)
        .map(|f| (f.code, f.module, f.pointer))
        .collect();
    found.sort();
    found
}

fn want(list: &[(&'static str, &str, &str)]) -> Vec<(&'static str, String, String)> {
    let mut out: Vec<_> = list
        .iter()
        .map(|(c, m, p)| (*c, (*m).to_owned(), (*p).to_owned()))
        .collect();
    out.sort();
    out
}

fn registry(m: Vec<Json>) -> Registry {
    Registry::load(&manifests(m), &Catalog::default())
        .unwrap_or_else(|e| panic!("the installation does not load: {e:#?}"))
}

#[test]
fn the_fixture_and_its_person_graph_are_clean() {
    assert_eq!(findings(all_json()), vec![]);
    assert_eq!(findings(people()), vec![]);
}

type Case = (
    &'static str,
    fn() -> Vec<Json>,
    &'static [(&'static str, &'static str, &'static str)],
);

#[rustfmt::skip]
const CASES: &[Case] = &[
    // ZN-E260: what cannot be sealed.
    ("a link", || { let mut m = all_json(); flag(&mut m, TAGS, &json!({"pii": true, "sensitive": true})); m },
     &[(code::SENSITIVE_FIELD, "contacts", "/models/1/fields/6/sensitive")]),
    ("a secret", || { let mut m = all_json(); flag(&mut m, API_TOKEN, &json!({"pii": true, "sensitive": true})); m },
     &[(code::SENSITIVE_FIELD, "contacts", "/models/1/fields/13/sensitive")]),
    ("a compute not stored", || { let mut m = all_json(); flag(&mut m, SCORE, &json!({"pii": true, "sensitive": true})); m },
     &[(code::SENSITIVE_FIELD, "contacts", "/models/1/fields/15/sensitive")]),
    ("not personal", || { let mut m = all_json(); flag(&mut m, CREDIT_LIMIT, &json!({"sensitive": true})); m },
     &[(code::SENSITIVE_FIELD, "contacts", "/models/1/fields/7/sensitive")]),
    // ZN-E261: lookup.
    ("lookup without sensitive", || { let mut m = all_json(); flag(&mut m, EMAIL, &json!({"lookup": true})); m },
     &[(code::LOOKUP_FIELD, "contacts", "/models/1/fields/1/lookup")]),
    ("lookup on a date", || { let mut m = all_json(); flag(&mut m, BIRTHDAY, &json!({"sensitive": true, "lookup": true})); m },
     &[(code::LOOKUP_FIELD, "contacts", "/models/1/fields/8/lookup")]),
    // ZN-E262 and ZN-E269: an indexed, searched field made sensitive.
    ("an index and search", || { let mut m = all_json(); flag(&mut m, EMAIL, &json!({"sensitive": true, "lookup": true})); m },
     &[(code::SEALED_PLACE, "contacts", "/models/1/fields/1/index"),
       (code::SEALED_PROJECTION, "contacts", "/models/1/capabilities/search/1")]),
    // ZN-E262: the order, the display field, a unique rule (and search, ZN-E269).
    ("order, display and unique", || { let mut m = all_json(); flag(&mut m, NAME, &json!({"sensitive": true})); m },
     &[(code::SEALED_PLACE, "contacts", "/models/1/order/0/field"),
       (code::SEALED_PLACE, "contacts", "/models/1/display"),
       (code::SEALED_PLACE, "contacts", "/models/1/constraints/0/fields/0"),
       (code::SEALED_PROJECTION, "contacts", "/models/1/capabilities/search/0")]),
    // ZN-E262: record rules compare a field without lookup, here and through a path from another module.
    ("record rules", || { let mut m = all_json(); flag(&mut m, OWNER, &json!({"pii": true, "sensitive": true})); m },
     &[(code::SEALED_PLACE, "contacts", "/rules/1/filter/1"),
       (code::SEALED_PLACE, "sales", "/rules/0/filter/1")]),
    ("an inequality on a lookup field", || { let mut m = all_json(); sealed_email(&mut m); set(&mut m, CONTACTS, "/rules/1/filter", json!(["email", "!=", "a"])); m },
     &[(code::SEALED_PLACE, "contacts", "/rules/1/filter/1")]),
    ("an action's when, even a null test", || { let mut m = all_json(); sealed_email(&mut m); set(&mut m, SALES, "/models/1/actions/0/when", json!(["customer.email", "=", null])); m },
     &[(code::SEALED_PLACE, "sales", "/models/1/actions/0/when/1")]),
    ("a check constraint beyond a null test", || {
        let mut m = all_json(); sealed_email(&mut m);
        m[CONTACTS]["models"][1]["constraints"].as_array_mut().unwrap_or_else(|| panic!("no constraints")).push(json!({"kind": "check", "name": "has_email", "filter": {"or": [["email", "!=", null], ["email", "=", "x"]]}, "message": "Has an email"}));
        m
     },
     &[(code::SEALED_PLACE, "contacts", "/models/1/constraints/1/filter/or/1/1")]),
    ("immutable_when and a schedule filter", || {
        let mut m = all_json();
        set(&mut m, SALES, "/models/1/fields/2/pii", json!(true));
        set(&mut m, SALES, "/models/1/fields/2/sensitive", json!(true));
        m[SALES]["schedules"] = json!([{"name": "nightly", "label": "Nightly", "help": "Looks at draft orders every night",
            "cron": "0 2 * * *", "function": "confirmOrders", "run_as": "sales:manager",
            "model": "sales:order", "filter": {"not": ["state", "=", "draft"]}, "reads": ["state"]}]);
        m
     },
     &[(code::SEALED_PLACE, "sales", "/models/1/capabilities/immutable_when/1"),
       (code::SEALED_PLACE, "sales", "/schedules/0/filter/not/1")]),
    // ZN-E263.
    ("a stored compute reading a sealed value", || { let mut m = all_json(); set(&mut m, SALES, "/models/2/fields/4/pii", json!(true)); set(&mut m, SALES, "/models/2/fields/4/sensitive", json!(true)); m },
     &[(code::SEALED_COMPUTE, "sales", "/models/1/fields/5/compute/depends/0")]),
    // ZN-E264.
    // ZN-E264, and its source order points at the order the erasure reaches through the order's customer.
    ("an unanswered ref to a person", || { let mut m = people(); set(&mut m, INVOICING, "/models/0/fields/0/pii", json!(true)); m },
     &[(code::SUBJECT, "invoicing", "/models/0/fields/1/subject"),
       (code::SUBJECT, "sales_invoicing", "/extensions/1/fields/0/subject")]),
    // ZN-E264 on a ref into a reached model, declared by a third module.
    ("an unanswered ref into a reached model", || {
        let mut m = people(); set(&mut m, INVOICING, "/models/0/fields/0/pii", json!(true));
        set(&mut m, INVOICING, "/models/0/fields/1/subject", json!({"retain": "Invoices are kept for the bookkeeping period"}));
        m
     },
     &[(code::SUBJECT, "sales_invoicing", "/extensions/1/fields/0/subject")]),
    // ZN-E264: a cascade ref cannot keep or anonymise what the database deletes with its target.
    ("retain on a cascade ref", || { let mut m = all_json(); set(&mut m, SALES, "/models/2/fields/0/subject", json!({"retain": "Kept"})); m },
     &[(code::SUBJECT, "sales", "/models/2/fields/0/subject")]),
    ("anonymise on a cascade ref", || { let mut m = all_json(); set(&mut m, SALES, "/models/2/fields/0/subject", json!("anonymise")); m },
     &[(code::SUBJECT, "sales", "/models/2/fields/0/subject")]),
    ("subject on a field that is no ref", || { let mut m = all_json(); flag(&mut m, NAME, &json!({"subject": "delete"})); m },
     &[(code::SUBJECT, "contacts", "/models/1/fields/0/subject")]),
    ("retain without a reason", || { let mut m = people(); flag(&mut m, EMPLOYER, &json!({"subject": {"retain": " "}})); m },
     &[(code::SUBJECT, "contacts", "/models/1/fields/4/subject/retain")]),
    // ZN-E265: a delete edge, an unanswered children inverse, and a cascade ref, back to their own model.
    ("a delete cycle", || { let mut m = people(); flag(&mut m, EMPLOYER, &json!({"subject": "delete"})); m },
     &[(code::DELETE_CYCLE, "contacts", "/models/1/fields/4/subject")]),
    ("a follow cycle", || { let mut m = people(); remove(&mut m, CONTACTS, &format!("{}/subject", field(EMPLOYER))); m },
     &[(code::DELETE_CYCLE, "contacts", "/models/1/fields/4")]),
    // A cascade ref cannot retain (E264); a cycle of cascades alone is the database's, no E265.
    ("retain on a cascade back to its own model", || { let mut m = people(); set(&mut m, CONTACTS, &format!("{}/type/on_delete", field(EMPLOYER)), json!("cascade")); m },
     &[(code::SUBJECT, "contacts", "/models/1/fields/4/subject")]),
    // ZN-E266: what an anonymisation writes.
    ("a required personal date on a model reached from the person", || {
        let mut m = people(); set(&mut m, SALES, "/models/1/fields/3/pii", json!(true)); set(&mut m, SALES, "/models/1/fields/3/required", json!(true));
        m
     },
     &[(code::ERASE_VALUE, "sales", "/models/1/fields/3/erase")]),
    // ZN-E266: a check constraint the erase values break: email is optional, so it becomes null.
    ("a check the erase values break", || { let mut m = people(); add_check(&mut m, &json!({"or": [["email", "!=", null], ["is_company", "=", true]]})); m },
     &[(code::ERASE_VALUE, "contacts", "/models/1/constraints/1/filter")]),
    // Only the conjunct that names a personal field is weighed, at its own pointer.
    ("one conjunct of a check the erase values break", || { let mut m = people(); add_check(&mut m, &json!({"and": [["owner", ">", 0], ["birthday", ">=", "1900-01-01"]]})); m },
     &[(code::ERASE_VALUE, "contacts", "/models/1/constraints/1/filter/and/1")]),
    ("a required personal date an erasure reaches", || { let mut m = people(); flag(&mut m, BIRTHDAY, &json!({"required": true})); m },
     &[(code::ERASE_VALUE, "contacts", "/models/1/fields/8/erase")]),
    ("a required personal date a retention anonymises", || {
        let mut m = all_json(); flag(&mut m, BIRTHDAY, &json!({"required": true}));
        set(&mut m, CONTACTS, &format!("{CONTACT}/retention"), json!({"field": "last_contacted", "after": 30, "action": "anonymise"}));
        m
     },
     &[(code::ERASE_VALUE, "contacts", "/models/1/fields/8/erase")]),
    // ZN-E266: an instant written another way, and a letter past ASCII in another case, are not sure to differ or to match.
    ("a check on an instant another offset writes", || {
        let mut m = people(); flag(&mut m, LAST_CONTACTED, &json!({"pii": true, "erase": "2000-01-01T00:00:00Z"}));
        add_check(&mut m, &json!(["last_contacted", "!=", "2000-01-01T01:00:00+01:00"])); m
     },
     &[(code::ERASE_VALUE, "contacts", "/models/1/constraints/1/filter")]),
    ("a check on text past ASCII, ignoring case", || {
        let mut m = people(); flag(&mut m, NOTES, &json!({"pii": true, "erase": "\u{c9}tat"}));
        add_check(&mut m, &json!(["notes", "icontains", "\u{e9}tat"])); m
     },
     &[(code::ERASE_VALUE, "contacts", "/models/1/constraints/1/filter")]),
    ("erase on a field that is not personal", || { let mut m = all_json(); flag(&mut m, IS_COMPANY, &json!({"erase": false})); m },
     &[(code::ERASE_VALUE, "contacts", "/models/1/fields/2/erase")]),
    ("erase on a link", || { let mut m = all_json(); flag(&mut m, EMPLOYER, &json!({"pii": true, "erase": 1})); m },
     &[(code::ERASE_VALUE, "contacts", "/models/1/fields/4/erase")]),
    ("erase on a compute", || { let mut m = all_json(); flag(&mut m, SCORE, &json!({"pii": true, "erase": 0})); m },
     &[(code::ERASE_VALUE, "contacts", "/models/1/fields/15/erase")]),
    ("erase of the wrong kind", || { let mut m = all_json(); flag(&mut m, BIRTHDAY, &json!({"erase": 5})); m },
     &[(code::ERASE_VALUE, "contacts", "/models/1/fields/8/erase")]),
    ("erase on a unique field", || { let mut m = all_json(); flag(&mut m, NAME, &json!({"erase": "erased"})); m },
     &[(code::ERASE_VALUE, "contacts", "/models/1/fields/0/erase")]),
    // ZN-E267.
    ("retention from a string", || { let mut m = all_json(); set(&mut m, CONTACTS, &format!("{CONTACT}/retention"), json!({"field": "name", "after": 30, "action": "delete"})); m },
     &[(code::RETENTION, "contacts", "/models/1/retention/field")]),
    ("retention from no field", || { let mut m = all_json(); set(&mut m, CONTACTS, &format!("{CONTACT}/retention"), json!({"field": "nope", "after": 30, "action": "delete"})); m },
     &[(code::RETENTION, "contacts", "/models/1/retention/field")]),
    ("retention from a sealed date", || {
        let mut m = all_json(); flag(&mut m, BIRTHDAY, &json!({"sensitive": true}));
        set(&mut m, CONTACTS, &format!("{CONTACT}/retention"), json!({"field": "birthday", "after": 30, "action": "delete"}));
        m
     },
     &[(code::RETENTION, "contacts", "/models/1/retention/field")]),
    ("retention from a date not stored", || {
        let mut m = all_json(); flag(&mut m, LAST_CONTACTED, &json!({"compute": {"function": "computeScore", "depends": ["tags"]}}));
        set(&mut m, CONTACTS, &format!("{CONTACT}/retention"), json!({"field": "last_contacted", "after": 30, "action": "delete"}));
        m
     },
     &[(code::RETENTION, "contacts", "/models/1/retention/field")]),
    ("a period of 0 days and a minimum of 0", || { let mut m = all_json(); set(&mut m, CONTACTS, &format!("{CONTACT}/retention"), json!({"field": "last_contacted", "after": 0, "action": "delete", "min": 0})); m },
     &[(code::RETENTION, "contacts", "/models/1/retention/after"),
       (code::RETENTION, "contacts", "/models/1/retention/min")]),
    ("a period and a minimum past the longest", || { let mut m = all_json(); set(&mut m, CONTACTS, &format!("{CONTACT}/retention"), json!({"field": "last_contacted", "after": 1_000_001, "action": "delete", "min": 1_000_001})); m },
     &[(code::RETENTION, "contacts", "/models/1/retention/after"),
       (code::RETENTION, "contacts", "/models/1/retention/min")]),
    ("a minimum above the period", || { let mut m = all_json(); set(&mut m, CONTACTS, &format!("{CONTACT}/retention"), json!({"field": "last_contacted", "after": 30, "action": "delete", "min": 31})); m },
     &[(code::RETENTION, "contacts", "/models/1/retention/min")]),
    // ZN-E268.
    ("embed of a personal field without ai", || { let mut m = all_json(); remove(&mut m, CONTACTS, &format!("{}/ai", field(NOTES))); m },
     &[(code::AI_FIELD, "contacts", "/models/1/capabilities/embed/0"),
       (code::AI_FIELD, "contacts", "/models/1/capabilities/embed/1")]),
    ("ai on a field that is not personal", || { let mut m = all_json(); flag(&mut m, IS_COMPANY, &json!({"ai": true})); m },
     &[(code::AI_FIELD, "contacts", "/models/1/fields/2/ai")]),
    ("ai on a sealed field", || { let mut m = all_json(); flag(&mut m, BIRTHDAY, &json!({"sensitive": true, "ai": true})); m },
     &[(code::AI_FIELD, "contacts", "/models/1/fields/8/ai")]),
    ("ai on a secret", || { let mut m = all_json(); flag(&mut m, API_TOKEN, &json!({"pii": true, "ai": true})); m },
     &[(code::AI_FIELD, "contacts", "/models/1/fields/13/ai")]),
    // ZN-E269: embed, here and through a path.
    ("embed of a sealed field", || { let mut m = all_json(); flag(&mut m, NOTES, &json!({"sensitive": true})); remove(&mut m, CONTACTS, &format!("{}/ai", field(NOTES))); m },
     &[(code::SEALED_PROJECTION, "contacts", "/models/1/capabilities/embed/0"),
       (code::SEALED_PROJECTION, "contacts", "/models/1/capabilities/embed/1")]),
];

#[test]
fn each_mistake_gives_exactly_its_findings() {
    let mut wrong = Vec::new();
    for (name, mutate, expected) in CASES {
        let found = findings(mutate());
        if found != want(expected) {
            wrong.push(format!("{name}: {found:#?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What 7.11 allows passes: equality, `in` and null tests on a lookup field, null tests on any other
/// sensitive field, a unique rule through a lookup hash, a sensitive stored compute, erase values that
/// fit, and an unanswered children inverse from a model with personal fields (it follows its parent).
#[test]
fn what_the_rules_allow_passes() {
    let mut m = people();
    sealed_email(&mut m);
    flag(
        &mut m,
        BIRTHDAY,
        &json!({"sensitive": true, "erase": "1900-01-01"}),
    );
    flag(&mut m, NAME, &json!({"ai": true}));
    set(
        &mut m,
        CONTACTS,
        "/rules/1/filter",
        json!({"and": [["owner", "=", {"$ctx": "user"}], ["email", "in", ["a@b.c"]], ["email", "=", "x"],
                       ["email", "!=", null], ["birthday", "=", null]]}),
    );
    set(
        &mut m,
        CONTACTS,
        &format!("{CONTACT}/constraints/0/fields"),
        json!(["email"]),
    );
    // The order total is stored: sensitive like the subtotal it reads.
    for (model, f) in [(2, 4), (1, 5)] {
        let at = format!("/models/{model}/fields/{f}");
        set(&mut m, SALES, &format!("{at}/pii"), json!(true));
        set(&mut m, SALES, &format!("{at}/sensitive"), json!(true));
    }
    // A personal field on the order: its customer, the inverse of the contact's `orders`, follows.
    set(&mut m, SALES, "/models/1/fields/0/pii", json!(true));
    // The longest period there is, and a check the erase values satisfy: the birthday's erase value is
    // not null, and the owner conjunct names no personal field.
    set(
        &mut m,
        CONTACTS,
        &format!("{CONTACT}/retention"),
        json!({"field": "last_contacted", "after": 1_000_000, "action": "anonymise", "min": 30}),
    );
    add_check(
        &mut m,
        &json!({"and": [["birthday", "!=", null], ["owner", ">", 0]]}),
    );
    assert_eq!(findings(m.clone()), vec![]);
    let reg = registry(m);
    let contact = reg
        .model("contacts:contact")
        .unwrap_or_else(|| panic!("no contact"));
    let email = contact.field("email").unwrap_or_else(|| panic!("no email"));
    assert!(email.pii && email.sensitive && email.lookup && !email.ai);
    let birthday = contact
        .field("birthday")
        .unwrap_or_else(|| panic!("no birthday"));
    assert_eq!(birthday.erase, Some(json!("1900-01-01")));
    assert!(contact.field("name").is_some_and(|f| f.ai));
    assert!(contact.person);
    let retention = contact
        .retention
        .as_ref()
        .unwrap_or_else(|| panic!("no retention"));
    assert_eq!(
        (retention.action, retention.after, retention.least()),
        (RetentionAction::Anonymise, 1_000_000, 30)
    );
    assert_eq!(
        contact.field("employer").and_then(|f| f.subject.clone()),
        Some(Subject::Retain(
            "Colleagues keep their own records".to_owned()
        ))
    );
}

/// The formula fixture: a formula reading a sealed value is refused, and so is storing it in plain.
#[test]
fn a_formula_never_reads_a_sealed_value() {
    let mut calc: Json = common::json(include_str!("fixtures/formulas.json"));
    let price = calc
        .pointer_mut("/models/0/fields/1")
        .and_then(Json::as_object_mut)
        .unwrap_or_else(|| panic!("no price"));
    price.insert("pii".to_owned(), json!(true));
    price.insert("sensitive".to_owned(), json!(true));
    let found: Vec<_> = check(&[manifest(calc)])
        .into_iter()
        .filter(|f| f.code == code::SEALED_PLACE || f.code == code::SEALED_COMPUTE)
        .map(|f| (f.code, f.pointer))
        .collect();
    assert!(
        found.contains(&(
            code::SEALED_PLACE,
            "/models/0/fields/9/compute/formula".to_owned()
        )),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .all(|(_, p)| p.starts_with("/models/0/fields/")),
        "{found:?}"
    );
}

#[test]
fn the_person_graph_walks_reaches_and_orders_the_deletes() {
    let reg = registry(people());
    let id = |name: &str| {
        reg.model(name)
            .map_or_else(|| panic!("no {name}"), zn_engine::registry::Model::handle)
    };
    let (contact, order, line, invoice) = (
        id("contacts:contact"),
        id("sales:order"),
        id("sales:order_line"),
        id("invoicing:invoice"),
    );
    assert_eq!(reg.erasures().len(), 1);
    let erasure = reg
        .erasure(contact)
        .unwrap_or_else(|| panic!("no erasure of contacts"));
    assert!(reg.erasure(order).is_none());
    let edges: Vec<_> = erasure
        .edges
        .iter()
        .map(|e| (e.from, e.field.as_str(), e.to, e.fate.clone()))
        .collect();
    assert_eq!(
        edges,
        vec![
            (
                contact,
                "employer",
                contact,
                Fate::Retain(Some("Colleagues keep their own records".to_owned()))
            ),
            (invoice, "customer", contact, Fate::Retain(None)),
            (order, "customer", contact, Fate::Follow),
            (invoice, "source_order", order, Fate::Retain(None)),
            (line, "order", order, Fate::Follow),
        ]
    );
    assert_eq!(erasure.reached, vec![contact, order, line]);
    assert_eq!(erasure.delete_order, vec![line, order, contact]);
    for model in [contact, order, line] {
        assert!(reg.anonymisable(model));
    }
    assert!(!reg.anonymisable(invoice));
    assert!(erasure.edges.iter().any(|e| e.deletes() && e.reaches()));

    // Answered, the order is anonymised, never deleted: it leaves the delete order's dependencies.
    let mut m = people();
    set(
        &mut m,
        SALES,
        "/models/1/fields/1/subject",
        json!("anonymise"),
    );
    let reg = registry(m);
    let erasure = reg.erasure(contact).unwrap_or_else(|| panic!("no erasure"));
    assert!(
        erasure
            .edges
            .iter()
            .any(|e| e.field == "customer" && e.fate == Fate::Anonymise)
    );
    assert_eq!(erasure.delete_order, vec![line, order, contact]);
    let customer = erasure
        .edges
        .iter()
        .find(|e| e.fate == Fate::Anonymise)
        .unwrap_or_else(|| panic!("no anonymise edge"));
    assert!(customer.reaches() && !customer.deletes());

    // A delete edge from the invoice reaches it too, and its delete runs before the contact's.
    let mut m = people();
    set(
        &mut m,
        INVOICING,
        "/models/0/fields/1/subject",
        json!("delete"),
    );
    let reg = registry(m);
    let erasure = reg.erasure(contact).unwrap_or_else(|| panic!("no erasure"));
    assert_eq!(erasure.reached, vec![contact, invoice, order, line]);
    assert_eq!(erasure.delete_order, vec![line, invoice, order, contact]);
}

#[test]
fn without_a_person_model_there_is_no_erasure() {
    let mut m = all_json();
    set(
        &mut m,
        INVOICING,
        "/models/0/retention",
        json!({"field": "number", "after": 1, "action": "delete"}),
    );
    // A retention policy on the wrong field is refused even with no person model.
    assert_eq!(
        findings(m),
        want(&[(code::RETENTION, "invoicing", "/models/0/retention/field")])
    );
    let reg = registry(all_json());
    assert_eq!(reg.erasures(), []);
    assert!(reg.models().iter().all(|m| !reg.anonymisable(m.handle())));
}

/// The message of the one finding `m` gives with `code`.
fn message(m: Vec<Json>, code: &str) -> String {
    let found: Vec<_> = check(&manifests(m))
        .into_iter()
        .filter(|f| f.code == code)
        .collect();
    assert_eq!(found.len(), 1, "{found:#?}");
    found
        .into_iter()
        .next()
        .map_or_else(String::new, |f| f.message)
}

/// `ZN-E264`, `ZN-E265` and `ZN-E266` name the edge that caused them, often another module's field.
#[test]
fn findings_name_the_edge_that_caused_them() {
    let mut m = people();
    set(&mut m, INVOICING, "/models/0/fields/0/pii", json!(true));
    set(
        &mut m,
        INVOICING,
        "/models/0/fields/1/subject",
        json!({"retain": "Kept"}),
    );
    let text = message(m, code::SUBJECT);
    assert!(
        text.contains(r#""sales:order", which an erasure of "contacts:contact" reaches through sales:order.customer (sales /models/1/fields/1)"#),
        "{text}"
    );
    let mut m = people();
    set(&mut m, SALES, "/models/1/fields/3/pii", json!(true));
    set(&mut m, SALES, "/models/1/fields/3/required", json!(true));
    let text = message(m, code::ERASE_VALUE);
    assert!(
        text.contains(r#"an erasure of "contacts:contact" reaches it through sales:order.customer (sales /models/1/fields/1)"#),
        "{text}"
    );
    let mut m = people();
    add_check(&mut m, &json!(["email", "!=", null]));
    let text = message(m, code::ERASE_VALUE);
    assert!(
        text.contains("does not hold for the values an anonymisation writes (email = null)")
            && text.contains("an erasure starts at it"),
        "{text}"
    );
    let mut m = people();
    flag(&mut m, EMPLOYER, &json!({"subject": "delete"}));
    let text = message(m, code::DELETE_CYCLE);
    assert!(
        text.contains(
            "contacts:contact.employer (contacts /models/1/fields/4) -> contacts:contact"
        ),
        "{text}"
    );
}

/// A cascade ref follows its target unless it answers `delete`; a `set_null` ref keeps its answer
/// and records what the database does.
#[test]
fn a_cascade_ref_follows_its_target() {
    let mut m = people();
    set(
        &mut m,
        3,
        "/extensions/1/fields/0/type/on_delete",
        json!("cascade"),
    );
    let reg = registry(m.clone());
    let id = |reg: &Registry, name: &str| {
        reg.model(name)
            .map_or_else(|| panic!("no {name}"), zn_engine::registry::Model::handle)
    };
    let (contact, order, line, invoice) = (
        id(&reg, "contacts:contact"),
        id(&reg, "sales:order"),
        id(&reg, "sales:order_line"),
        id(&reg, "invoicing:invoice"),
    );
    let erasure = reg.erasure(contact).unwrap_or_else(|| panic!("no erasure"));
    let source = erasure
        .edges
        .iter()
        .find(|e| e.field == "source_order")
        .unwrap_or_else(|| panic!("no source order edge"));
    assert_eq!(
        (&source.fate, source.on_delete),
        (&Fate::Follow, OnDelete::Cascade)
    );
    assert_eq!(erasure.reached, vec![contact, order, invoice, line]);
    assert_eq!(erasure.delete_order, vec![invoice, line, order, contact]);
    assert_eq!(
        reg.reached_by(invoice)
            .and_then(|(_, e)| e)
            .map(|e| e.field.as_str()),
        Some("source_order")
    );
    // Answered `delete`, it deletes.
    set(&mut m, 3, "/extensions/1/fields/0/subject", json!("delete"));
    let reg = registry(m);
    let erasure = reg.erasure(contact).unwrap_or_else(|| panic!("no erasure"));
    assert!(
        erasure
            .edges
            .iter()
            .any(|e| e.field == "source_order" && e.fate == Fate::Delete)
    );
    // The fixture's set_null ref, unanswered from a model with no personal field, is kept.
    let reg = registry(people());
    let erasure = reg.erasure(contact).unwrap_or_else(|| panic!("no erasure"));
    assert!(erasure.edges.iter().any(|e| e.field == "source_order"
        && e.fate == Fate::Retain(None)
        && e.on_delete == OnDelete::SetNull));
}

/// A model reached by two paths is one model of the plan, with both edges; a record reached through
/// both is anonymised, since anonymise prevails over delete (and retain over both).
#[test]
fn a_model_reached_by_two_paths() {
    let mut m = people();
    set(
        &mut m,
        INVOICING,
        "/models/0/fields/1/subject",
        json!("delete"),
    );
    set(
        &mut m,
        3,
        "/extensions/1/fields/0/subject",
        json!("anonymise"),
    );
    let reg = registry(m);
    let contact = reg
        .model("contacts:contact")
        .map_or_else(|| panic!("no contact"), zn_engine::registry::Model::handle);
    let invoice = reg
        .model("invoicing:invoice")
        .map_or_else(|| panic!("no invoice"), zn_engine::registry::Model::handle);
    let erasure = reg.erasure(contact).unwrap_or_else(|| panic!("no erasure"));
    assert_eq!(erasure.reached.iter().filter(|&&m| m == invoice).count(), 1);
    let fates: Vec<&Fate> = erasure
        .edges
        .iter()
        .filter(|e| e.from == invoice)
        .map(|e| &e.fate)
        .collect();
    assert_eq!(fates, [&Fate::Delete, &Fate::Anonymise]);
    assert_eq!(Fate::prevailing(fates), Some(&Fate::Anonymise));
    assert_eq!(
        erasure.reached_through(invoice).map(|e| e.field.as_str()),
        Some("customer")
    );
}

/// The analytics projection never holds a sensitive or a secret field, and nothing without
/// `analytics` (decisions 7.11 part 1).
#[test]
fn the_analytics_projection_leaves_out_sealed_and_secret_fields() {
    let mut m = all_json();
    sealed_email(&mut m);
    let reg = registry(m.clone());
    let contact = reg
        .model("contacts:contact")
        .unwrap_or_else(|| panic!("no contact"));
    assert_eq!(contact.analytics_fields().count(), 0);
    set(
        &mut m,
        CONTACTS,
        &format!("{CONTACT}/capabilities/analytics"),
        json!(true),
    );
    let reg = registry(m);
    let contact = reg
        .model("contacts:contact")
        .unwrap_or_else(|| panic!("no contact"));
    let names: Vec<&str> = contact
        .analytics_fields()
        .map(|f| f.name.as_str())
        .collect();
    assert!(
        names.contains(&"name") && names.contains(&"birthday"),
        "{names:?}"
    );
    assert!(
        !names.contains(&"email") && !names.contains(&"api_token"),
        "{names:?}"
    );
    assert_eq!(names.len(), contact.fields().len() - 2);
}

/// Erase values a check surely holds for, each a comparison the erasure check decides itself: a whole
/// number against its decimal text, one instant written the same way, ASCII text in another case.
#[test]
fn checks_the_erase_values_surely_hold_for_are_clean() {
    for (at, erase, filter) in [
        (OWNER, json!(7), json!(["owner", "=", "7"])),
        (OWNER, json!(7), json!(["owner", ">", "-1"])),
        (
            LAST_CONTACTED,
            json!("2000-01-01T00:00:00Z"),
            json!(["last_contacted", "in", ["2000-01-01T00:00:00Z"]]),
        ),
        (
            NOTES,
            json!("Erased"),
            json!(["notes", "icontains", "ERASED"]),
        ),
    ] {
        let mut m = people();
        flag(&mut m, at, &json!({"pii": true, "erase": erase}));
        add_check(&mut m, &filter);
        assert_eq!(findings(m), vec![], "{filter}");
    }
}
