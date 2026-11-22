//! Files switched off in module.ts (`module.disabled`): what they defined is neither created nor
//! retired, its table, columns and data stay, the plan warns (`ZN-M011`) and reports a dev build.

#![cfg(test)]

mod common;

use serde_json::{Value, json};
use zn_engine::manifest::Manifest;
use zn_schema::{CatalogChange, Retired, code, installed_after};

use common::{catalog_after, fresh, manifest, model, run, text, upgrade};

fn item() -> Value {
    model("demo:item", 1, &json!([text("name", 1)]), &json!({}))
}

fn tag() -> Value {
    model("demo:tag", 2, &json!([text("label", 1)]), &json!({}))
}

fn disabling(mut m: Manifest, files: &[&str]) -> Manifest {
    m.module.disabled = files.iter().map(|f| (*f).to_owned()).collect();
    m
}

#[test]
fn a_disabled_model_keeps_its_table_and_warns() {
    let installed = [manifest("demo", &json!([item(), tag()]), &json!([]))];
    let removed = [manifest("demo", &json!([item()]), &json!([]))];
    let before = upgrade(&installed, &removed, &Retired::default()).expect("plans");
    assert!(
        before.catalog.contains(&CatalogChange::RetireModel {
            model: common::model_key("demo", 2)
        }),
        "without disabled the model is retired: {before:?}"
    );
    assert!(!before.has_disabled());

    let off = [disabling(removed[0].clone(), &["models/tag.ts"])];
    let plan = upgrade(&installed, &off, &Retired::default()).expect("plans");
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert!(plan.catalog.is_empty(), "{:?}", plan.catalog);
    assert_eq!(plan.warnings.len(), 1, "{:?}", plan.warnings);
    let warning = &plan.warnings[0];
    assert_eq!(warning.code, code::DISABLED_KEPT);
    assert!(!warning.is_error());
    assert_eq!(warning.module, "demo");
    assert!(warning.message.contains("model demo:tag (stable id 2)"));
    assert!(plan.has_disabled());
    assert_eq!(plan.disabled, ["demo"]);
}

#[test]
fn a_disabled_model_does_not_count_as_a_rename() {
    let installed = [manifest("demo", &json!([item(), tag()]), &json!([]))];
    let label = model("demo:label", 3, &json!([text("label", 1)]), &json!({}));
    let target = [disabling(
        manifest("demo", &json!([item(), label]), &json!([])),
        &["models/tag.ts"],
    )];
    let plan = upgrade(&installed, &target, &Retired::default()).expect("no rename is asked");
    assert!(
        !plan
            .catalog
            .iter()
            .any(|c| matches!(c, CatalogChange::RetireModel { .. }))
    );
    assert!(
        plan.catalog
            .iter()
            .any(|c| matches!(c, CatalogChange::AddTable { .. }))
    );
    assert!(plan.warnings.iter().any(|w| w.code == code::DISABLED_KEPT));
}

#[test]
fn a_disabled_extension_keeps_its_columns_and_warns() {
    let demo = manifest("demo", &json!([item()]), &json!([]));
    let ext = |fields: Value| {
        let extensions = if fields == json!([]) {
            json!([])
        } else {
            json!([{"target": "demo:item", "fields": fields}])
        };
        manifest("ext", &json!([]), &extensions)
    };
    let installed = [demo.clone(), ext(json!([text("note", 1), text("memo", 2)]))];
    let before = upgrade(
        &installed,
        &[demo.clone(), ext(json!([]))],
        &Retired::default(),
    )
    .expect("plans");
    let retired = before
        .catalog
        .iter()
        .filter(|c| matches!(c, CatalogChange::RetireField { .. }))
        .count();
    assert_eq!(retired, 2, "without disabled the fields are retired");

    let target = [demo, disabling(ext(json!([])), &["models/demo_item.ts"])];
    let plan = upgrade(&installed, &target, &Retired::default()).expect("plans");
    assert!(plan.catalog.is_empty(), "{:?}", plan.catalog);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let kept: Vec<_> = plan
        .warnings
        .iter()
        .filter(|w| w.code == code::DISABLED_KEPT && w.module == "ext")
        .map(|w| w.message.as_str())
        .collect();
    assert_eq!(kept.len(), 2, "{:?}", plan.warnings);
    assert!(kept.iter().any(|m| m.contains("field demo:item.note")));
    assert_eq!(plan.disabled, ["ext"]);
}

#[test]
fn a_disabled_logic_file_alone_is_still_a_dev_build() {
    let installed = [manifest("demo", &json!([item()]), &json!([]))];
    let target = [disabling(installed[0].clone(), &["logic/item.ts"])];
    let plan = upgrade(&installed, &target, &Retired::default()).expect("plans");
    assert!(plan.steps.is_empty() && plan.catalog.is_empty() && plan.warnings.is_empty());
    assert!(plan.has_disabled());
}

