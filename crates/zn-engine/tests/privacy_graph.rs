//! The person graph on small installations built for each shape (docs/decisions.md 7.11 parts 1 and
//! 3): two person models referring to each other, cycles of two and three models, a cycle with a tail,
//! an anonymise cycle, a cycle of cascades and the person waiting for it, a reference to its own
//! model, and `ref_many` links, which an erasure never walks.

mod common;

use common::manifest;
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::physical::Catalog;
use zn_engine::registry::{Fate, ModelRef, Registry};

/// A `ref` field of the graph module, with its `on_delete` and its `subject` (`Json::Null` for none).
fn link(name: &str, target: &str, on_delete: &str, subject: &Json) -> Json {
    let mut f = json!({"name": name, "label": name, "help": "A reference",
                       "type": {"kind": "ref", "target": format!("graph:{target}"), "on_delete": on_delete}});
    if !subject.is_null() {
        f["subject"] = subject.clone();
    }
    f
}

fn many(name: &str, target: &str) -> Json {
    json!({"name": name, "label": name, "help": "Links",
           "type": {"kind": "ref_many", "target": format!("graph:{target}")}})
}

/// The module `graph`: each model `graph:<name>` holds a personal `note` and the given fields; the
/// people among them are person models.
fn graph(models: &[(&str, bool, Vec<Json>)]) -> Json {
    let models: Vec<Json> = models
        .iter()
        .enumerate()
        .map(|(i, (name, person, fields))| {
            let mut all = vec![
                json!({"name": "note", "label": "Note", "help": "A personal note",
                                      "type": {"kind": "text"}, "pii": true}),
            ];
            all.extend(fields.iter().cloned());
            for (k, f) in all.iter_mut().enumerate() {
                f["stable_id"] = json!(k + 1);
            }
            let mut m = json!({"id": format!("graph:{name}"), "stable_id": i + 1, "label": name,
                               "help": "A model of the graph", "fields": all});
            if *person {
                m["person"] = json!(true);
            }
            m
        })
        .collect();
    json!({"format": 1,
           "module": {"name": "graph", "version": "0.1.0", "framework": "^0.1", "label": "Graph",
                      "summary": "Shapes of the person graph"},
           "models": models})
}

/// The privacy findings of `module`, as (code, pointer).
fn findings(module: &Json) -> Vec<(&'static str, String)> {
    let mut found: Vec<_> = check(&[manifest(module.clone())])
        .into_iter()
        .filter(|f| f.code.starts_with("ZN-E26"))
        .map(|f| (f.code, f.pointer))
        .collect();
    found.sort();
    found
}

fn registry(module: &Json) -> Registry {
    Registry::load(&[manifest(module.clone())], &Catalog::default())
        .unwrap_or_else(|e| panic!("the installation does not load: {e:#?}"))
}

fn handle(reg: &Registry, name: &str) -> ModelRef {
    reg.model(&format!("graph:{name}"))
        .map_or_else(|| panic!("no {name}"), zn_engine::registry::Model::handle)
}

fn delete() -> Json {
    json!("delete")
}

fn anonymise() -> Json {
    json!("anonymise")
}

#[test]
fn two_people_referring_to_each_other() {
    // A member's mentor and a mentor's member, each answered: two erasures, each reaching the other.
    let module = graph(&[
        (
            "member",
            true,
            vec![link("mentor", "mentor", "restrict", &anonymise())],
        ),
        (
            "mentor",
            true,
            vec![link("member", "member", "set_null", &anonymise())],
        ),
    ]);
    assert_eq!(findings(&module), vec![]);
    let reg = registry(&module);
    let (member, mentor) = (handle(&reg, "member"), handle(&reg, "mentor"));
    assert_eq!(reg.erasures().len(), 2);
    let of_member = reg.erasure(member).unwrap_or_else(|| panic!("no erasure"));
    assert_eq!(of_member.reached, vec![member, mentor]);
    assert_eq!(of_member.delete_order, vec![mentor, member]);
    let of_mentor = reg.erasure(mentor).unwrap_or_else(|| panic!("no erasure"));
    assert_eq!(of_mentor.reached, vec![mentor, member]);
    // `reached_by` answers the first erasure in model order.
    assert_eq!(reg.reached_by(mentor).map(|(e, _)| e.person), Some(member));

    // Both answered delete: the people delete each other in a cycle.
    let module = graph(&[
        (
            "member",
            true,
            vec![link("mentor", "mentor", "restrict", &delete())],
        ),
        (
            "mentor",
            true,
            vec![link("member", "member", "restrict", &delete())],
        ),
    ]);
    assert_eq!(
        findings(&module),
        vec![(code::DELETE_CYCLE, "/models/0/fields/1/subject".to_owned())]
    );
}

