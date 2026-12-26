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
