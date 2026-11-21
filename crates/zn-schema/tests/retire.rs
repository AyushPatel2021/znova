//! Vanished models and fields: retired (soft drop) or refused until `zn rename` or `zn retire` decides.

#![cfg(test)]

mod common;

use serde_json::{Value, json};
use zn_engine::manifest::Manifest;
use zn_schema::{CatalogChange, Phase, Plan, PlanError, Retired, Risk, Stage, code};

use common::{codes, demo, field, field_key, has, in_stage, model, model_key, text, upgrade};

/// `demo:item` (stable id 1) with these fields, plus `demo:tag` (2) as a reference target.
fn item(fields: &Value, extra: &Value) -> Vec<Manifest> {
    demo(&json!([
        model("demo:item", 1, fields, extra),
        model("demo:tag", 2, &json!([text("name", 1)]), &json!({}))
    ]))
}

fn ok(before: &Value, after: &Value) -> Plan {
    upgrade(
        &item(before, &json!({})),
        &item(after, &json!({})),
        &Retired::default(),
    )
    .expect("upgrade plans")
}

fn refused(before: &Value, after: &Value) -> PlanError {
    upgrade(
        &item(before, &json!({})),
        &item(after, &json!({})),
        &Retired::default(),
    )
    .expect_err("refused")
}

fn reference(name: &str, id: u32, on_delete: &str) -> Value {
    field(
        name,
        id,
        &json!({"kind": "ref", "target": "demo:tag", "on_delete": on_delete}),
        &json!({}),
    )
}

#[test]
fn vanished_fields_are_retired_or_need_a_decision() {
    let phone = field(
        "phone",
        2,
        &json!({"kind": "phone"}),
        &json!({"pii": true, "required": true, "default": ""}),
    );
    let plan = ok(
        &json!([text("name", 1), phone.clone()]),
        &json!([text("name", 1)]),
    );
    assert!(has(&plan, "ALTER COLUMN \"phone\" DROP NOT NULL"));
    assert_eq!(
        plan.catalog,
        [CatalogChange::RetireField {
            field: field_key("demo", 1, "demo", 2)
        }]
    );

    let err = refused(
        &json!([text("name", 1), phone.clone()]),
        &json!([text("name", 1), text("mobile", 3)]),
    );
    assert_eq!(codes(&err), [code::RENAME_OR_RETIRE]);
    assert!(
        err.findings[0]
            .message
            .contains("is gone while mobile appeared")
    );

    let mut retired = Retired::default();
    retired.fields.insert(field_key("demo", 1, "demo", 2));
    let plan = upgrade(
        &item(&json!([text("name", 1), phone]), &json!({})),
        &item(&json!([text("name", 1), text("mobile", 3)]), &json!({})),
        &retired,
    )
    .expect("an explicit retirement settles it");
    assert!(plan.catalog.contains(&CatalogChange::RetireField {
        field: field_key("demo", 1, "demo", 2)
    }));
}

#[test]
fn retired_references_drop_their_foreign_keys_in_contract() {
    for on_delete in ["restrict", "cascade", "set_null"] {
        let plan = ok(
            &json!([text("name", 1), reference("owner", 2, on_delete)]),
            &json!([text("name", 1)]),
        );
        let drops = in_stage(&plan, Stage::DropForeignKey);
        assert_eq!(drops.len(), 1, "{on_delete}");
        assert_eq!((drops[0].phase, drops[0].risk), (Phase::Contract, Risk::R0));
        assert_eq!(
            drops[0].op.statements(),
            ["ALTER TABLE \"demo_item\" DROP CONSTRAINT \"demo_item__owner__fk\""]
        );
        assert_eq!(plan.warnings, [] as [zn_engine::check::Finding; 0]);
        assert!(!plan.script(Phase::Expand).contains("DROP CONSTRAINT"));
        assert!(
            plan.script(Phase::Contract)
                .contains("DROP CONSTRAINT \"demo_item__owner__fk\"")
        );
    }
}

#[test]
fn retired_link_fields_drop_both_link_keys() {
    let tags = field(
        "tags",
        2,
        &json!({"kind": "ref_many", "target": "demo:tag"}),
        &json!({}),
    );
    let plan = ok(&json!([text("name", 1), tags]), &json!([text("name", 1)]));
    let dropped: Vec<String> = in_stage(&plan, Stage::DropForeignKey)
        .iter()
        .flat_map(|s| s.op.statements())
        .collect();
    assert_eq!(
        dropped,
        [
            "ALTER TABLE \"demo_item__tags\" DROP CONSTRAINT \"demo_item__tags__source__fk\"",
            "ALTER TABLE \"demo_item__tags\" DROP CONSTRAINT \"demo_item__tags__target__fk\"",
        ]
    );
}

