//! What a model offers when a view is refused: a view of a kind that is not built is never offered,
//! even in the registry `zn check` builds beside its findings.

use serde_json::{Value as Json, json};

use crate::check::{code, run};
use crate::manifest::Manifest;
use crate::physical::Catalog;

const CONTACTS: &str = include_str!("../../../tests/fixtures/contacts.json");

fn manifest(value: Json) -> Manifest {
    serde_json::from_value(value).unwrap_or_else(|e| panic!("fixture is not a manifest: {e}"))
}

#[test]
fn a_view_of_a_reserved_kind_is_refused_and_never_offered() {
    let mut contacts: Json =
        serde_json::from_str(CONTACTS).unwrap_or_else(|e| panic!("contacts.json: {e}"));
    contacts["views"] = json!([
        {"id": "contacts:contact_list", "kind": "list", "model": "contacts:contact"},
        {"id": "contacts:contact_map", "kind": "map", "model": "contacts:contact"}
    ]);
    let (reg, findings) = run(&[manifest(contacts)], &Catalog::default());
    let found: Vec<_> = findings
        .iter()
        .map(|f| (f.code, f.pointer.as_str()))
        .collect();
    assert_eq!(found, [(code::VIEW_KIND, "/views/1/kind")]);
    // The map view is stored with its finding, yet offered nowhere.
    assert!(reg.view("contacts:contact_map").is_some());
    let contact = reg
        .model("contacts:contact")
        .and_then(|m| reg.offered(m.handle()))
        .unwrap_or_else(|| panic!("contacts:contact offers its views"));
    let records: Vec<_> = contact.records.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(records, ["contacts:contact_list"]);
    assert!(
        contact
            .record
            .iter()
            .chain(&contact.search)
            .all(|o| o.generated)
    );
}

// ── one merge relation, and Registry::merged as zn check merges (4.4 part 6) ──

/// The contacts fixture with a `contacts:contact_form` of `template`.
fn contacts_with_form(template: &Json) -> Json {
    let mut contacts: Json =
        serde_json::from_str(CONTACTS).unwrap_or_else(|e| panic!("contacts.json: {e}"));
    contacts["views"] = json!([{"id": "contacts:contact_form", "kind": "form",
        "model": "contacts:contact", "template": template}]);
    contacts
}

const FORM: &str = r#"[{"tag": "group", "line": 3, "attributes": {"id": "main"}, "children": [
    {"tag": "field", "line": 4, "attributes": {"name": "name"}},
    {"tag": "field", "line": 5, "attributes": {"name": "email"}}]}]"#;

fn form() -> Json {
    serde_json::from_str(FORM).unwrap_or_else(|e| panic!("the form: {e}"))
}

/// A module `name` depending on `depends`, patching the contact form with `ops` (none when null).
fn module(name: &str, depends: &[&str], ops: &Json) -> Json {
    let mut m = json!({"format": 1, "module": {"name": name, "version": "0.1.0",
        "framework": "^0.1", "label": name, "summary": "Builds on contacts", "depends": depends}});
    if !ops.is_null() {
        m["view_patches"] = json!([{"id": format!("{name}:contact_form_{name}"),
            "view": "contacts:contact_form", "line": 2, "ops": ops}]);
    }
    m
}

fn remove(target: &str) -> Json {
    json!({"op": "remove", "target": target, "line": 3})
}

#[test]
fn the_builds_on_relation_is_built_once_at_load_and_only_with_a_patch() {
    // top patches the form of contacts, which it names, and builds on deep through mid.
    let set = [
        manifest(contacts_with_form(&form())),
        manifest(module("deep", &[], &Json::Null)),
        manifest(module("mid", &["deep"], &Json::Null)),
        manifest(module("side", &["contacts"], &Json::Null)),
        manifest(module(
            "top",
            &["contacts", "mid"],
            &json!([remove("email")]),
        )),
    ];
    let (reg, findings) = run(&set, &Catalog::default());
    assert_eq!(findings, Vec::new());
    for (m, other) in [
        ("top", "top"),
        ("top", "mid"),
        ("top", "contacts"),
        ("top", "deep"),
    ] {
        assert!(reg.builds_on(m, other), "{m} builds on {other}");
    }
    for (m, other) in [
        ("contacts", "top"),
        ("top", "side"),
        ("mid", "contacts"),
        ("deep", "mid"),
    ] {
        assert!(!reg.builds_on(m, other), "{m} does not build on {other}");
    }
    assert_eq!(reg.bases.len(), 5, "one entry per module");
    // No patch: nothing is built, and a module builds on itself alone.
    let (reg, findings) = run(&set[..4], &Catalog::default());
    assert_eq!(findings, Vec::new());
    assert!(reg.bases.is_empty());
    assert!(reg.builds_on("mid", "mid"));
}

#[test]
fn merged_returns_only_a_tree_zn_check_judged() {
    let outline = |set: &[Manifest]| {
        let (reg, _) = run(set, &Catalog::default());
        reg.merged("contacts:contact_form").map(|m| m.outline())
    };
    let contacts = || manifest(contacts_with_form(&form()));
    assert_eq!(outline(&[contacts()]).as_deref(), Some("main(name email)"));
    // No written view of that id.
    let (reg, _) = run(&[contacts()], &Catalog::default());
    assert!(reg.merged("contacts:contact_list").is_none());
    // A view whose file zn check refuses: a <template> without a directive.
    let refused = json!([{"tag": "template", "line": 3, "children": [
        {"tag": "field", "line": 4, "attributes": {"name": "name"}}]}]);
    let set = [manifest(contacts_with_form(&refused))];
    let (_, findings) = run(&set, &Catalog::default());
    assert!(
        findings.iter().any(|f| f.code == code::VIEW_POLICY),
        "{findings:#?}"
    );
    assert_eq!(outline(&set), None);
    // A patch file zn check refuses on its own (a remove takes no place) is left out; a clean one
    // beside it applies.
    let set = [
        contacts(),
        manifest(module(
            "aloose",
            &["contacts"],
            &json!([{"op": "remove", "target": "email", "place": "end", "line": 3}]),
        )),
        manifest(module("bclean", &["contacts"], &json!([remove("name")]))),
    ];
    let (_, findings) = run(&set, &Catalog::default());
    let found: Vec<_> = findings
        .iter()
        .map(|f| (f.code, f.module.as_str(), f.pointer.as_str()))
        .collect();
    assert_eq!(
        found,
        [(code::VIEW_PATCH, "aloose", "/view_patches/0/ops/0/place")]
    );
    assert_eq!(outline(&set).as_deref(), Some("main(name! email)"));
    // The element policy judges the keys a set writes, as in zn check: the key is not written.
    let set = [
        contacts(),
        manifest(module(
            "extra",
            &["contacts"],
            &json!([{"op": "set", "target": "name", "attributes": {"bogus": "x"}, "line": 3}]),
        )),
    ];
    let (reg, findings) = run(&set, &Catalog::default());
    let merged = reg
        .merged("contacts:contact_form")
        .unwrap_or_else(|| panic!("a clean view"));
    assert_eq!(merged.outline(), "main(name email)");
    let keys = |f: &[crate::check::Finding]| -> Vec<(&'static str, String)> {
        f.iter().map(|f| (f.code, f.pointer.clone())).collect()
    };
    assert_eq!(
        keys(&merged.findings),
        [(
            code::VIEW_COMPONENT,
            "/view_patches/0/ops/0/attributes/bogus".to_owned()
        )]
    );
    assert_eq!(keys(&merged.findings), keys(&findings));
}
