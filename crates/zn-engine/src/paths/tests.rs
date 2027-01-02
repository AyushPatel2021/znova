//! Every declaration [`needs`] reads, every cover it gives, and what it leaves out.

use serde_json::{Value as Json, json};

use super::*;

fn field(name: &str, id: u32, kind: &Json) -> Json {
    json!({"name": name, "stable_id": id, "label": "L", "help": "H", "type": kind, "pii": false})
}

/// The two modules below, parsed.
fn manifests() -> Vec<Manifest> {
    [contacts(), demo()]
        .into_iter()
        .map(|j| serde_json::from_value(j).unwrap_or_else(|e| panic!("{e}")))
        .collect()
}

/// `contacts:contact` with one field of every kind, and `contacts:tag`.
fn contacts() -> Json {
    json!({
        "format": 1,
        "module": {"name": "contacts", "version": "0.1.0", "framework": "^0.1", "label": "C",
                   "summary": "S"},
        "models": [
            {"id": "contacts:contact", "stable_id": 1, "label": "Contact", "help": "H",
             "order": [{"field": "name"}],
             "constraints": [
                 {"kind": "unique", "name": "pair", "fields": ["code", "name"], "message": "M"}
             ],
             "fields": [
                 field("name", 1, &json!({"kind": "string", "max": 600})),
                 field("code", 2, &json!({"kind": "string", "max": 601})),
                 field("note", 3, &json!({"kind": "string"})),
                 field("body", 4, &json!({"kind": "text"})),
                 field("page", 5, &json!({"kind": "rich_text"})),
                 field("email", 6, &json!({"kind": "email"})),
                 field("phone", 7, &json!({"kind": "phone"})),
                 field("site", 8, &json!({"kind": "url"})),
                 field("data", 9, &json!({"kind": "json"})),
                 field("photo", 10, &json!({"kind": "file"})),
                 field("active", 11, &json!({"kind": "bool"})),
                 field("rank", 12, &json!({"kind": "int"})),
                 field("rate", 13, &json!({"kind": "decimal", "precision": 9, "scale": 2})),
                 field("cost", 14, &json!({"kind": "money", "currency": "parent"})),
                 field("born", 15, &json!({"kind": "date"})),
                 field("seen", 16, &json!({"kind": "datetime"})),
                 field("level", 17, &json!({"kind": "enum", "values": [{"key": "a", "label": "A"}]})),
                 field("parent", 18, &json!({"kind": "ref", "target": "contacts:contact"})),
                 field("tags", 19, &json!({"kind": "ref_many", "target": "contacts:tag"})),
                 field("children", 20, &json!({"kind": "children", "target": "contacts:contact",
                                                "inverse": "parent"})),
                 {"name": "key", "stable_id": 21, "label": "L", "help": "H",
                  "type": {"kind": "string", "max": 40}, "pii": false, "secret": true},
                 {"name": "login", "stable_id": 22, "label": "L", "help": "H",
                  "type": {"kind": "email"}, "pii": false, "index": true},
                 {"name": "score", "stable_id": 23, "label": "L", "help": "H",
                  "type": {"kind": "int"}, "compute": {"function": "score", "depends": ["rank"]}},
                 {"name": "total", "stable_id": 24, "label": "L", "help": "H",
                  "type": {"kind": "int"},
                  "compute": {"function": "total", "depends": ["rank"], "store": true}}
             ]},
            {"id": "contacts:tag", "stable_id": 2, "label": "Tag", "help": "H",
             "order": [{"field": "parent.name"}],
             "fields": [field("label", 1, &json!({"kind": "string", "max": 50}))]}
        ]
    })
}

/// `demo`: extends the contact, orders `demo:item`, declares rules, schedules and the principal.
fn demo() -> Json {
    json!({
        "format": 1,
        "module": {"name": "demo", "version": "0.1.0", "framework": "^0.1", "label": "D",
                   "summary": "S", "depends": ["contacts"]},
        "models": [
            {"id": "demo:item", "stable_id": 1, "label": "Item", "help": "H",
             "order": [{"field": "created_at", "desc": true}],
             "fields": [
                 field("contact", 1, &json!({"kind": "ref", "target": "contacts:contact"})),
                 field("state", 2, &json!({"kind": "enum", "values": [{"key": "a", "label": "A"}]}))
             ]},
            {"id": "demo:empty", "stable_id": 2, "label": "Empty", "help": "H",
             "order": [{"field": "id"}], "fields": []}
        ],
        "extensions": [
            {"target": "contacts:contact",
             "fields": [field("region", 1, &json!({"kind": "string", "max": 20})),
                        field("item", 2, &json!({"kind": "ref", "target": "demo:item"}))]},
            {"target": "contacts:gone", "fields": [field("x", 1, &json!({"kind": "int"}))]}
        ],
        "rules": [
            {"name": "mine", "model": "demo:item", "ops": {"read": true},
             "filter": {"and": [
                 ["contact.region", "=", "north"],
                 ["contact.tags.label", "in", ["a"]],
                 ["contact.children.rank", ">", 1],
                 ["state", "!=", "a"],
                 ["state", "not_in", ["a"]],
                 {"not": ["contact.born", "=", null]},
                 ["contact.email", "icontains", "x"],
                 ["contact.missing", "=", 1],
                 ["state.deeper", "=", 1],
                 ["contact.score", "=", 1],
                 ["contact.total", "=", 1],
                 {"or": [["updated_by", "=", {"$ctx": "user"}], ["contact", "=", null]]},
                 ["nowhere", "<", 1]
             ]}},
            {"name": "lost", "model": "demo:none", "ops": {"read": true},
             "filter": ["id", "=", 1]}
        ],
        "schedules": [
            {"name": "sweep", "label": "L", "help": "H", "cron": "0 * * * *", "function": "f",
             "run_as": "demo:user", "model": "demo:item",
             "filter": {"and": [["contact.seen", "<=", {"$date": "today"}],
                                ["contact.region", "=", "south"]]}},
            {"name": "tick", "label": "L", "help": "H", "cron": "0 * * * *", "function": "g",
             "run_as": "demo:user", "model": "demo:item"}
        ],
        "principal": {"model": "contacts:contact", "login": "login", "active": "active",
                      "roles": "tags.label", "company": "parent", "companies": "tags"}
    })
}

