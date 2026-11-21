//! Shared helpers for the planner's integration tests.

#![cfg(test)]
#![allow(dead_code, reason = "each test crate uses a different subset")]

use serde_json::{Value, json};
use zn_engine::manifest::Manifest;
use zn_engine::physical::{Catalog, FieldKey, ModelKey};
use zn_schema::{CatalogChange, Plan, PlanError, PlanInput, Retired, plan};

/// A manifest for `module` with these models and extensions (JSON, defaults omitted).
pub fn manifest(module: &str, models: &Value, extensions: &Value) -> Manifest {
    serde_json::from_value(json!({
        "format": 1,
        "module": {"name": module, "version": "0.1.0", "framework": "^0.1", "label": module,
                   "summary": "test module", "depends": []},
        "models": models,
        "extensions": extensions,
    }))
    .expect("valid manifest")
}

/// One module `demo` holding `models`.
pub fn demo(models: &Value) -> Vec<Manifest> {
    vec![manifest("demo", models, &json!([]))]
}

/// A model with `fields`; `extra` keys are merged in (constraints, ...).
pub fn model(id: &str, stable_id: u32, fields: &Value, extra: &Value) -> Value {
    let mut model = json!({"id": id, "stable_id": stable_id, "label": id, "help": format!("{id} help"),
                           "fields": fields});
    if let (Some(target), Some(more)) = (model.as_object_mut(), extra.as_object()) {
        target.extend(more.clone());
    }
    model
}

/// A field of `kind` (`{"kind": ...}`); `extra` keys are merged in (required, default, ...).
pub fn field(name: &str, stable_id: u32, kind: &Value, extra: &Value) -> Value {
    let mut field = json!({"name": name, "stable_id": stable_id, "label": name, "help": format!("{name} help"),
                           "type": kind});
    if let (Some(target), Some(more)) = (field.as_object_mut(), extra.as_object()) {
        target.extend(more.clone());
    }
    field
}

pub fn text(name: &str, stable_id: u32) -> Value {
    field(
        name,
        stable_id,
        &json!({"kind": "text"}),
        &json!({"pii": false}),
    )
}

pub fn model_key(module: &str, stable_id: u32) -> ModelKey {
    ModelKey {
        module: module.into(),
        stable_id,
    }
}

pub fn field_key(module: &str, model: u32, declared_by: &str, stable_id: u32) -> FieldKey {
    FieldKey {
        model: model_key(module, model),
        declared_by: declared_by.into(),
        stable_id,
    }
}

pub fn run(
    installed: &[Manifest],
    catalog: &Catalog,
    target: &[Manifest],
    retired: &Retired,
) -> Result<Plan, PlanError> {
    plan(&PlanInput {
        installed,
        catalog,
        target,
        retired,
        app_role: &app_role(),
    })
}

/// The application role plans grant to: zn-testkit's `ZN_TEST_PG_APP`, `zn_app` by default
/// (`dev/initdb/01-roles.sql`).
pub fn app_role() -> zn_sql::ddl::AppRole {
    let name = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let ident = zn_sql::Ident::new(&name).expect("valid role name");
    zn_sql::ddl::AppRole::new(ident).expect("an application role")
}

/// Plans a fresh install of `target`.
pub fn fresh(target: &[Manifest]) -> Plan {
    run(&[], &Catalog::default(), target, &Retired::default()).expect("plan succeeds")
}

/// Installs `installed` (recording its catalog), then plans the upgrade to `target`.
pub fn upgrade(
    installed: &[Manifest],
    target: &[Manifest],
    retired: &Retired,
) -> Result<Plan, PlanError> {
    let catalog = catalog_after(&fresh(installed), &Catalog::default());
    run(installed, &catalog, target, retired)
}

/// The catalog once `plan` has run: its new tables and columns recorded.
pub fn catalog_after(plan: &Plan, base: &Catalog) -> Catalog {
    let mut catalog = base.clone();
    for change in &plan.catalog {
        match change {
            CatalogChange::AddTable { model, table } => {
                catalog.insert_table(model.clone(), table.clone());
            }
            CatalogChange::AddColumn { field, column } => {
                catalog.insert_column(field.clone(), column.clone());
            }
            _ => {}
        }
    }
    catalog
}

/// The codes of every error finding.
pub fn codes(error: &PlanError) -> Vec<&'static str> {
    error.errors().map(|f| f.code).collect()
}

/// Every statement of the plan, in order.
pub fn sql(plan: &Plan) -> Vec<String> {
    plan.steps.iter().flat_map(|s| s.op.statements()).collect()
}

/// Whether some statement contains `needle`.
pub fn has(plan: &Plan, needle: &str) -> bool {
    sql(plan).iter().any(|s| s.contains(needle))
}

pub fn fixtures_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// `tests/fixtures/<name>.json`: a list of manifests.
pub fn fixture(name: &str) -> Vec<Manifest> {
    let path = fixtures_dir().join(format!("{name}.json"));
    let text = std::fs::read_to_string(path).expect("fixture exists");
    serde_json::from_str(&text).expect("fixture is a list of manifests")
}

/// The retirements the upgrade fixture records: model `demo:old`, and the fields `phone` and
/// `origin` of `demo:entry`.
pub fn upgrade_retired() -> Retired {
    let mut retired = Retired::default();
    retired.models.insert(model_key("demo", 7));
    retired.fields.insert(field_key("demo", 2, "demo", 3));
    retired.fields.insert(field_key("demo", 2, "demo", 23));
    retired
}

/// The steps of a plan in `stage`.
pub fn in_stage(plan: &Plan, stage: zn_schema::Stage) -> Vec<&zn_schema::Step> {
    plan.steps.iter().filter(|s| s.stage == stage).collect()
}
