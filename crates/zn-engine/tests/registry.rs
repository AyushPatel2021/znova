//! The registry resolved from the fixture installation: order, bridges, merged extensions, physical
//! names, targets, access and rules.

mod common;

use common::{SALES, SALES_INVOICING, all, json, manifest};
use zn_engine::check::{Severity, check, code};
use zn_engine::manifest::{FieldKind, Manifest};
use zn_engine::physical::{Catalog, FieldKey, ModelKey};
use zn_engine::registry::{Operation, Registry, Storage, active, install_set};
use zn_sql::Ident;

fn ident(s: &str) -> Ident {
    Ident::new(s).unwrap_or_else(|e| panic!("{s}: {e}"))
}

#[test]
fn fixtures_check_clean() {
    let findings = check(&all());
    assert!(findings.is_empty(), "{findings:#?}");
}

#[test]
fn modules_come_in_dependency_order() {
    let reg = common::registry();
    let names: Vec<&str> = reg.modules().iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["contacts", "invoicing", "sales", "sales_invoicing"]);
    // Input order does not matter.
    let mut reversed = all();
    reversed.reverse();
    let again = Registry::load(&reversed, &Catalog::default()).expect("loads");
    let names: Vec<&str> = again.modules().iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["contacts", "invoicing", "sales", "sales_invoicing"]);
    assert!(reg.module("sales_invoicing").is_some_and(|m| m.bridge));
    assert!(reg.module("crm").is_none());
    assert_eq!(reg.inactive_bridges(), [] as [String; 0]);
    assert_eq!(reg.warnings(), []);
}

#[test]
fn bridge_waits_for_its_dependencies() {
    let without_invoicing: Vec<_> = all()
        .into_iter()
        .filter(|m| m.module.name != "invoicing")
        .collect();
    let reg = Registry::load(&without_invoicing, &Catalog::default()).expect("loads");
    assert_eq!(reg.inactive_bridges(), ["sales_invoicing"]);
    assert!(reg.module("sales_invoicing").is_none());
    let order = reg.model("sales:order").expect("order");
    assert!(
        order.field("invoices").is_none(),
        "an inactive bridge adds nothing"
    );
    let warning = &reg.warnings()[0];
    assert_eq!(
        (warning.code, warning.severity, warning.pointer.as_str()),
        (code::BRIDGE_INACTIVE, Severity::Warning, "/module/bridge")
    );
}

#[test]
fn install_set_adds_dependencies_and_ready_bridges() {
    let available = all();
    let set: Vec<String> = install_set(&available, &["sales"]).into_iter().collect();
    assert_eq!(set, ["contacts", "sales"]);
    let set: Vec<String> = install_set(&available, &["sales", "invoicing"])
        .into_iter()
        .collect();
    assert_eq!(set, ["contacts", "invoicing", "sales", "sales_invoicing"]);
    assert!(install_set(&available, &["unknown"]).is_empty());
}

#[test]
fn extensions_merge_after_owner_fields_with_their_own_keys() {
    let reg = common::registry();
    let contact = reg.model("contacts:contact").expect("contact");
    assert_eq!(contact.table, ident("contacts_contact"));
    let names: Vec<&str> = contact.fields().iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names.first(), Some(&"name"));
    assert_eq!(&names[names.len() - 2..], ["orders", "sale_warning"]);
    let warning = contact.field("sale_warning").expect("extension field");
    assert_eq!(warning.key.declared_by, "sales");
    assert_eq!(warning.key.stable_id, 2);
    assert_eq!(warning.key.model, contact.key);
    assert_eq!(warning.origin.module, "sales");
    assert_eq!(warning.origin.pointer, "/extensions/0/fields/1");
    assert_eq!(warning.column(), Some(&ident("sale_warning")));
    let invoice = reg.model("invoicing:invoice").expect("invoice");
    let source = invoice.field("source_order").expect("bridge field");
    assert_eq!(
        source.target,
        reg.model("sales:order")
            .map(zn_engine::registry::Model::handle)
    );
}

