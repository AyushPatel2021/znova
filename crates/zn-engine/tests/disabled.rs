//! Files switched off in module.ts (`module.disabled`): a reference to a model whose file is off is
//! `ZN-E184`, a malformed or inconsistent entry is `ZN-E185`, a function that lived in a disabled logic
//! file is `ZN-E176` with a fix naming the disabled files, and every dev build warns with `ZN-E186`.

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{Finding, Severity, check, code};
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;

const CONTACTS: usize = 0;
const SALES: usize = 1;

fn run(m: Vec<Json>) -> Vec<Finding> {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
}

fn codes(findings: &[Finding]) -> Vec<(&'static str, String, String)> {
    findings
        .iter()
        .map(|f| (f.code, f.module.clone(), f.pointer.clone()))
        .collect()
}

/// The fixtures with `contacts:tag` (its `models/tag.ts`) switched off.
fn tag_disabled() -> Vec<Json> {
    let mut m = all_json();
    let tag = take_model(&mut m[CONTACTS], 0);
    assert_eq!(tag["id"], "contacts:tag");
    m[CONTACTS]["module"]["disabled"] = json!(["models/tag.ts"]);
    m
}

/// Removes and returns model `index` of `manifest`, as switching its file off does.
fn take_model(manifest: &mut Json, index: usize) -> Json {
    let Some(models) = manifest["models"].as_array_mut() else {
        panic!("the manifest has no models");
    };
    models.remove(index)
}

#[test]
fn references_to_a_disabled_model_say_so() {
    let found = run(tag_disabled());
    let disabled: Vec<_> = found
        .iter()
        .filter(|f| f.code == code::DISABLED_MODEL)
        .collect();
    let pointers: Vec<_> = disabled.iter().map(|f| f.pointer.as_str()).collect();
    assert_eq!(
        pointers,
        [
            "/access/2/model",
            "/access/3/model",
            "/models/0/fields/6/type/target"
        ],
        "{found:#?}"
    );
    let first = disabled[0];
    assert!(first.message.contains("contacts disables models/tag.ts"));
    assert!(
        first
            .fix
            .as_deref()
            .is_some_and(|f| f.contains("take models/tag.ts off disabled"))
    );
    // The clear code replaces the generic ones: no unknown-model finding for the same references.
    assert!(
        !found.iter().any(
            |f| [code::UNKNOWN_TARGET, code::ACCESS_MODEL, code::RULE_MODEL].contains(&f.code)
        ),
        "{found:#?}"
    );
    assert!(
        found
            .iter()
            .any(|f| f.code == code::DEV_BUILD && f.severity == Severity::Warning)
    );
}

#[test]
fn an_extension_of_a_disabled_model_says_so() {
    let mut m = all_json();
    let lines = take_model(&mut m[SALES], 2);
    assert_eq!(lines["id"], "sales:order_line");
    m[SALES]["module"]["disabled"] = json!(["models/order_line.ts"]);
    // sales_invoicing extends sales:order; point it at the disabled model instead.
    m[3]["extensions"][0]["target"] = json!("sales:order_line");
    let found: Vec<_> = codes(&run(m))
        .into_iter()
        .filter(|(c, _, _)| *c == code::DISABLED_MODEL)
        .map(|(_, module, pointer)| format!("{module}{pointer}"))
        .collect();
    assert_eq!(
        found,
        [
            "sales/access/2/model",
            "sales/models/1/fields/6/type/target",
            "sales_invoicing/extensions/0/target"
        ]
    );
}

#[test]
fn disabled_entries_are_well_formed_sorted_and_unloaded() {
    let mut m = all_json();
    m[CONTACTS]["module"]["disabled"] = json!([
        "views/contact.ts",
        "models/tag.ts",
        "models/contact.ts",
        "models/contact.ts",
        "logic/contact.ts",
        "models/Bad.ts",
        "models/../x.ts"
    ]);
    let found = run(m);
    let entries: Vec<_> = codes(&found)
        .into_iter()
        .filter(|(c, _, _)| *c == code::DISABLED_ENTRY)
        .map(|(_, _, p)| p)
        .collect();
    assert_eq!(
        entries,
        [
            "/logic/files/0/path",
            "/models/0",
            "/models/1",
            "/module/disabled/0",
            "/module/disabled/1",
            "/module/disabled/2",
            "/module/disabled/3",
            "/module/disabled/4",
            "/module/disabled/5",
            "/module/disabled/6",
        ],
        "{found:#?}"
    );
}

#[test]
fn a_function_of_a_disabled_logic_file_is_not_exported() {
    let mut m = all_json();
    let sales = &mut m[SALES];
    sales["module"]["disabled"] = json!(["logic/total.ts"]);
    sales["logic"]["exports"] = json!(["confirmOrders", "today", "withinCredit"]);
    let found = run(m);
    let missing: Vec<_> = found
        .iter()
        .filter(|f| f.code == code::NOT_EXPORTED)
        .collect();
    assert_eq!(missing.len(), 1, "{found:#?}");
    assert!(
        missing[0].fix.as_deref().is_some_and(
            |f| f.ends_with("or take its file off module.ts disabled (now: logic/total.ts)")
        ),
        "{missing:#?}"
    );
}

