//! Planning an upgrade from installed manifests: each change and the step or refusal it yields.

#![cfg(test)]

mod common;

use serde_json::{Value, json};
use zn_engine::manifest::Manifest;
use zn_schema::{CatalogChange, Phase, Plan, PlanError, Retired, Risk, Stage, code};

use common::{codes, demo, field, field_key, has, model, model_key, text, upgrade};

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

fn string(name: &str, id: u32, max: Option<u32>) -> Value {
    let kind = max.map_or_else(
        || json!({"kind": "string"}),
        |m| json!({"kind": "string", "max": m}),
    );
    field(name, id, &kind, &json!({"pii": false}))
}

fn reference(name: &str, id: u32, on_delete: &str) -> Value {
    field(
        name,
        id,
        &json!({"kind": "ref", "target": "demo:tag", "on_delete": on_delete}),
        &json!({}),
    )
}

fn stages(plan: &Plan) -> Vec<(Stage, Risk)> {
    plan.steps.iter().map(|s| (s.stage, s.risk)).collect()
}

#[test]
fn no_change_is_an_empty_plan() {
    let plan = ok(&json!([text("name", 1)]), &json!([text("name", 1)]));
    assert!(plan.steps.is_empty() && plan.catalog.is_empty());
    assert_eq!(plan.risk(), Risk::R0);
}

#[test]
fn renames_change_only_the_catalog() {
    let before = item(&json!([text("notes", 1)]), &json!({}));
    let mut after = item(&json!([text("description", 1)]), &json!({}));
    after[0].models[0].fields[0].help = "notes help".into();
    after[0].models[0].id = "demo:entry".into();
    let plan = upgrade(&before, &after, &Retired::default()).expect("plans");
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.catalog,
        [
            CatalogChange::RenameModel {
                model: model_key("demo", 1),
                from: "demo:item".into(),
                to: "demo:entry".into()
            },
            CatalogChange::RenameField {
                field: field_key("demo", 1, "demo", 1),
                from: "notes".into(),
                to: "description".into()
            },
        ]
    );
}

#[test]
fn renamed_fields_keep_their_column_for_later_changes() {
    let mut after = string("title", 1, Some(20));
    after["help"] = json!("New help");
    let plan = ok(&json!([string("name", 1, Some(10))]), &json!([after]));
    assert!(has(&plan, "CHECK (char_length(\"name\") <= 20)"));
    assert!(has(
        &plan,
        "COMMENT ON COLUMN \"demo_item\".\"name\" IS E'New help'"
    ));
}

#[test]
fn new_fields_on_existing_tables() {
    let plan = ok(
        &json!([text("name", 1)]),
        &json!([
            text("name", 1),
            field(
                "rating",
                2,
                &json!({"kind": "int"}),
                &json!({"required": true, "default": 3, "index": true})
            ),
            reference("owner", 3, "set_null"),
            field(
                "kind",
                4,
                &json!({"kind": "enum", "values": [{"key": "a", "label": "A"}]}),
                &json!({})
            )
        ]),
    );
    assert!(has(
        &plan,
        "ADD COLUMN \"rating\" bigint NOT NULL DEFAULT 3"
    ));
    assert!(has(&plan, "ADD COLUMN \"owner\" bigint"));
    let risky: Vec<_> = plan
        .steps
        .iter()
        .filter(|s| s.risk == Risk::R1)
        .map(|s| s.stage)
        .collect();
    assert_eq!(
        risky,
        [Stage::Validate, Stage::Validate, Stage::Index, Stage::Index]
    );
    assert_eq!(plan.risk(), Risk::R1);
}

#[test]
fn required_without_default_or_turning_required() {
    let err = refused(
        &json!([]),
        &json!([field(
            "rating",
            2,
            &json!({"kind": "int"}),
            &json!({"required": true})
        )]),
    );
    assert_eq!(codes(&err), [code::REQUIRED_NEEDS_DEFAULT]);
    let err = refused(
        &json!([text("name", 1)]),
        &json!([field(
            "name",
            1,
            &json!({"kind": "text"}),
            &json!({"pii": false, "required": true})
        )]),
    );
    assert_eq!(codes(&err), [code::REQUIRED_NEEDS_DEFAULT]);
    assert_eq!(err.findings[0].pointer, "/models/0/fields/0/required");
}