#[test]
fn fields_resolve_to_storage_kind_and_target() {
    let reg = common::registry();
    let contact = reg.model("contacts:contact").expect("contact");
    let tag = reg.model("contacts:tag").expect("tag");
    let tags = contact.field("tags").expect("tags");
    assert_eq!(tags.storage, Storage::Link(ident("contacts_contact__tags")));
    assert_eq!(tags.column(), None);
    assert_eq!(tags.target, Some(tag.handle()));
    let employees = contact.field("employees").expect("employees");
    assert_eq!(employees.storage, Storage::Virtual);
    assert_eq!(employees.target, Some(contact.handle()));
    let score = contact.field("score").expect("score");
    assert_eq!(score.storage, Storage::Virtual, "computed on read");
    let order = reg.model("sales:order").expect("order");
    let total = order.field("total").expect("total");
    assert_eq!(total.column(), Some(&ident("total")), "stored compute");
    assert!(matches!(total.kind, FieldKind::Money { .. }));
    assert!(contact.field("name").is_some_and(|f| f.pii && f.required));
    assert!(contact.field("api_token").is_some_and(|f| f.secret));
    assert_eq!(
        reg.model_by_key(&ModelKey {
            module: "sales".into(),
            stable_id: 2
        })
        .map(|m| m.id.as_str()),
        Some("sales:order")
    );
    assert!(reg.get(order.handle()).is_some());
    assert_eq!(reg.models().len(), 6);
}

#[test]
fn catalog_names_survive_renames() {
    let mut manifests = all();
    // Rename the model and one field; the catalog keeps the installed names.
    let contacts = &mut manifests[0];
    contacts.models[1].id = "contacts:person".into();
    contacts.models[1].fields[1].name = "mail".into();
    for access in &mut contacts.access {
        if access.model == "contacts:contact" {
            access.model = "contacts:person".into();
        }
    }
    for rule in &mut contacts.rules {
        rule.model = "contacts:person".into();
    }
    contacts.models[1].fields[4].kind = FieldKind::Ref {
        target: "contacts:person".into(),
        on_delete: zn_engine::manifest::OnDelete::SetNull,
    };
    contacts.models[1].fields[5].kind = FieldKind::Children {
        target: "contacts:person".into(),
        inverse: "employer".into(),
    };
    contacts.models[1].capabilities.search = vec!["name".into(), "mail".into()];
    let raw = serde_json::to_string(&manifests).expect("serializes");
    let raw = raw.replace("\"contacts:contact\"", "\"contacts:person\"");
    let manifests: Vec<_> = serde_json::from_str::<Vec<serde_json::Value>>(&raw)
        .expect("json")
        .into_iter()
        .map(manifest)
        .collect();

    let key = ModelKey {
        module: "contacts".into(),
        stable_id: 2,
    };
    let mut catalog = Catalog::default();
    catalog.insert_table(key.clone(), ident("contacts_contact"));
    catalog.insert_column(
        FieldKey {
            model: key,
            declared_by: "contacts".into(),
            stable_id: 2,
        },
        ident("email"),
    );
    let reg = Registry::load(&manifests, &catalog).expect("loads");
    let person = reg.model("contacts:person").expect("renamed");
    assert_eq!(person.table, ident("contacts_contact"));
    assert_eq!(
        person.field("mail").and_then(|f| f.column()),
        Some(&ident("email"))
    );
    assert_eq!(
        person.field("tags").map(|f| f.storage.clone()),
        Some(Storage::Link(ident("contacts_contact__tags")))
    );
}