#[test]
fn the_registry_surfaces_a_dev_build() {
    let clean = Registry::load(
        &all_json().into_iter().map(manifest).collect::<Vec<_>>(),
        &Catalog::default(),
    )
    .expect("fixtures load");
    assert!(!clean.has_disabled());
    let mut m = all_json();
    m[SALES]["module"]["disabled"] = json!(["logic/total.ts"]);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let dev = Registry::load(&manifests, &Catalog::default()).expect("a dev build still loads");
    assert!(dev.has_disabled());
    assert_eq!(
        dev.module("sales").map(|s| s.disabled.clone()),
        Some(vec!["logic/total.ts".to_owned()])
    );
    assert!(dev.warnings().iter().any(|w| w.code == code::DEV_BUILD));
}

#[test]
fn a_disabled_model_outside_depends_is_an_unknown_model_first() {
    let mut m = all_json();
    take_model(&mut m[SALES], 2);
    m[SALES]["module"]["disabled"] = json!(["models/order_line.ts"]);
    // invoicing depends on contacts only: adding sales to depends is the first fix, not re-enabling.
    m[2]["models"][0]["fields"][1]["type"]["target"] = json!("sales:order_line");
    let found = codes(&run(m));
    assert!(
        found.contains(&(
            code::UNKNOWN_TARGET,
            "invoicing".into(),
            "/models/0/fields/1/type/target".into()
        )),
        "{found:#?}"
    );
    assert!(
        !found
            .iter()
            .any(|(c, m, _)| *c == code::DISABLED_MODEL && m == "invoicing")
    );
}

/// A reference to a disabled model is broken, so the installation never loads (see
/// `broken_segments_never_load` in `findings.rs`).
#[test]
fn a_disabled_target_never_loads() {
    let manifests: Vec<_> = tag_disabled().into_iter().map(manifest).collect();
    let found = Registry::load(&manifests, &Catalog::default()).expect_err("refused");
    assert!(found.iter().any(|f| f.code == code::DISABLED_MODEL));
}

/// A disabled view (`views/<name>.vue`, docs/decisions.md 4.2 part 11.3) is an entry the build
/// accepts and writes no view for, so a manifest that still holds the view's id is `ZN-E185` at the
/// view; a view entry of another form is `ZN-E185` at the entry.
#[test]
fn a_disabled_view_is_listed_and_never_in_views() {
    let entries = |m: Vec<Json>| -> Vec<String> {
        codes(&run(m))
            .into_iter()
            .filter(|(c, _, _)| *c == code::DISABLED_ENTRY)
            .map(|(_, module, pointer)| format!("{module}{pointer}"))
            .collect()
    };
    let generated = format!("a{}_search", "b".repeat(62));
    let mut listed = all_json();
    listed[SALES]["module"]["disabled"] =
        json!([format!("views/{generated}.vue"), "views/order_board.vue"]);
    assert_eq!(entries(listed.clone()), Vec::<String>::new());
    listed[SALES]["views"] = json!([
        {"id": "sales:order_board", "kind": "board", "model": "sales:order"},
        {"id": "sales:order_list", "kind": "list", "model": "sales:order"}
    ]);
    assert_eq!(entries(listed), ["sales/views/0"]);
    let mut malformed = all_json();
    malformed[SALES]["module"]["disabled"] = json!([
        format!("views/{}.vue", "b".repeat(64)),
        "views/Board.vue",
        "views/board.ts",
        "views/nested/board.vue"
    ]);
    assert_eq!(
        entries(malformed),
        [
            "sales/module/disabled/0",
            "sales/module/disabled/1",
            "sales/module/disabled/2",
            "sales/module/disabled/3"
        ]
    );
}

/// A disabled patch file (`views/<name>.vue` whose root is `<patch>`, docs/decisions.md 4.4 part 1)
/// is listed as a disabled view is and writes no entry, so a manifest that still holds the patch's
/// id is `ZN-E185` at the patch.
#[test]
fn a_disabled_patch_file_is_listed_and_never_in_view_patches() {
    let entries = |m: Vec<Json>| -> Vec<String> {
        codes(&run(m))
            .into_iter()
            .filter(|(c, _, _)| *c == code::DISABLED_ENTRY)
            .map(|(_, module, pointer)| format!("{module}{pointer}"))
            .collect()
    };
    let mut listed = all_json();
    listed[SALES]["module"]["disabled"] = json!(["views/order_form_more.vue"]);
    assert_eq!(entries(listed.clone()), Vec::<String>::new());
    let patch = |id: &str| {
        json!({"id": id, "view": "sales:order_form", "line": 1,
               "ops": [{"op": "remove", "target": "customer", "line": 2}]})
    };
    listed[SALES]["view_patches"] = json!([
        patch("sales:order_form_less"),
        patch("sales:order_form_more")
    ]);
    assert_eq!(entries(listed), ["sales/view_patches/1"]);
}