#[test]
fn retired_models_drop_the_foreign_keys_of_their_fields() {
    let before = demo(&json!([
        model(
            "demo:item",
            1,
            &json!([reference("tag", 1, "restrict")]),
            &json!({})
        ),
        model("demo:tag", 2, &json!([text("name", 1)]), &json!({}))
    ]));
    let after = demo(&json!([model(
        "demo:tag",
        2,
        &json!([text("name", 1)]),
        &json!({})
    )]));
    let plan = upgrade(&before, &after, &Retired::default()).expect("plans");
    assert_eq!(
        plan.catalog,
        [CatalogChange::RetireModel {
            model: model_key("demo", 1)
        }]
    );
    let drops = in_stage(&plan, Stage::DropForeignKey);
    assert_eq!(drops.len(), 1);
    assert_eq!(drops[0].subject, "demo:item.tag");
    assert!(has(
        &plan,
        "ALTER TABLE \"demo_item\" DROP CONSTRAINT \"demo_item__tag__fk\""
    ));
}

#[test]
fn a_live_reference_to_a_retired_model_is_refused() {
    let before = item(&json!([reference("owner", 1, "restrict")]), &json!({}));
    let mut retired = Retired::default();
    retired.models.insert(model_key("demo", 2));
    let after = demo(&json!([model(
        "demo:item",
        1,
        &json!([reference("owner", 1, "restrict")]),
        &json!({})
    )]));
    let err = upgrade(&before, &after, &retired).expect_err("refused");
    assert_eq!(codes(&err), [code::UNKNOWN_TARGET]);
    assert!(
        err.findings[0]
            .message
            .contains("refers to demo:tag, which is not installed")
    );
}

#[test]
fn vanished_models_are_retired_or_need_a_decision() {
    let before = item(&json!([]), &json!({}));
    let only_item = demo(&json!([model("demo:item", 1, &json!([]), &json!({}))]));
    let plan = upgrade(&before, &only_item, &Retired::default()).expect("plans");
    assert_eq!(
        plan.catalog,
        [CatalogChange::RetireModel {
            model: model_key("demo", 2)
        }]
    );
    assert!(plan.steps.is_empty(), "a retired table stays");

    let swapped = demo(&json!([
        model("demo:item", 1, &json!([]), &json!({})),
        model("demo:label", 3, &json!([]), &json!({}))
    ]));
    let err = upgrade(&before, &swapped, &Retired::default()).expect_err("refused");
    assert_eq!(codes(&err), [code::RENAME_OR_RETIRE]);
    assert_eq!(
        err.findings[0].fix.as_deref(),
        Some("run `zn rename demo:tag <new id>` if it was renamed, or `zn retire demo:tag`")
    );

    let mut retired = Retired::default();
    retired.models.insert(model_key("demo", 2));
    let plan = upgrade(&before, &swapped, &retired).expect("plans");
    assert!(plan.catalog.contains(&CatalogChange::RetireModel {
        model: model_key("demo", 2)
    }));
    assert!(has(&plan, "CREATE TABLE \"demo_label\""));
}

#[test]
fn retiring_a_field_without_storage_needs_no_ddl() {
    let lines = field(
        "lines",
        2,
        &json!({"kind": "children", "target": "demo:tag", "inverse": "item"}),
        &json!({"required": true}),
    );
    let plan = ok(&json!([text("name", 1), lines]), &json!([text("name", 1)]));
    assert_eq!(plan.steps, []);
    assert_eq!(
        plan.catalog,
        [CatalogChange::RetireField {
            field: field_key("demo", 1, "demo", 2)
        }]
    );
}

#[test]
fn invalid_installed_names_are_reported() {
    let mut installed = item(&json!([text("name", 1)]), &json!({}));
    installed[0].models[0].fields[0].name = "Name".into();
    let catalog = zn_engine::physical::Catalog::default();
    let target = item(&json!([text("name", 1)]), &json!({}));
    let err = common::run(&installed, &catalog, &target, &Retired::default()).expect_err("refused");
    assert_eq!(codes(&err), [code::INVALID_NAME]);
    assert!(err.findings[0].message.starts_with("installed field Name"));
}

#[test]
fn fields_without_storage_never_count_as_a_possible_rename() {
    let children = |name: &str, id: u32| {
        field(
            name,
            id,
            &json!({"kind": "children", "target": "demo:tag", "inverse": "item"}),
            &json!({}),
        )
    };
    // A storage-less field vanishes while a stored one appears: retired, no M010.
    let plan = ok(
        &json!([text("name", 1), children("lines", 2)]),
        &json!([text("name", 1), text("note", 3)]),
    );
    assert!(plan.catalog.contains(&CatalogChange::RetireField {
        field: field_key("demo", 1, "demo", 2)
    }));
    // A stored field vanishes while only a storage-less one appears: retired, no M010.
    let plan = ok(
        &json!([text("name", 1), text("note", 2)]),
        &json!([text("name", 1), children("lines", 3)]),
    );
    assert!(plan.catalog.contains(&CatalogChange::RetireField {
        field: field_key("demo", 1, "demo", 2)
    }));
}