#[test]
fn access_and_rules_are_indexed_per_model() {
    let reg = common::registry();
    let contact = reg.model("contacts:contact").expect("contact");
    assert_eq!(contact.grants().len(), 2);
    assert_eq!(contact.rules().len(), 2);
    assert_eq!(contact.rules()[0].name, "own_company");
    assert_eq!(contact.rules()[0].roles, []);
    let user = reg.role_set(["contacts:user"]);
    assert!(contact.allows(&user, Operation::Read));
    assert!(!contact.allows(&user, Operation::Delete));
    let manager = reg.role_set(["sales:manager"]);
    assert!(
        contact.allows(&manager, Operation::Delete),
        "implied through contacts:manager"
    );
    let sales_user = reg.role("sales:user").expect("role");
    assert!(manager.contains(sales_user));
    assert!(!user.contains(sales_user));
    let nobody = reg.role_set(["gone:role"]);
    assert!(!contact.allows(&nobody, Operation::Read));
    let role = reg.role_at(sales_user).expect("role");
    assert_eq!(role.implies.len(), 1);
    assert_eq!(reg.roles().len(), 5);
    let labels: Vec<&str> = Operation::ALL.iter().map(|o| o.as_str()).collect();
    assert_eq!(labels, ["read", "create", "update", "delete"]);
}

fn bare(name: &str, depends: &[&str]) -> zn_engine::manifest::Manifest {
    manifest(
        serde_json::json!({"format": 1, "module": {"name": name, "version": "0.1.0",
        "framework": "^0.1", "label": "M", "summary": "M", "depends": depends}}),
    )
}

#[test]
fn each_cycle_is_reported_once_at_its_smallest_module() {
    // c -> a -> b -> c, and d <-> e; f only waits behind the first cycle.
    let manifests = [
        bare("b", &["c"]),
        bare("a", &["b"]),
        bare("c", &["a"]),
        bare("d", &["e"]),
        bare("e", &["d"]),
        bare("f", &["a"]),
    ];
    let found: Vec<_> = check(&manifests)
        .into_iter()
        .map(|f| (f.code, f.module, f.pointer, f.message))
        .collect();
    let cycle = |module: &str, text: &str| {
        (
            code::DEPENDENCY_CYCLE,
            module.to_owned(),
            "/module/depends/0".to_owned(),
            format!("dependency cycle: {text}"),
        )
    };
    assert_eq!(
        found,
        [cycle("a", "a -> b -> c -> a"), cycle("d", "d -> e -> d")]
    );
    let err = Registry::load(&manifests, &Catalog::default()).expect_err("cycles are errors");
    assert_eq!(err.len(), 2);
}

#[test]
fn role_cycles_are_reported_once() {
    let mut m = common::all_json();
    m[0]["roles"] = serde_json::json!([
        {"id": "contacts:user", "label": "U", "help": "U", "implies": ["contacts:clerk"]},
        {"id": "contacts:manager", "label": "M", "help": "M", "implies": ["contacts:user"]},
        {"id": "contacts:clerk", "label": "C", "help": "C", "implies": ["contacts:manager"]}
    ]);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let found: Vec<_> = check(&manifests)
        .into_iter()
        .map(|f| (f.code, f.pointer, f.message))
        .collect();
    let text = "roles imply each other in a cycle: \
                contacts:user -> contacts:clerk -> contacts:manager -> contacts:user";
    assert_eq!(
        found,
        [(
            code::ROLE_CYCLE,
            "/roles/0/implies/0".to_owned(),
            text.to_owned()
        )]
    );
}

#[test]
fn a_renamed_field_keeps_its_column_and_a_new_field_cannot_take_it() {
    let mut m = common::all_json();
    m[0]["models"][1]["fields"][1]["name"] = serde_json::json!("mail");
    m[0]["models"][1]["capabilities"]["search"] = serde_json::json!(["name", "mail"]);
    m[0]["models"][1]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("fields"))
        .push(
            serde_json::json!({"name": "email", "stable_id": 17, "label": "Email",
            "help": "New address", "type": {"kind": "email"}, "pii": true}),
        );
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let key = ModelKey {
        module: "contacts".into(),
        stable_id: 2,
    };
    let mut catalog = Catalog::default();
    catalog.insert_column(
        FieldKey {
            model: key,
            declared_by: "contacts".into(),
            stable_id: 2,
        },
        ident("email"),
    );
    let err = Registry::load(&manifests, &catalog).expect_err("collision");
    let found: Vec<_> = err.iter().map(|f| (f.code, f.pointer.as_str())).collect();
    assert_eq!(
        found,
        [(code::COLUMN_COLLISION, "/models/1/fields/16/name")]
    );
    assert!(Registry::load(&manifests, &Catalog::default()).is_ok());
}