fn key(module: &str, id: u32) -> ModelKey {
    ModelKey {
        module: module.into(),
        stable_id: id,
    }
}

fn contact_field(declared_by: &str, id: u32) -> Leaf {
    Leaf::Field(FieldKey {
        model: key("contacts", 1),
        declared_by: declared_by.into(),
        stable_id: id,
    })
}

/// `(pointer, cover)` of every need of `module`.
fn by_pointer(module: &str) -> Vec<(String, Cover)> {
    needs(&manifests())
        .into_iter()
        .filter(|n| n.module == module)
        .map(|n| (n.pointer, n.cover))
        .collect()
}

fn cover_of(module: &str, pointer: &str) -> Option<Cover> {
    by_pointer(module)
        .into_iter()
        .find(|(p, _)| p == pointer)
        .map(|(_, c)| c)
}

#[test]
fn the_text_names_the_bound() {
    assert_eq!(INDEXED_STRING_MAX, 600);
}

#[test]
fn rule_conditions_end_on_the_model_they_reach() {
    let all = needs(&manifests());
    let region = all
        .iter()
        .find(|n| n.pointer == "/rules/0/filter/and/0/0")
        .unwrap_or_else(|| panic!("region need"));
    assert_eq!(region.module, "demo");
    assert_eq!(region.used, Use::Rule("mine".into()));
    assert_eq!(region.model, key("contacts", 1));
    assert_eq!(region.model_id, "contacts:contact");
    assert_eq!(region.path, "contact.region");
    assert_eq!(
        region.leaf,
        contact_field("demo", 1),
        "the extension's own key"
    );
    assert_eq!(region.cover, Cover::Derived);
    let label = all
        .iter()
        .find(|n| n.pointer == "/rules/0/filter/and/1/0")
        .unwrap_or_else(|| panic!("label need"));
    assert_eq!(label.model_id, "contacts:tag", "through ref_many");
    assert_eq!(label.cover, Cover::Derived);
    let rank = all
        .iter()
        .find(|n| n.pointer == "/rules/0/filter/and/2/0")
        .unwrap_or_else(|| panic!("rank need"));
    assert_eq!(rank.model_id, "contacts:contact", "through children");
    assert_eq!(rank.leaf, contact_field("contacts", 12));
}

#[test]
fn negations_unresolved_paths_and_unstored_computes_need_nothing() {
    let pointers: Vec<String> = by_pointer("demo").into_iter().map(|(p, _)| p).collect();
    for absent in [
        "/rules/0/filter/and/3/0",     // !=
        "/rules/0/filter/and/4/0",     // not_in
        "/rules/0/filter/and/5/not/0", // under a not
        "/rules/0/filter/and/7/0",     // unknown field
        "/rules/0/filter/and/8/0",     // past a field that is no relation
        "/rules/0/filter/and/9/0",     // a compute that is not stored
        "/rules/0/filter/and/12/0",    // unknown last segment
        "/rules/1/filter/0",           // unknown model
    ] {
        assert!(!pointers.iter().any(|p| p == absent), "{absent}");
    }
    assert!(
        cover_of("contacts", "/models/1/order/0/field").is_none(),
        "a sort on a related path is refused elsewhere"
    );
}

#[test]
fn covers_of_rules_schedules_sorts_and_the_principal() {
    let expect = [
        (
            "demo",
            "/rules/0/filter/and/6/0",
            Cover::Substring(Op::IContains),
        ),
        ("demo", "/rules/0/filter/and/10/0", Cover::Derived),
        ("demo", "/rules/0/filter/and/11/or/0/0", Cover::Derived),
        ("demo", "/rules/0/filter/and/11/or/1/0", Cover::Planned),
        ("demo", "/schedules/0/filter/and/0/0", Cover::Derived),
        ("demo", "/models/0/order/0/field", Cover::Derived),
        ("demo", "/models/1/order/0/field", Cover::Planned),
        ("demo", "/models/0/fields/0", Cover::Planned),
        ("demo", "/extensions/0/fields/1", Cover::Planned),
        ("demo", "/principal/login", Cover::Planned),
        ("contacts", "/models/0/order/0/field", Cover::Derived),
        ("contacts", "/models/0/fields/17", Cover::Planned),
        ("contacts", "/models/0/fields/18", Cover::Planned),
    ];
    for (module, pointer, cover) in expect {
        assert_eq!(cover_of(module, pointer), Some(cover), "{module} {pointer}");
    }
    assert!(
        !by_pointer("demo")
            .iter()
            .any(|(p, _)| p.starts_with("/schedules/1")),
        "a schedule without a filter"
    );
    assert!(
        !by_pointer("demo")
            .iter()
            .any(|(p, _)| p.starts_with("/extensions/1")),
        "an extension of an unknown model"
    );
}