/// Installed (item, tag), a dev build with tag off is applied and recorded with `installed_after`,
/// then tag comes back with a field added meanwhile: only that field is planned.
#[test]
fn switching_a_model_back_on_plans_only_what_changed() {
    let installed = [manifest("demo", &json!([item(), tag()]), &json!([]))];
    let catalog = catalog_after(&fresh(&installed), &zn_engine::physical::Catalog::default());
    let dev = [disabling(
        manifest("demo", &json!([item()]), &json!([])),
        &["models/tag.ts"],
    )];
    let applied = run(&installed, &catalog, &dev, &Retired::default()).expect("dev plan");
    assert_eq!(applied.catalog, []);

    let record = installed_after(&installed, &dev);
    assert_eq!(
        record, installed,
        "the record keeps tag and clears disabled"
    );

    let edited = model(
        "demo:tag",
        2,
        &json!([text("label", 1), text("note", 2)]),
        &json!({}),
    );
    let back = [manifest("demo", &json!([item(), edited]), &json!([]))];
    let plan = run(&record, &catalog, &back, &Retired::default()).expect("plans");
    assert!(
        !plan
            .catalog
            .iter()
            .any(|c| matches!(c, CatalogChange::AddTable { .. })),
        "{:?}",
        plan.catalog
    );
    assert!(
        matches!(plan.catalog.as_slice(), [CatalogChange::AddColumn { field, .. }] if field.stable_id == 2),
        "{:?}",
        plan.catalog
    );
    assert!(plan.warnings.is_empty() && !plan.has_disabled());
    // A normal build is recorded as it is.
    assert_eq!(installed_after(&record, &back), back);
}

#[test]
fn an_extension_switched_back_on_is_not_added_twice() {
    let demo = manifest("demo", &json!([item()]), &json!([]));
    let ext = manifest(
        "ext",
        &json!([]),
        &json!([{"target": "demo:item", "fields": [text("note", 1)]}]),
    );
    let installed = [demo.clone(), ext.clone()];
    let catalog = catalog_after(&fresh(&installed), &zn_engine::physical::Catalog::default());
    let dev = [
        demo.clone(),
        disabling(
            manifest("ext", &json!([]), &json!([])),
            &["models/demo_item.ts"],
        ),
    ];
    let record = installed_after(&installed, &dev);
    assert_eq!(record, installed);
    let plan = run(&record, &catalog, &installed, &Retired::default()).expect("plans");
    assert!(plan.steps.is_empty() && plan.catalog.is_empty(), "{plan:?}");
}

#[test]
fn a_dev_build_of_a_module_installed_for_the_first_time_records_nothing_extra() {
    let target = [disabling(
        manifest("demo", &json!([item()]), &json!([])),
        &["models/tag.ts"],
    )];
    let record = installed_after(&[], &target);
    assert_eq!(record, [manifest("demo", &json!([item()]), &json!([]))]);
}

/// The owner renames `demo:item` to `demo:article` (same stable id) while the extending module has its
/// file off (renamed along to `models/demo_article.ts`): the kept extension follows the owner's stable
/// key, is rewritten to the current id, and the next plan from the record is not refused.
#[test]
fn a_kept_extension_follows_an_owner_rename() {
    let ext = |target: &str, on: bool| {
        let extensions = if on {
            json!([{"target": target, "fields": [text("note", 1)]}])
        } else {
            json!([])
        };
        manifest("ext", &json!([]), &extensions)
    };
    let demo = manifest("demo", &json!([item()]), &json!([]));
    let article = manifest(
        "demo",
        &json!([model(
            "demo:article",
            1,
            &json!([text("name", 1)]),
            &json!({})
        )]),
        &json!([]),
    );
    let installed = [demo, ext("demo:item", true)];
    let catalog = catalog_after(&fresh(&installed), &zn_engine::physical::Catalog::default());
    let dev = [
        article.clone(),
        disabling(ext("demo:article", false), &["models/demo_article.ts"]),
    ];
    let plan = run(&installed, &catalog, &dev, &Retired::default()).expect("dev plan");
    assert!(
        !plan
            .catalog
            .iter()
            .any(|c| matches!(c, CatalogChange::RetireField { .. })),
        "{:?}",
        plan.catalog
    );
    let record = installed_after(&installed, &dev);
    let kept: Vec<&str> = record[1]
        .extensions
        .iter()
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(
        kept,
        ["demo:article"],
        "rewritten to the owner's current id"
    );
    let back = [article, ext("demo:article", true)];
    let next = run(&record, &catalog, &back, &Retired::default()).expect("not refused");
    assert!(next.steps.is_empty() && next.catalog.is_empty(), "{next:?}");
}