// ── Which modules take part | #1083 ──

/// The names taking part, and per waiting bridge what it misses.
fn taking_part(manifests: &[Manifest]) -> (Vec<String>, Vec<(String, Vec<String>)>) {
    let now = active(manifests);
    let names = now.modules.iter().map(|m| m.module.name.clone());
    let waiting = now.waiting.iter().map(|w| {
        let missing = w.missing.iter().map(|&m| m.to_owned()).collect();
        (w.manifest.module.name.clone(), missing)
    });
    (names.collect(), waiting.collect())
}

/// The fixture modules without `left_out`, in reverse order.
fn installation(left_out: &[&str]) -> Vec<Manifest> {
    let mut modules = all();
    modules.retain(|m| !left_out.contains(&m.module.name.as_str()));
    modules.reverse();
    modules
}

#[test]
fn active_answers_as_the_registry_resolves() {
    let out: [&[&str]; 4] = [&[], &["invoicing"], &["sales"], &["invoicing", "sales"]];
    for left_out in out {
        let modules = installation(left_out);
        let reg = Registry::load(&modules, &Catalog::default()).expect("loads");
        let (names, waiting) = taking_part(&modules);
        let loaded: Vec<&str> = reg.modules().iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, loaded, "without {left_out:?}");
        let inactive: Vec<&str> = waiting.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(reg.inactive_bridges(), inactive, "without {left_out:?}");
        // Every module it misses is named, not only the first one found.
        for (_, missing) in &waiting {
            let mut missing: Vec<&str> = missing.iter().map(String::as_str).collect();
            missing.sort_unstable();
            assert_eq!(missing, left_out);
        }
    }
}

#[test]
fn a_bridge_on_a_waiting_bridge_waits_for_it_whatever_their_names() {
    // The one on top comes before and after the one it builds on, by name.
    for top in ["above", "upper"] {
        let mut modules = installation(&["invoicing"]);
        let mut over = manifest(json(SALES_INVOICING));
        over.module.name = top.to_owned();
        over.module.depends = vec!["sales_invoicing".to_owned()];
        over.models.clear();
        over.extensions.clear();
        modules.push(over);
        let (names, waiting) = taking_part(&modules);
        assert_eq!(names, ["contacts", "sales"]);
        let mut expected = vec![
            ("sales_invoicing".to_owned(), vec!["invoicing".to_owned()]),
            (top.to_owned(), vec!["sales_invoicing".to_owned()]),
        ];
        expected.sort();
        assert_eq!(waiting, expected);
    }
}

#[test]
fn a_plain_module_never_waits_and_a_repeated_name_counts_once() {
    // A missing dependency is the registry's error, never a reason to wait.
    let (names, waiting) = taking_part(&installation(&["contacts", "invoicing"]));
    assert_eq!(names, ["sales"]);
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].1, ["invoicing"]);
    let mut twice = installation(&[]);
    let mut again = manifest(json(SALES));
    again.module.version = "9.9.9".to_owned();
    twice.push(again);
    let now = active(&twice);
    let versions: Vec<&str> = now
        .modules
        .iter()
        .filter(|m| m.module.name == "sales")
        .map(|m| m.module.version.as_str())
        .collect();
    assert_eq!(versions.len(), 1);
    assert_ne!(versions, ["9.9.9"], "the first one is taken");
    assert_eq!(active(&[]).modules.len(), 0);
}