/// The cover of a path ending at the contact field `name`, as a rule condition.
fn cover_at(name: &str) -> Option<Cover> {
    let mut all = manifests();
    let filter = json!([name, "=", 1]);
    if let Some(rule) = all.get_mut(1).and_then(|m| m.rules.get_mut(1)) {
        rule.model = "contacts:contact".into();
        rule.filter = serde_json::from_value(filter).unwrap_or_else(|e| panic!("{e}"));
    }
    needs(&all)
        .into_iter()
        .find(|n| n.pointer == "/rules/1/filter/0")
        .map(|n| n.cover)
}

#[test]
fn every_kind_has_its_cover() {
    let expect = [
        ("name", Cover::Derived),
        ("code", Cover::Planned),
        ("note", Cover::Unindexable("a string without max")),
        ("body", Cover::Unindexable("a text field")),
        ("page", Cover::Unindexable("a rich_text field")),
        ("email", Cover::Unindexable("an email field")),
        ("phone", Cover::Unindexable("a phone field")),
        ("site", Cover::Unindexable("a url field")),
        ("data", Cover::Unindexable("a json field")),
        ("photo", Cover::Unindexable("a file field")),
        ("active", Cover::Derived),
        ("rank", Cover::Derived),
        ("rate", Cover::Derived),
        ("cost", Cover::Derived),
        ("born", Cover::Derived),
        ("seen", Cover::Derived),
        ("level", Cover::Derived),
        ("parent", Cover::Planned),
        ("tags", Cover::Planned),
        ("children", Cover::Planned),
        ("key", Cover::Unindexable("a secret field")),
        ("login", Cover::Planned),
        ("total", Cover::Derived),
        ("id", Cover::Planned),
        ("version", Cover::Derived),
        ("created_by", Cover::Derived),
    ];
    for (name, cover) in expect {
        assert_eq!(cover_at(name), Some(cover), "{name}");
    }
    assert_eq!(cover_at("score"), None, "not stored");
    assert_eq!(cover_at("tenant_id"), None, "structural, never named");
}

#[test]
fn a_long_string_is_covered_only_by_a_leading_unique() {
    let mut all = manifests();
    if let Some(model) = all.get_mut(0).and_then(|m| m.models.get_mut(0)) {
        model.constraints.clear();
    }
    if let Some(rule) = all.get_mut(1).and_then(|m| m.rules.get_mut(1)) {
        rule.model = "contacts:contact".into();
        rule.filter =
            serde_json::from_value(json!(["code", "=", "x"])).unwrap_or_else(|e| panic!("{e}"));
    }
    let cover = needs(&all)
        .into_iter()
        .find(|n| n.pointer == "/rules/1/filter/0")
        .map(|n| n.cover);
    assert_eq!(
        cover,
        Some(Cover::Unindexable("a string with max above 600"))
    );
}

/// `(model id, pointer, terms)` of an [`Order`].
type OrderAt = (String, String, Vec<(Leaf, bool)>);

#[test]
fn every_order_but_the_primary_key_s_gets_its_index() {
    let got: Vec<OrderAt> = orders(&manifests())
        .into_iter()
        .map(|o| (o.model_id, o.pointer, o.terms))
        .collect();
    assert_eq!(
        got,
        [
            (
                "contacts:contact".to_owned(),
                "/models/0/order".to_owned(),
                vec![
                    (contact_field("contacts", 1), false),
                    (Leaf::System("id"), false)
                ]
            ),
            (
                "demo:item".to_owned(),
                "/models/0/order".to_owned(),
                // `created_at desc` never holds null: its ascending twin, read backward.
                vec![
                    (Leaf::System("created_at"), false),
                    (Leaf::System("id"), false)
                ]
            ),
        ],
        "contacts:tag sorts on a related path, demo:empty on the primary key"
    );
}