#[test]
fn relaxing_required_and_changing_defaults() {
    let before = field(
        "prio",
        1,
        &json!({"kind": "int"}),
        &json!({"required": true, "default": 0}),
    );
    let plan = ok(
        &json!([before]),
        &json!([field(
            "prio",
            1,
            &json!({"kind": "int"}),
            &json!({"default": 1})
        )]),
    );
    assert!(has(&plan, "ALTER COLUMN \"prio\" DROP NOT NULL"));
    assert!(has(&plan, "ALTER COLUMN \"prio\" SET DEFAULT 1"));
    let plan = ok(
        &json!([field(
            "prio",
            1,
            &json!({"kind": "int"}),
            &json!({"default": 1})
        )]),
        &json!([field("prio", 1, &json!({"kind": "int"}), &json!({}))]),
    );
    assert!(has(&plan, "ALTER COLUMN \"prio\" DROP DEFAULT"));
    // The old release still inserts relying on the default: removing it waits for the contract phase.
    assert_eq!(stages(&plan), [(Stage::DropDefault, Risk::R0)]);
    assert_eq!(plan.steps[0].phase, Phase::Contract);
    assert!(!plan.script(Phase::Expand).contains("DROP DEFAULT"));
}

#[test]
fn kind_and_storage_changes_are_refused() {
    let cases = [
        (
            text("a", 1),
            field("a", 1, &json!({"kind": "int"}), &json!({})),
        ),
        (
            field(
                "d",
                1,
                &json!({"kind": "decimal", "precision": 5, "scale": 2}),
                &json!({}),
            ),
            field(
                "d",
                1,
                &json!({"kind": "decimal", "precision": 6, "scale": 2}),
                &json!({}),
            ),
        ),
        (
            reference("r", 1, "restrict"),
            field(
                "r",
                1,
                &json!({"kind": "ref", "target": "demo:item"}),
                &json!({}),
            ),
        ),
        (
            field(
                "m",
                1,
                &json!({"kind": "ref_many", "target": "demo:tag"}),
                &json!({}),
            ),
            field(
                "m",
                1,
                &json!({"kind": "ref_many", "target": "demo:item"}),
                &json!({}),
            ),
        ),
        (
            field(
                "c",
                1,
                &json!({"kind": "int"}),
                &json!({"compute": {"function": "f", "depends": []}}),
            ),
            field(
                "c",
                1,
                &json!({"kind": "int"}),
                &json!({"compute": {"function": "f", "depends": [], "store": true}}),
            ),
        ),
    ];
    for (before, after) in cases {
        let err = refused(&json!([before]), &json!([after]));
        assert_eq!(codes(&err), [code::KIND_CHANGED], "{after}");
    }
}

#[test]
fn changes_without_storage_are_free() {
    let children = |inverse: &str| {
        field(
            "lines",
            1,
            &json!({"kind": "children", "target": "demo:tag", "inverse": inverse}),
            &json!({}),
        )
    };
    let plan = ok(&json!([children("item")]), &json!([children("owner")]));
    assert_eq!(plan.steps, [] as [zn_schema::Step; 0]);
    let money = |c: &str| {
        field(
            "amount",
            1,
            &json!({"kind": "money", "currency": c}),
            &json!({}),
        )
    };
    assert_eq!(
        ok(&json!([money("a")]), &json!([money("b")])).steps,
        [] as [zn_schema::Step; 0]
    );
}

#[test]
fn string_max_rules() {
    let plan = ok(
        &json!([string("s", 1, Some(10))]),
        &json!([string("s", 1, Some(20))]),
    );
    assert_eq!(
        stages(&plan),
        [(Stage::Check, Risk::R0), (Stage::Validate, Risk::R1)]
    );
    assert!(has(
        &plan,
        "DROP CONSTRAINT IF EXISTS \"demo_item__s__ck\", ADD CONSTRAINT"
    ));
    let plan = ok(
        &json!([string("s", 1, Some(10))]),
        &json!([string("s", 1, None)]),
    );
    assert!(has(
        &plan,
        "ALTER TABLE \"demo_item\" DROP CONSTRAINT \"demo_item__s__ck\""
    ));
    assert_eq!(
        ok(
            &json!([string("s", 1, Some(10))]),
            &json!([string("s", 1, Some(10))])
        )
        .steps,
        [] as [zn_schema::Step; 0]
    );
    for (was, now) in [(None, Some(5)), (Some(10), Some(5))] {
        let err = refused(&json!([string("s", 1, was)]), &json!([string("s", 1, now)]));
        assert_eq!(codes(&err), [code::STRING_MAX_TIGHTENED]);
    }
}