#[test]
fn a_cycle_of_three_models_with_a_tail() {
    // visit -> person; step_a -> visit, step_b -> step_a, step_c -> step_b all delete, and
    // step_a -> step_c deletes too (the cycle a, b, c); tail -> step_c deletes and is no part of it.
    let module = graph(&[
        ("person", true, vec![]),
        (
            "visit",
            false,
            vec![link("person", "person", "restrict", &delete())],
        ),
        (
            "step_a",
            false,
            vec![
                link("visit", "visit", "restrict", &delete()),
                link("step_c", "step_c", "restrict", &delete()),
            ],
        ),
        (
            "step_b",
            false,
            vec![link("step_a", "step_a", "restrict", &delete())],
        ),
        (
            "step_c",
            false,
            vec![link("step_b", "step_b", "restrict", &delete())],
        ),
        (
            "tail",
            false,
            vec![link("step_c", "step_c", "restrict", &delete())],
        ),
    ]);
    // Reported once, at the cycle's first field in model order: step_a.step_c.
    assert_eq!(
        findings(&module),
        vec![(code::DELETE_CYCLE, "/models/2/fields/2/subject".to_owned())]
    );
    let text: Vec<String> = check(&[manifest(module)])
        .into_iter()
        .filter(|f| f.code == code::DELETE_CYCLE)
        .map(|f| f.message)
        .collect();
    let [text] = text.as_slice() else {
        panic!("{text:?}")
    };
    for step in [
        "graph:step_a.step_c (graph /models/2/fields/2) -> graph:step_c",
        "graph:step_c.step_b (graph /models/4/fields/1) -> graph:step_b",
        "graph:step_b.step_a (graph /models/3/fields/1) -> graph:step_a",
    ] {
        assert!(text.contains(step), "{text}");
    }
    assert!(!text.contains("tail"), "{text}");
}

#[test]
fn a_cycle_of_two_models_and_its_way_out() {
    let cycle = |answer: Json| {
        graph(&[
            ("person", true, vec![]),
            (
                "order",
                false,
                vec![
                    link("person", "person", "restrict", &delete()),
                    link("invoice", "invoice", "set_null", &answer),
                ],
            ),
            (
                "invoice",
                false,
                vec![link("order", "order", "restrict", &delete())],
            ),
        ])
    };
    assert_eq!(
        findings(&cycle(delete())),
        vec![(code::DELETE_CYCLE, "/models/1/fields/2/subject".to_owned())]
    );
    // Anonymise closes the loop harmlessly: each record is written once.
    let module = cycle(anonymise());
    assert_eq!(findings(&module), vec![]);
    let reg = registry(&module);
    let (person, order, invoice) = (
        handle(&reg, "person"),
        handle(&reg, "order"),
        handle(&reg, "invoice"),
    );
    let erasure = reg.erasure(person).unwrap_or_else(|| panic!("no erasure"));
    assert_eq!(erasure.reached, vec![person, order, invoice]);
    assert_eq!(erasure.delete_order, vec![invoice, order, person]);
    assert!(
        erasure
            .edges
            .iter()
            .any(|e| e.from == order && e.to == invoice && e.fate == Fate::Anonymise)
    );
}

#[test]
fn ref_many_links_are_never_walked() {
    // The person links to every tag and each tag to every person: no edge, no reach, no cycle.
    let module = graph(&[
        ("person", true, vec![many("tags", "tag")]),
        ("tag", false, vec![many("people", "person")]),
    ]);
    assert_eq!(findings(&module), vec![]);
    let reg = registry(&module);
    let person = handle(&reg, "person");
    let erasure = reg.erasure(person).unwrap_or_else(|| panic!("no erasure"));
    assert_eq!(erasure.edges, vec![]);
    assert_eq!(erasure.reached, vec![person]);
    assert!(reg.reached_by(handle(&reg, "tag")).is_none());
}