/// The order index terms of `contacts:contact` ordered by `terms`.
fn order_terms(terms: &Json) -> Option<Vec<(Leaf, bool)>> {
    let mut contacts = contacts();
    contacts["models"][0]["order"] = terms.clone();
    let all: Vec<Manifest> = [contacts, demo()]
        .into_iter()
        .map(|j| serde_json::from_value(j).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    orders(&all)
        .into_iter()
        .find(|o| o.model_id == "contacts:contact")
        .map(|o| o.terms)
}

#[test]
fn an_order_index_holds_every_term_up_to_one_it_cannot() {
    let rank = contact_field("contacts", 12);
    let name = contact_field("contacts", 1);
    let id = Leaf::System("id");
    // Every term in its direction, then `id`.
    assert_eq!(
        order_terms(&json!([{"field": "rank", "desc": true}, {"field": "name"}])),
        Some(vec![
            (rank.clone(), true),
            (name.clone(), false),
            (id.clone(), false)
        ])
    );
    // `id` named: no second `id`, in its direction.
    assert_eq!(
        order_terms(&json!([{"field": "name"}, {"field": "id", "desc": true}])),
        Some(vec![(name, false), (id.clone(), true)])
    );
    // A text term ends the index (a warning of its own); the order still has one.
    assert_eq!(
        order_terms(
            &json!([{"field": "rank", "desc": true}, {"field": "body"}, {"field": "name"}])
        ),
        Some(vec![(rank, true), (id, false)])
    );
    // Nothing to hold, or the primary key holds it.
    assert_eq!(order_terms(&json!([{"field": "body"}])), None);
    assert_eq!(order_terms(&json!([{"field": "id"}])), None);
    assert_eq!(order_terms(&json!([])), None);
    // `-id` alone is the primary key read backward.
    assert_eq!(order_terms(&json!([{"field": "id", "desc": true}])), None);
}

#[test]
fn every_term_of_an_order_is_a_declared_path() {
    let mut contacts = contacts();
    contacts["models"][0]["order"] = json!([{"field": "name"}, {"field": "body"}]);
    let all: Vec<Manifest> = [contacts, demo()]
        .into_iter()
        .map(|j| serde_json::from_value(j).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    let sorts: Vec<(String, Cover)> = needs(&all)
        .into_iter()
        .filter(|n| n.module == "contacts" && n.used == Use::Sort)
        .map(|n| (n.pointer, n.cover))
        .collect();
    assert_eq!(
        sorts,
        [
            ("/models/0/order/0/field".to_owned(), Cover::Derived),
            (
                "/models/0/order/1/field".to_owned(),
                Cover::Unindexable("a text field")
            ),
        ]
    );
}

/// The cover and direction of `contacts:contact` sorted first by `name`.
fn sort_cover(name: &str, desc: bool) -> Option<(Cover, bool)> {
    let mut contacts = contacts();
    contacts["models"][0]["order"] = json!([{"field": name, "desc": desc}, {"field": "id"}]);
    let all: Vec<Manifest> = [contacts, demo()]
        .into_iter()
        .map(|j| serde_json::from_value(j).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    needs(&all)
        .into_iter()
        .find(|n| n.module == "contacts" && n.pointer == "/models/0/order/0/field")
        .map(|n| (n.cover, n.desc))
}

#[test]
fn a_descending_sort_needs_its_own_index_even_on_an_indexed_column() {
    // Ascending: the primary key, a leading unique, `index: true` and a reference serve it.
    for name in ["id", "code", "login", "parent"] {
        assert_eq!(
            sort_cover(name, false),
            Some((Cover::Planned, false)),
            "{name}"
        );
    }
    assert_eq!(sort_cover("name", false), Some((Cover::Derived, false)));
    // `-id` (the `id` after it is a copy): the primary key read backward.
    assert_eq!(sort_cover("id", true), Some((Cover::Planned, false)));
    // Descending: the order is `DESC NULLS LAST, id ASC`, which no ascending index gives in one scan.
    for name in ["parent", "name", "rank", "active"] {
        assert_eq!(
            sort_cover(name, true),
            Some((Cover::Derived, true)),
            "{name}"
        );
    }
    // A column only its own declaration may index stays unindexable in the other direction.
    assert_eq!(
        sort_cover("code", true),
        Some((Cover::Unindexable("a string with max above 600"), true))
    );
    assert_eq!(
        sort_cover("login", true),
        Some((Cover::Unindexable("an email field"), true))
    );
    assert_eq!(
        sort_cover("body", true),
        Some((Cover::Unindexable("a text field"), true))
    );
    assert_eq!(
        sort_cover("key", true),
        Some((Cover::Unindexable("a secret field"), true))
    );
    // A list relation is never a sort column: nothing to index whichever the direction.
    assert_eq!(sort_cover("tags", true), None);
    assert_eq!(sort_cover("children", true), None);
}

#[test]
fn only_the_sort_carries_a_direction() {
    assert!(
        needs(&manifests())
            .iter()
            .filter(|n| n.desc)
            .all(|n| n.used == Use::Sort),
        "a filter, a login or a reference reads in index order"
    );
}

// ── Tie-break and nulls of a descending order (docs/decisions.md section 3) ──

/// The order index terms of `contacts:contact` ordered by `terms`, with `required` fields made
/// required.
fn required_order_terms(terms: &Json, required: &[&str]) -> Option<Vec<(Leaf, bool)>> {
    let mut contacts = contacts();
    contacts["models"][0]["order"] = terms.clone();
    if let Some(fields) = contacts["models"][0]["fields"].as_array_mut() {
        for f in fields {
            if required.iter().any(|r| f["name"] == *r) {
                f["required"] = json!(true);
            }
        }
    }
    let all: Vec<Manifest> = [contacts, demo()]
        .into_iter()
        .map(|j| serde_json::from_value(j).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    orders(&all)
        .into_iter()
        .find(|o| o.model_id == "contacts:contact")
        .map(|o| o.terms)
}

#[test]
fn an_all_descending_order_of_never_null_terms_is_indexed_as_its_ascending_twin() {
    let (rank, born, seen) = (
        contact_field("contacts", 12),
        contact_field("contacts", 15),
        contact_field("contacts", 16),
    );
    let id = Leaf::System("id");
    let req = ["rank", "born"];
    let at = |terms: Json| required_order_terms(&terms, &req);
    assert_eq!(
        at(json!([{"field": "rank", "desc": true}])),
        Some(vec![(rank.clone(), false), (id.clone(), false)])
    );
    assert_eq!(
        at(json!([{"field": "rank", "desc": true}, {"field": "born", "desc": true}])),
        Some(vec![
            (rank.clone(), false),
            (born.clone(), false),
            (id.clone(), false)
        ])
    );
    // The caller's `id` descending: the same twin.
    assert_eq!(
        at(json!([{"field": "rank", "desc": true}, {"field": "id", "desc": true}])),
        Some(vec![(rank.clone(), false), (id.clone(), false)])
    );
    // A system column that never holds null.
    assert_eq!(
        at(json!([{"field": "version", "desc": true}])),
        Some(vec![(Leaf::System("version"), false), (id.clone(), false)])
    );
    // A nullable term: `DESC NULLS LAST` kept, `id` descending after it.
    assert_eq!(
        at(json!([{"field": "seen", "desc": true}])),
        Some(vec![(seen.clone(), true), (id.clone(), true)])
    );
    assert_eq!(
        at(json!([{"field": "rank", "desc": true}, {"field": "seen", "desc": true}])),
        Some(vec![(rank.clone(), true), (seen, true), (id.clone(), true)])
    );
    assert_eq!(
        at(json!([{"field": "created_by", "desc": true}])),
        Some(vec![(Leaf::System("created_by"), true), (id.clone(), true)])
    );
    // Mixed: unchanged, whichever term is descending.
    assert_eq!(
        at(json!([{"field": "rank", "desc": true}, {"field": "born"}])),
        Some(vec![
            (rank.clone(), true),
            (born.clone(), false),
            (id.clone(), false)
        ])
    );
    assert_eq!(
        at(json!([{"field": "rank"}, {"field": "born", "desc": true}])),
        Some(vec![
            (rank.clone(), false),
            (born, true),
            (id.clone(), false)
        ])
    );
    assert_eq!(
        at(json!([{"field": "rank", "desc": true}, {"field": "id"}])),
        Some(vec![(rank, true), (id, false)])
    );
}

#[test]
fn an_id_descending_order_alone_is_served_by_the_primary_key() {
    assert_eq!(
        required_order_terms(&json!([{"field": "id", "desc": true}]), &[]),
        None
    );
    // Its copies change nothing.
    assert_eq!(
        required_order_terms(
            &json!([{"field": "id", "desc": true}, {"field": "id"}, {"field": "rank"}]),
            &[]
        ),
        None
    );
}

#[test]
fn the_class_is_read_from_the_full_order_not_the_indexed_terms() {
    // `note` is an unbounded string: the index stops before it, the compiler sorts on it. The
    // order is mixed, so the index keeps `rank desc`; the twin `(rank, id)` would not serve it.
    let rank = contact_field("contacts", 12);
    let id = Leaf::System("id");
    let terms = json!([{"field": "rank", "desc": true}, {"field": "note"}]);
    assert_eq!(
        required_order_terms(&terms, &["rank", "note"]),
        Some(vec![(rank.clone(), true), (id.clone(), false)])
    );
    // All descending and never null past the cut too: the twin, cut the same way.
    let terms = json!([{"field": "rank", "desc": true}, {"field": "note", "desc": true}]);
    assert_eq!(
        required_order_terms(&terms, &["rank", "note"]),
        Some(vec![(rank.clone(), false), (id.clone(), false)])
    );
    // A nullable term past the cut: no twin, `id` descending.
    assert_eq!(
        required_order_terms(&terms, &["rank"]),
        Some(vec![(rank, true), (id, true)])
    );
}

#[test]
fn a_required_descending_field_made_optional_moves_its_order_index() {
    let rank = contact_field("contacts", 12);
    let id = Leaf::System("id");
    let terms = json!([{"field": "rank", "desc": true}]);
    assert_eq!(
        required_order_terms(&terms, &["rank"]),
        Some(vec![(rank.clone(), false), (id.clone(), false)])
    );
    assert_eq!(
        required_order_terms(&terms, &[]),
        Some(vec![(rank, true), (id, true)])
    );
}

#[test]
fn a_term_of_a_twin_order_needs_what_an_ascending_one_does() {
    let cover = |name: &str, required: bool| {
        let mut contacts = contacts();
        contacts["models"][0]["order"] = json!([{"field": name, "desc": true}]);
        if let Some(fields) = contacts["models"][0]["fields"].as_array_mut() {
            for f in fields.iter_mut().filter(|f| f["name"] == name) {
                f["required"] = json!(required);
            }
        }
        let all: Vec<Manifest> = [contacts, demo()]
            .into_iter()
            .map(|j| serde_json::from_value(j).unwrap_or_else(|e| panic!("{e}")))
            .collect();
        needs(&all)
            .into_iter()
            .find(|n| n.module == "contacts" && n.pointer == "/models/0/order/0/field")
            .map(|n| (n.cover, n.desc))
    };
    // Required: read backward, so an ascending index serves it, `index: true` included.
    assert_eq!(cover("rank", true), Some((Cover::Derived, false)));
    assert_eq!(cover("login", true), Some((Cover::Planned, false)));
    assert_eq!(cover("parent", true), Some((Cover::Planned, false)));
    // Optional: its own `DESC NULLS LAST` index.
    assert_eq!(cover("rank", false), Some((Cover::Derived, true)));
    assert_eq!(
        cover("login", false),
        Some((Cover::Unindexable("an email field"), true))
    );
}

// ── The list index of an equality condition ──

/// `demo:doc` sorted by `order`, with a restriction (a rule of no roles) per filter of `rules` and
/// one schedule filtering `schedule`.
fn listing(order: &Json, rules: &[Json], schedule: &Json) -> Vec<Manifest> {
    let rules: Vec<Json> = rules
        .iter()
        .enumerate()
        .map(|(i, filter)| {
            json!({"name": format!("r{i}"), "model": "demo:doc", "ops": {"read": true},
                   "filter": filter})
        })
        .collect();
    listing_rules(order, &rules, schedule)
}

/// `demo:doc` sorted by `order`, with the record rules `rules` and one schedule filtering `schedule`.
fn listing_rules(order: &Json, rules: &[Json], schedule: &Json) -> Vec<Manifest> {
    let string = |max: u32| json!({"kind": "string", "max": max});
    let mut indexed_text = field("remark", 7, &json!({"kind": "text"}));
    indexed_text["index"] = json!(true);
    let mut secret = field("token", 8, &string(40));
    secret["secret"] = json!(true);
    secret["index"] = json!(true);
    let fields = json!([
        field("code", 1, &string(8)),
        field("title", 2, &string(32)),
        field("flag", 3, &json!({"kind": "bool"})),
        field("parent", 4, &json!({"kind": "ref", "target": "demo:doc"})),
        field("long_a", 5, &string(600)),
        field("long_b", 6, &string(600)),
        indexed_text,
        secret,
    ]);
    let manifest = json!({
        "format": 1,
        "module": {"name": "demo", "version": "0.1.0", "framework": "^0.1", "label": "D",
                   "summary": "S"},
        "models": [{"id": "demo:doc", "stable_id": 1, "label": "Doc", "help": "H",
                    "order": order, "fields": fields,
                    "constraints": [{"kind": "unique", "name": "c", "fields": ["code"],
                                     "message": "M"}]}],
        "rules": rules,
        "schedules": [{"name": "s", "label": "S", "help": "H", "cron": "0 * * * *",
                       "function": "f", "run_as": "demo:u", "model": "demo:doc",
                       "filter": schedule}]
    });
    vec![serde_json::from_value(manifest).unwrap_or_else(|e| panic!("{e}"))]
}

/// Every filter index planned: `"field, field desc"`, with whether it is a list index.
fn filter_keys(manifests: &[Manifest]) -> Vec<(String, bool)> {
    let names = |terms: Vec<(Leaf, bool)>| {
        let fields = &manifests[0].models[0].fields;
        terms
            .into_iter()
            .map(|(leaf, desc)| {
                let name = match leaf {
                    Leaf::System(s) => s.to_owned(),
                    Leaf::Field(k) => fields
                        .iter()
                        .find(|f| f.stable_id == k.stable_id)
                        .map_or_else(String::new, |f| f.name.clone()),
                };
                if desc { format!("{name} desc") } else { name }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    planned(manifests)
        .into_iter()
        .filter(|p| !matches!(p, Planned::Order(_)))
        .map(|p| {
            let listed = matches!(p, Planned::Listed(..));
            (names(p.terms()), listed)
        })
        .collect()
}

#[test]
fn an_equality_condition_gets_the_default_order_after_its_column() {
    let order = json!([{"field": "title", "desc": true}]);
    // A restriction's replaces `(flag, id)`; a schedule keeps its `(title, id)` and gets none.
    let manifests = listing(
        &order,
        &[json!(["flag", "=", true]), json!(["parent", "=", 1])],
        &json!(["title", "=", "x"]),
    );
    assert_eq!(
        filter_keys(&manifests),
        [
            ("flag, title desc, id desc".to_owned(), true),
            // A reference keeps its own foreign key index, and gets the list one too.
            ("parent, title desc, id desc".to_owned(), true),
            ("title, id".to_owned(), false),
        ]
    );
}

#[test]
fn only_a_direct_equality_on_a_bounded_column_gets_a_list_index() {
    let order = json!([{"field": "title"}]);
    for filter in [
        // Not an equality, a negation, a related path, the key, a column unique on its own, and
        // columns the planner will not index.
        json!(["flag", "in", [true]]),
        json!(["title", "<", "x"]),
        json!({"not": ["flag", "=", true]}),
        json!(["parent.flag", "=", true]),
        json!(["id", "=", 1]),
        json!(["code", "=", "x"]),
        json!(["remark", "=", "x"]),
        json!(["token", "=", "x"]),
    ] {
        let manifests = listing(
            &order,
            std::slice::from_ref(&filter),
            &json!(["created_at", "<", 1]),
        );
        assert!(
            filter_keys(&manifests).iter().all(|(_, listed)| !listed),
            "{filter}: {:?}",
            filter_keys(&manifests)
        );
    }
}

#[test]
fn no_list_index_without_a_default_order_it_can_hold() {
    let rule = [json!(["flag", "=", true])];
    let other = json!(["created_at", "<", 1]);
    let plain = [
        ("flag, id".to_owned(), false),
        ("created_at, id".to_owned(), false),
    ];
    for order in [
        // No order; the primary key's; a first term no index holds; a term wider than the planner
        // would index, held only for the author's `index: true`.
        json!([]),
        json!([{"field": "id"}]),
        json!([{"field": "body"}]),
        json!([{"field": "remark"}]),
    ] {
        assert_eq!(
            filter_keys(&listing(&order, &rule, &other)),
            plain,
            "{order}"
        );
    }
    // Two strings of 600 characters are past what one index entry holds; one is not.
    let wide = listing(
        &json!([{"field": "long_a"}, {"field": "long_b"}]),
        &rule,
        &other,
    );
    assert_eq!(filter_keys(&wide), plain);
    let fits = listing(&json!([{"field": "long_a"}]), &rule, &other);
    assert_eq!(
        filter_keys(&fits).first(),
        Some(&("flag, long_a, id".to_owned(), true))
    );
}

/// A rule on `flag = true` named `name`, for `roles`, reading or only updating.
fn rule(name: &str, roles: &[&str], read: bool, filter: &Json) -> Json {
    json!({"name": name, "model": "demo:doc", "roles": roles,
           "ops": if read { json!({"read": true}) } else { json!({"update": true}) },
           "filter": filter})
}

#[test]
fn a_list_index_only_for_a_rule_every_read_of_a_role_carries() {
    let order = json!([{"field": "title", "desc": true}]);
    let schedule = json!(["created_at", "<", 1]);
    let flag = json!(["flag", "=", true]);
    let parent = json!(["parent", "=", 1]);
    let keys = |rules: &[Json]| {
        let mut keys = filter_keys(&listing_rules(&order, rules, &schedule));
        keys.retain(|(k, _)| !k.starts_with("created_at"));
        keys
    };
    let flag_listed = || ("flag, title desc, id desc".to_owned(), true);
    let flag_plain = || ("flag, id".to_owned(), false);
    let parent_listed = || ("parent, title desc, id desc".to_owned(), true);
    // A role's only rule: the list index, in place of `(flag, id)`.
    assert_eq!(
        keys(&[rule("a", &["demo:u"], true, &flag)]),
        [flag_listed()]
    );
    // Two rules of one role are read through their `or`: neither gets one, and a reference keeps
    // only its foreign key index.
    assert_eq!(
        keys(&[
            rule("a", &["demo:u"], true, &flag),
            rule("b", &["demo:u"], true, &parent),
        ]),
        [flag_plain()]
    );
    // A rule that is the only one of one of its roles gets it, though another role has two.
    assert_eq!(
        keys(&[
            rule("a", &["demo:u", "demo:m"], true, &flag),
            rule("b", &["demo:m"], true, &parent),
        ]),
        [flag_listed()]
    );
    // A role named twice in one rule is still that rule's alone.
    assert_eq!(
        keys(&[rule("a", &["demo:u", "demo:u"], true, &flag)]),
        [flag_listed()]
    );
    // A rule that does not read never filters a list, and does not count against one that does.
    assert_eq!(
        keys(&[rule("a", &["demo:u"], false, &flag)]),
        [flag_plain()]
    );
    assert_eq!(
        keys(&[
            rule("a", &["demo:u"], false, &flag),
            rule("b", &["demo:u"], true, &parent),
        ]),
        [flag_plain(), parent_listed()]
    );
    // A condition under an `or` of its rule is read through each side, in no order; one beside it
    // under the rule's `and` is carried.
    let either = json!({"or": [flag.clone(), ["code", "<", "x"]]});
    assert_eq!(
        keys(&[rule("a", &["demo:u"], true, &either)]),
        [flag_plain()]
    );
    let both = json!({"and": [flag.clone(), ["code", "<", "x"]]});
    assert_eq!(
        keys(&[rule("a", &["demo:u"], true, &both)]),
        [flag_listed()]
    );
    // A restriction applies to every read, beside any role's rules.
    assert_eq!(
        keys(&[
            rule("a", &[], true, &flag),
            rule("b", &["demo:u"], true, &parent),
            rule("c", &["demo:u"], true, &json!(["title", "=", "x"])),
        ]),
        [flag_listed(), ("title, id".to_owned(), false)]
    );
}

// ── The index of a view's default grouping (docs/decisions.md 4.2 part 3, #602) ──

/// `demo:doc` sorted by `order` with `views` (`[kind, group_by]`), each `demo:v<i>` of the doc.
fn grouping(order: &Json, views: &[(&str, Json)]) -> Vec<Manifest> {
    let manifests = listing_rules(order, &[], &json!(["code", "=", "x"]));
    let mut value = serde_json::to_value(&manifests[0]).unwrap_or_else(|e| panic!("{e}"));
    let views: Vec<Json> = views
        .iter()
        .enumerate()
        .map(|(i, (kind, group_by))| {
            json!({"id": format!("demo:v{i}"), "kind": kind, "model": "demo:doc",
                   "group_by": group_by})
        })
        .collect();
    value["views"] = json!(views);
    vec![serde_json::from_value(value).unwrap_or_else(|e| panic!("{e}"))]
}

/// The grouping indexes planned, as [`filter_keys`] names them.
fn grouping_keys(manifests: &[Manifest]) -> Vec<String> {
    filter_keys(manifests)
        .into_iter()
        .map(|(key, _)| key)
        .zip(
            planned(manifests)
                .into_iter()
                .filter(|p| !matches!(p, Planned::Order(_))),
        )
        .filter(|(_, p)| matches!(p, Planned::Grouped(..)))
        .map(|(key, _)| key)
        .collect()
}

#[test]
fn a_views_grouping_gets_its_terms_then_the_default_order() {
    let order = json!([{"field": "title", "desc": true}]);
    let views = [
        ("board", json!(["flag", "parent", "code"])),
        ("timeline", json!(["parent", "flag"])),
        ("list", json!(["code", "flag", "parent"])),
    ];
    // A board's two terms, a timeline's one, a list's first two; the order after them, without a
    // term already held.
    assert_eq!(
        grouping_keys(&grouping(&order, &views)),
        [
            "flag, parent, title desc, id desc",
            "parent, title desc, id desc",
            "code, flag, title desc, id desc",
        ]
    );
    let by_title = [("board", json!(["title"]))];
    assert_eq!(
        grouping_keys(&grouping(&order, &by_title)),
        ["title, id desc"]
    );
    // No default order: the terms then id.
    assert_eq!(
        grouping_keys(&grouping(&json!([]), &[("board", json!(["flag"]))])),
        ["flag, id"]
    );
    // The grouping is a declared path: each term it holds is a need of its view.
    let needs: Vec<(String, String)> = needs(&grouping(&order, &views[..1]))
        .into_iter()
        .filter(|n| matches!(n.used, Use::Grouping(_)))
        .map(|n| (n.used.to_string(), n.pointer))
        .collect();
    assert_eq!(
        needs,
        [
            (
                "the grouping of view demo:v0".to_owned(),
                "/views/0/group_by/0".to_owned()
            ),
            (
                "the grouping of view demo:v0".to_owned(),
                "/views/0/group_by/1".to_owned()
            ),
        ]
    );
}

#[test]
fn a_grouping_read_whole_or_unindexable_declares_no_index() {
    let order = json!([{"field": "title"}]);
    let none = |views: &[(&str, Json)]| grouping_keys(&grouping(&order, views));
    // A chart, a pivot and a calendar read their groups whole.
    for kind in ["chart", "pivot", "calendar", "form"] {
        assert_eq!(
            none(&[(kind, json!(["flag"]))]),
            Vec::<String>::new(),
            "{kind}"
        );
    }
    // A bucket term ends the terms: before it, the ones it follows still count.
    let bucket = json!({"field": "title", "bucket": "month"});
    assert_eq!(none(&[("board", json!([bucket]))]), Vec::<String>::new());
    assert_eq!(
        none(&[("board", json!(["flag", bucket]))]),
        ["flag, title, id"]
    );
    // An unbounded first term (indexed by the author or not), or a key too wide for an entry.
    assert_eq!(none(&[("board", json!(["remark"]))]), Vec::<String>::new());
    assert_eq!(
        none(&[("board", json!(["flag", "remark"]))]),
        ["flag, title, id"]
    );
    assert_eq!(
        none(&[("board", json!(["long_a", "long_b"]))]),
        Vec::<String>::new()
    );
    // A secret, json or file term is refused by the grouping check: no path, no second finding.
    let refused = grouping(&order, &[("board", json!(["token"]))]);
    assert!(
        needs(&refused)
            .iter()
            .all(|n| !matches!(n.used, Use::Grouping(_)))
    );
}

/// `base:thing` (ordered by `id`), `ext` adding `region` to it, and `app` (depending on `depends`)
/// with a board of the thing grouped by `group_by`.
fn extended(depends: &[&str], group_by: &Json) -> Vec<Manifest> {
    let module = |name: &str, depends: &[&str]| {
        json!({"name": name, "version": "0.1.0", "framework": "^0.1", "label": "L", "summary": "S",
               "depends": depends})
    };
    let base = json!({"format": 1, "module": module("base", &[]),
        "models": [{"id": "base:thing", "stable_id": 1, "label": "Thing", "help": "H",
                    "fields": [field("code", 1, &json!({"kind": "string", "max": 8}))]}]});
    let ext = json!({"format": 1, "module": module("ext", &["base"]),
        "extensions": [{"target": "base:thing",
                        "fields": [field("region", 1, &json!({"kind": "string", "max": 20}))]}]});
    let app = json!({"format": 1, "module": module("app", depends),
        "views": [{"id": "app:things", "kind": "board", "model": "base:thing",
                   "group_by": group_by}]});
    [base, ext, app]
        .into_iter()
        .map(|j| serde_json::from_value(j).unwrap_or_else(|e| panic!("{e}")))
        .collect()
}

/// The grouping indexes of `manifests`: per index, each column's declaring module and stable id
/// (`id` for the system column).
fn grouped_leaves(manifests: &[Manifest]) -> Vec<Vec<String>> {
    planned(manifests)
        .into_iter()
        .filter_map(|p| match p {
            Planned::Grouped(_, key) => Some(
                key.into_iter()
                    .map(|(leaf, _)| match leaf {
                        Leaf::System(s) => s.to_owned(),
                        Leaf::Field(k) => format!("{}#{}", k.declared_by, k.stable_id),
                    })
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

#[test]
fn a_term_a_dependency_adds_gets_its_index_and_an_unseen_one_none() {
    // `app` depends on `ext`, which adds `region`: the term is seen, as `zn check` sees it.
    let seen = extended(&["base", "ext"], &json!(["region", "code"]));
    assert_eq!(grouped_leaves(&seen), [["ext#1", "base#1", "id"]]);
    // Without the dependency the grouping check refuses the term: no path, and the terms after it
    // end with it.
    let unseen = extended(&["base"], &json!(["region", "code"]));
    assert_eq!(grouped_leaves(&unseen), Vec::<Vec<String>>::new());
    assert!(
        needs(&unseen)
            .iter()
            .all(|n| !matches!(n.used, Use::Grouping(_)))
    );
}

#[test]
fn a_refused_term_ends_the_terms() {
    let order = json!([{"field": "title"}]);
    // `token` is secret: no `(flag, title, id)` for a page ordered by (token, flag).
    let manifests = grouping(&order, &[("board", json!(["token", "flag"]))]);
    assert_eq!(grouping_keys(&manifests), Vec::<String>::new());
    assert!(
        needs(&manifests)
            .iter()
            .all(|n| !matches!(n.used, Use::Grouping(_)))
    );
    // After a kept term, a refused one ends the key there.
    let manifests = grouping(&order, &[("board", json!(["flag", "token"]))]);
    assert_eq!(grouping_keys(&manifests), ["flag, title, id"]);
}

// ── `= null` through references is a negation | #989 ──

/// Through references `= null` compiles to a `NOT EXISTS`, which no index of the column serves, so
/// it asks for none; through a relation it finds some related record, and keeps its index.
#[test]
fn no_value_through_references_needs_no_index() {
    let needed = |path: &str, op: &str, value: Json| {
        let mut all = manifests();
        if let Some(rule) = all.get_mut(1).and_then(|m| m.rules.get_mut(1)) {
            rule.model = "demo:item".into();
            rule.filter =
                serde_json::from_value(json!([path, op, value])).unwrap_or_else(|e| panic!("{e}"));
        }
        needs(&all)
            .into_iter()
            .find(|n| n.pointer == "/rules/1/filter/0")
            .map(|n| n.cover)
    };
    for (path, cover) in [
        // The row's own columns, a reference's own among them.
        ("state", Some(Cover::Derived)),
        ("contact", Some(Cover::Planned)),
        ("contact.id", Some(Cover::Planned)),
        // References to the end, or to a bare relation.
        ("contact.region", None),
        ("contact.parent.region", None),
        ("contact.parent", None),
        ("contact.created_at", None),
        ("contact.tags", None),
        // Some related record, and a reference inside it.
        ("contact.tags.label", Some(Cover::Derived)),
        ("contact.children.rank", Some(Cover::Derived)),
        ("contact.children.parent.rank", None),
    ] {
        assert_eq!(needed(path, "=", Json::Null), cover, "{path}");
    }
    assert_eq!(
        needed("contact.region", "=", json!("north")),
        Some(Cover::Derived)
    );
}