#[test]
fn enum_key_rules() {
    let kind = |keys: &[&str]| {
        let values: Vec<Value> = keys.iter().map(|k| json!({"key": k, "label": k})).collect();
        field(
            "kind",
            1,
            &json!({"kind": "enum", "values": values}),
            &json!({}),
        )
    };
    let plan = ok(
        &json!([kind(&["a", "b"])]),
        &json!([kind(&["a", "b", "c"])]),
    );
    assert!(has(
        &plan,
        "CHECK (\"kind\" IN (E'a', E'b', E'c')) NOT VALID"
    ));
    assert_eq!(
        ok(&json!([kind(&["a", "b"])]), &json!([kind(&["b", "a"])])).steps,
        [] as [zn_schema::Step; 0]
    );
    let err = refused(&json!([kind(&["a", "b"])]), &json!([kind(&["a"])]));
    assert_eq!(codes(&err), [code::ENUM_KEYS_REMOVED]);
    assert!(err.findings[0].message.contains("removes enum keys b"));
}

#[test]
fn on_delete_changes_replace_the_foreign_key() {
    let plan = ok(
        &json!([reference("owner", 1, "restrict")]),
        &json!([reference("owner", 1, "cascade")]),
    );
    assert!(has(
        &plan,
        "DROP CONSTRAINT IF EXISTS \"demo_item__owner__fk\", ADD CONSTRAINT \"demo_item__owner__fk\""
    ));
    assert!(has(&plan, "ON DELETE CASCADE NOT VALID"));
    assert_eq!(
        stages(&plan),
        [(Stage::ForeignKey, Risk::R0), (Stage::Validate, Risk::R1)]
    );
}

#[test]
fn index_flag_on_and_off() {
    let indexed = |on: bool| {
        field(
            "email",
            1,
            &json!({"kind": "email"}),
            &json!({"pii": true, "index": on}),
        )
    };
    let plan = ok(&json!([indexed(false)]), &json!([indexed(true)]));
    assert_eq!(stages(&plan), [(Stage::Index, Risk::R1)]);
    let plan = ok(&json!([indexed(true)]), &json!([indexed(false)]));
    assert!(has(
        &plan,
        "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__email__ix\""
    ));
    assert_eq!(plan.steps[0].phase, Phase::Contract);
    // A reference is always indexed, so its index flag changes nothing.
    let flagged = |on: bool| {
        field(
            "owner",
            1,
            &json!({"kind": "ref", "target": "demo:tag"}),
            &json!({"index": on}),
        )
    };
    assert_eq!(
        ok(&json!([flagged(false)]), &json!([flagged(true)])).steps,
        [] as [zn_schema::Step; 0]
    );
}

#[test]
fn help_changes_update_comments() {
    let mut before = item(
        &json!([field(
            "tags",
            1,
            &json!({"kind": "ref_many", "target": "demo:tag"}),
            &json!({})
        )]),
        &json!({}),
    );
    let mut after = before.clone();
    after[0].models[0].help = "New model help".into();
    after[0].models[0].fields[0].help = "New link help".into();
    let plan = upgrade(&before, &after, &Retired::default()).expect("plans");
    assert!(has(
        &plan,
        "COMMENT ON TABLE \"demo_item\" IS E'New model help'"
    ));
    assert!(has(
        &plan,
        "COMMENT ON TABLE \"demo_item__tags\" IS E'New link help'"
    ));
    before[0].models[0].fields.clear();
    after = before.clone();
    after[0].models[0].help = String::new();
    assert_eq!(
        upgrade(&before, &after, &Retired::default())
            .expect("plans")
            .steps,
        [] as [zn_schema::Step; 0]
    );
}

#[test]
fn unique_constraint_changes() {
    let unique = |name: &str, fields: &[&str]| json!({"constraints": [{"kind": "unique", "name": name, "fields": fields, "message": "m"}]});
    let fields = json!([text("a", 1), text("b", 2)]);
    let plan = upgrade(
        &item(&fields, &unique("x", &["a"])),
        &item(&fields, &unique("y", &["a"])),
        &Retired::default(),
    )
    .expect("plans");
    assert!(has(
        &plan,
        "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__y__uq\""
    ));
    assert!(has(
        &plan,
        "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__x__uq\""
    ));
    assert_eq!(plan.steps.last().map(|s| s.phase), Some(Phase::Contract));
    let err = upgrade(
        &item(&fields, &unique("x", &["a"])),
        &item(&fields, &unique("x", &["b"])),
        &Retired::default(),
    )
    .expect_err("refused");
    assert_eq!(codes(&err), [code::UNIQUE_CHANGED]);
    // A renamed field keeps its column, so the constraint has not changed.
    let renamed = json!([text("c", 1), text("b", 2)]);
    let plan = upgrade(
        &item(&fields, &unique("x", &["a"])),
        &item(&renamed, &unique("x", &["c"])),
        &Retired::default(),
    )
    .expect("plans");
    assert!(
        !plan
            .steps
            .iter()
            .any(|s| matches!(s.stage, Stage::Index | Stage::DropIndex)),
        "{:?}",
        plan.steps
    );
}