#[test]
fn a_cycle_of_cascades_is_the_databases_to_delete() {
    // An order's lines cascade with it, and an order that delivers a line cascades with the line:
    // the database deletes the group as one, so the erasure has nothing to order.
    let module = |back: &str, answer: Json| {
        graph(&[
            ("person", true, vec![]),
            (
                "order",
                false,
                vec![
                    link("person", "person", "restrict", &anonymise()),
                    link("parent_line", "line", back, &answer),
                ],
            ),
            (
                "line",
                false,
                vec![link("order", "order", "cascade", &Json::Null)],
            ),
        ])
    };
    let cascades = module("cascade", Json::Null);
    assert_eq!(findings(&cascades), vec![]);
    let reg = registry(&cascades);
    let (person, order, line) = (
        handle(&reg, "person"),
        handle(&reg, "order"),
        handle(&reg, "line"),
    );
    let erasure = reg.erasure(person).unwrap_or_else(|| panic!("no erasure"));
    assert_eq!(erasure.reached, vec![person, order, line]);
    assert!(
        erasure
            .edges
            .iter()
            .filter(|e| e.from != person && e.to != person)
            .all(|e| e.fate == Fate::Follow)
    );
    // The way back made restrict and answered delete: the erasure deletes along it, a cycle.
    assert_eq!(
        findings(&module("restrict", delete())),
        vec![(code::DELETE_CYCLE, "/models/1/fields/2/subject".to_owned())]
    );
}

#[test]
fn the_person_waits_for_a_cycle_of_cascades_behind_it() {
    // The order refers to the person by a restrict ref answered delete; the line cascades with the
    // order and the order with the line it delivers. The person goes last: deleted before its order,
    // the database would refuse it (23503), the order still referring to it.
    let module = graph(&[
        ("person", true, vec![]),
        (
            "order",
            false,
            vec![
                link("person", "person", "restrict", &delete()),
                link("parent_line", "line", "cascade", &Json::Null),
            ],
        ),
        (
            "line",
            false,
            vec![link("order", "order", "cascade", &Json::Null)],
        ),
    ]);
    assert_eq!(findings(&module), vec![]);
    let reg = registry(&module);
    let (person, order, line) = (
        handle(&reg, "person"),
        handle(&reg, "order"),
        handle(&reg, "line"),
    );
    let erasure = reg.erasure(person).unwrap_or_else(|| panic!("no erasure"));
    assert_eq!(erasure.reached, vec![person, order, line]);
    // The cycle sits together, the deeper line first, and the person after it.
    assert_eq!(erasure.delete_order, vec![line, order, person]);
}

#[test]
fn a_reference_to_its_own_model() {
    // A cascade to its own model is the database's: no finding, and nothing waits for it.
    let own = |on_delete: &str, answer: Json| {
        graph(&[
            ("person", true, vec![]),
            (
                "order",
                false,
                vec![
                    link("person", "person", "restrict", &delete()),
                    link("parent", "order", on_delete, &answer),
                ],
            ),
        ])
    };
    let cascade = own("cascade", Json::Null);
    assert_eq!(findings(&cascade), vec![]);
    let reg = registry(&cascade);
    let (person, order) = (handle(&reg, "person"), handle(&reg, "order"));
    let erasure = reg.erasure(person).unwrap_or_else(|| panic!("no erasure"));
    assert_eq!(erasure.delete_order, vec![order, person]);
    // Any other reference to its own model answered delete: the erasure would delete along it down a
    // tree of any depth, so it is refused, and anonymise is the way out.
    for on_delete in ["restrict", "set_null"] {
        assert_eq!(
            findings(&own(on_delete, delete())),
            vec![(code::DELETE_CYCLE, "/models/1/fields/2/subject".to_owned())],
            "{on_delete}"
        );
    }
    assert_eq!(findings(&own("restrict", anonymise())), vec![]);
}
