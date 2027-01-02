//! Planning an upgrade from installed manifests: each change and the step or refusal it yields.

#![cfg(test)]

mod common;

use serde_json::{Value, json};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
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

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

fn file(name: &str, id: u32, extra: &Value) -> Value {
    field(name, id, &json!({"kind": "file"}), extra)
}

/// `item(fields)` installed as a planner from before file references left it: the file field of
/// stable id 2 in its `jsonb` handle named `handle`.
fn with_handle(fields: &Value, handle: &str) -> (Vec<Manifest>, zn_engine::physical::Catalog) {
    let installed = item(fields, &json!({}));
    let mut catalog = common::catalog_after(
        &common::fresh(&installed),
        &zn_engine::physical::Catalog::default(),
    );
    catalog.insert_column(
        field_key("demo", 1, "demo", 2),
        zn_sql::Ident::new(handle).expect("a name"),
    );
    (installed, catalog)
}

#[test]
fn a_new_file_field_references_its_file_row_with_an_index() {
    let plan = ok(
        &json!([text("name", 1)]),
        &json!([text("name", 1), file("photo", 2, &json!({}))]),
    );
    for statement in [
        "ALTER TABLE \"demo_item\" ADD COLUMN \"photo__file\" bigint",
        "ADD CONSTRAINT \"demo_item__photo__file__fk\" FOREIGN KEY (\"tenant_id\", \"photo__file\") \
         REFERENCES \"zn_file\" (\"tenant_id\", \"id\") ON DELETE RESTRICT NOT VALID",
        "VALIDATE CONSTRAINT \"demo_item__photo__file__fk\"",
        "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__photo__file__ix\" ON \"demo_item\" \
         (\"tenant_id\", \"photo__file\")",
    ] {
        assert!(
            has(&plan, statement),
            "{statement}: {:#?}",
            common::sql(&plan)
        );
    }
    assert_eq!(
        plan.catalog,
        [CatalogChange::AddColumn {
            field: field_key("demo", 1, "demo", 2),
            column: zn_sql::Ident::new("photo__file").expect("a name"),
        }]
    );
}

#[test]
fn a_file_field_still_in_its_handle_moves_to_a_reference_once() {
    let fields = json!([text("name", 1), file("photo", 2, &json!({}))]);
    let (installed, catalog) = with_handle(&fields, "photo");
    let plan = common::run(&installed, &catalog, &installed, &Retired::default()).expect("plans");
    let reference = zn_sql::Ident::new("photo__file").expect("a name");
    assert_eq!(
        plan.catalog,
        [CatalogChange::AddColumn {
            field: field_key("demo", 1, "demo", 2),
            column: reference.clone(),
        }]
    );
    assert_eq!(
        common::sql(&plan),
        [
            "ALTER TABLE \"demo_item\" ADD COLUMN \"photo__file\" bigint",
            "COMMENT ON COLUMN \"demo_item\".\"photo\" IS E'retired: the empty handle of \
             demo:item.photo, now photo__file'",
            "COMMENT ON COLUMN \"demo_item\".\"photo__file\" IS E'photo help'",
            "ALTER TABLE \"demo_item\" ADD CONSTRAINT \"demo_item__photo__file__fk\" FOREIGN KEY \
             (\"tenant_id\", \"photo__file\") REFERENCES \"zn_file\" (\"tenant_id\", \"id\") ON DELETE \
             RESTRICT NOT VALID",
            "ALTER TABLE \"demo_item\" VALIDATE CONSTRAINT \"demo_item__photo__file__fk\"",
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__photo__file__ix\" ON \"demo_item\" \
             (\"tenant_id\", \"photo__file\")",
        ]
    );
    // Expand only, nothing rewritten: the handle stays (never read again) and nothing is dropped;
    // the key's validation and the index build read the rows, as for any new reference.
    assert_eq!(plan.risk(), Risk::R1);
    assert!(plan.steps.iter().all(|s| s.stage.phase() == Phase::Expand));
    // The next plan finds the reference in the catalog: nothing more to do.
    let after = common::catalog_after(&plan, &catalog);
    let again = common::run(&installed, &after, &installed, &Retired::default()).expect("plans");
    assert!(
        again.steps.is_empty() && again.catalog.is_empty(),
        "{:?}",
        again.steps
    );
}

#[test]
fn a_required_handle_drops_not_null_and_a_renamed_one_moves_under_the_new_name() {
    let required = json!([
        text("name", 1),
        file("photo", 2, &json!({"required": true}))
    ]);
    let (installed, catalog) = with_handle(&required, "photo");
    let plan = common::run(&installed, &catalog, &installed, &Retired::default()).expect("plans");
    let sql = common::sql(&plan);
    assert_eq!(
        sql[..2],
        [
            "ALTER TABLE \"demo_item\" ADD COLUMN \"photo__file\" bigint NOT NULL",
            "ALTER TABLE \"demo_item\" ALTER COLUMN \"photo\" DROP NOT NULL",
        ],
        "{sql:#?}"
    );
    // Renamed since: the handle keeps the old name, the reference takes the field's current one.
    let fields = json!([text("name", 1), file("photo", 2, &json!({}))]);
    let (installed, catalog) = with_handle(&fields, "photo");
    let target = item(
        &json!([text("name", 1), file("picture", 2, &json!({}))]),
        &json!({}),
    );
    let plan = common::run(&installed, &catalog, &target, &Retired::default()).expect("plans");
    assert!(has(&plan, "ADD COLUMN \"picture__file\" bigint"));
    assert!(has(
        &plan,
        "COMMENT ON COLUMN \"demo_item\".\"photo\" IS E'retired"
    ));
    assert!(plan.catalog.contains(&CatalogChange::AddColumn {
        field: field_key("demo", 1, "demo", 2),
        column: zn_sql::Ident::new("picture__file").expect("a name"),
    }));
}

#[test]
fn a_handle_that_changes_kind_is_still_refused() {
    let (installed, catalog) = with_handle(&json!([file("photo", 2, &json!({}))]), "photo");
    let target = item(
        &json!([field("photo", 2, &json!({"kind": "json"}), &json!({}))]),
        &json!({}),
    );
    let err = common::run(&installed, &catalog, &target, &Retired::default()).expect_err("refused");
    assert_eq!(codes(&err), [code::KIND_CHANGED]);
    // And a reference that would take a name already in use is refused, never doubled.
    let (installed, catalog) = with_handle(&json!([file("photo", 2, &json!({}))]), "photo");
    let mut catalog = catalog;
    catalog.insert_column(
        field_key("demo", 1, "demo", 1),
        zn_sql::Ident::new("photo__file").expect("a name"),
    );
    let both = item(
        &json!([text("name", 1), file("photo", 2, &json!({}))]),
        &json!({}),
    );
    let installed_both = item(
        &json!([text("name", 1), file("photo", 2, &json!({}))]),
        &json!({}),
    );
    let _ = installed;
    let err =
        common::run(&installed_both, &catalog, &both, &Retired::default()).expect_err("refused");
    assert_eq!(codes(&err), [code::NAME_TAKEN]);
}

#[test]
fn a_retired_file_field_drops_its_reference_key_but_a_handle_has_none() {
    let before = json!([text("name", 1), file("photo", 2, &json!({}))]);
    let mut retired = Retired::default();
    retired.fields.insert(field_key("demo", 1, "demo", 2));
    let plan = upgrade(
        &item(&before, &json!({})),
        &item(&json!([text("name", 1)]), &json!({})),
        &retired,
    )
    .expect("plans");
    assert!(
        plan.script(Phase::Contract)
            .contains("ALTER TABLE \"demo_item\" DROP CONSTRAINT \"demo_item__photo__file__fk\""),
        "{}",
        plan.script(Phase::Contract)
    );
    let (installed, catalog) = with_handle(&before, "photo");
    let target = item(&json!([text("name", 1)]), &json!({}));
    let plan = common::run(&installed, &catalog, &target, &retired).expect("plans");
    assert!(
        !plan.script(Phase::Contract).contains("DROP CONSTRAINT"),
        "{}",
        plan.script(Phase::Contract)
    );
}

#[test]
fn an_optional_handle_made_required_in_the_move_is_refused() {
    // Rows may hold no file: the move never adds a required reference to them, as for any column.
    let (installed, catalog) = with_handle(
        &json!([text("name", 1), file("photo", 2, &json!({}))]),
        "photo",
    );
    let target = item(
        &json!([
            text("name", 1),
            file("photo", 2, &json!({"required": true}))
        ]),
        &json!({}),
    );
    let err = common::run(&installed, &catalog, &target, &Retired::default()).expect_err("refused");
    assert_eq!(codes(&err), [code::REQUIRED_NEEDS_DEFAULT]);
    // Once moved, the same change on the reference is refused the same way.
    let fields = json!([text("name", 1), file("photo", 2, &json!({}))]);
    let err = refused(
        &fields,
        &json!([
            text("name", 1),
            file("photo", 2, &json!({"required": true}))
        ]),
    );
    assert_eq!(codes(&err), [code::REQUIRED_NEEDS_DEFAULT]);
}

// ── gapless numbering | docs/decisions.md 7.17 ──

fn series(scope: &[&str], reset: &str) -> Value {
    json!({
        "kind": "gapless", "format": "N{year}-{n:4}", "reset": reset, "scope": scope,
        "date": null, "assign": "create", "start": 1,
    })
}

fn numbered(seq: &Value) -> Value {
    field(
        "number",
        3,
        &json!({"kind": "string", "max": 32}),
        &json!({"pii": false, "sequence": seq}),
    )
}

#[test]
fn a_new_numbered_field_gets_its_unique_index_whole_through_the_trash() {
    let code_field = string("code", 2, None);
    let before = json!([code_field]);
    let after = json!([code_field, numbered(&series(&["code"], "year"))]);
    let plan = ok(&before, &after);
    assert!(has(
        &plan,
        "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__number__uq\""
    ));
    assert!(has(
        &plan,
        "(\"tenant_id\", \"code\", \"number\") NULLS NOT DISTINCT WHERE \"number\" IS NOT NULL"
    ));
    assert_eq!(ok(&after, &after).steps, [] as [zn_schema::Step; 0]);
}

#[test]
fn an_installed_sequence_keeps_its_series() {
    let code_field = string("code", 2, None);
    let installed = json!([code_field, numbered(&series(&["code"], "year"))]);
    let mut format = series(&["code"], "year");
    format["format"] = json!("M{year}-{n:6}");
    format["start"] = json!(100);
    let plan = ok(&installed, &json!([code_field, numbered(&format)]));
    assert_eq!(
        plan.steps,
        [] as [zn_schema::Step; 0],
        "the format and start may change"
    );
    let mut fast = series(&["code"], "year");
    fast["kind"] = json!("fast");
    let mut dated = series(&["code"], "year");
    dated["date"] = json!("code");
    let mut when = series(&["code"], "year");
    when["assign"] = json!({"when": {"code": ["a"]}});
    for changed in [
        series(&[], "year"),
        series(&["code"], "never"),
        fast,
        dated,
        when,
    ] {
        let err = refused(&installed, &json!([code_field, numbered(&changed)]));
        assert_eq!(codes(&err), [code::SEQUENCE_CHANGED], "{changed}");
    }
    let unnumbered = json!([code_field, string("number", 3, Some(32))]);
    assert_eq!(
        codes(&refused(&unnumbered, &installed)),
        [code::SEQUENCE_CHANGED],
        "adding a sequence"
    );
    assert_eq!(
        codes(&refused(&installed, &unnumbered)),
        [code::SEQUENCE_CHANGED],
        "removing it"
    );
}

#[test]
fn a_series_compares_its_fields_by_stable_key_not_by_name() {
    let installed = json!([
        string("code", 2, None),
        string("alt", 4, None),
        numbered(&series(&["code"], "year"))
    ]);
    // The scope field renamed (same stable id): the series is the same.
    let renamed = json!([
        string("ref", 2, None),
        string("alt", 4, None),
        numbered(&series(&["ref"], "year"))
    ]);
    let plan = ok(&installed, &renamed);
    assert!(
        plan.steps
            .iter()
            .all(|s| !format!("{s:?}").contains("number")),
        "a rename keeps the series: {:?}",
        plan.steps
    );
    // Two fields swap names: the scope's name now names another field, so another series.
    let swapped = json!([
        string("alt", 2, None),
        string("code", 4, None),
        numbered(&series(&["code"], "year"))
    ]);
    assert_eq!(
        codes(&refused(&installed, &swapped)),
        [code::SEQUENCE_CHANGED]
    );
}

// ── an installed numbered field's unique index | docs/decisions.md 7.17 part 4, #573 ──

/// The plan from `installed` (recorded as installed by a fresh plan) to `target`, with the state
/// saying the installed numbered fields hold their index (`held`) or not, and no path indexes.
fn numbered_plan(installed: &Value, target: &Value, held: bool) -> Result<Plan, PlanError> {
    let installed = item(installed, &json!({}));
    let target = item(target, &json!({}));
    let catalog = common::catalog_after(&common::fresh(&installed), &Catalog::default());
    zn_schema::plan(&zn_schema::PlanInput {
        installed: &installed,
        catalog: &catalog,
        target: &target,
        retired: &Retired::default(),
        app_role: &common::app_role(),
        path_indexes: None,
        path_indexes_recorded: None,
        older_files: false,
        numbered_held: held,
        ids: zn_schema::Ids::Held,
        keep_path_indexes: false,
    })
}

#[test]
fn an_installed_numbered_field_gets_its_index_when_the_state_does_not_hold_it() {
    let code_field = string("code", 2, None);
    let fields = json!([code_field, numbered(&series(&["code"], "year"))]);
    let plan = numbered_plan(&fields, &fields, false).expect("plans");
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    let step = &plan.steps[0];
    assert_eq!(
        (
            step.subject.as_str(),
            step.reason.as_str(),
            step.risk,
            step.phase
        ),
        (
            "demo:item.number",
            "installed numbered field: its unique index where missing",
            Risk::R1,
            Phase::Expand
        )
    );
    assert_eq!(
        common::sql(&plan),
        [
            "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__number__uq\" ON \
          \"demo_item\" (\"tenant_id\", \"code\", \"number\") NULLS NOT DISTINCT WHERE \"number\" \
          IS NOT NULL"
        ]
    );
    assert!(
        plan.catalog.is_empty(),
        "nothing to record: {:?}",
        plan.catalog
    );
    // Once the state holds them, nothing.
    let held = numbered_plan(&fields, &fields, true).expect("plans");
    assert_eq!(held.steps, [] as [zn_schema::Step; 0]);
}

#[test]
fn a_new_numbered_field_beside_an_installed_one_is_planned_once_each() {
    let code_field = string("code", 2, None);
    let installed = json!([code_field, numbered(&series(&["code"], "year"))]);
    let second = field(
        "other",
        4,
        &json!({"kind": "string", "max": 32}),
        &json!({"pii": false, "sequence": series(&[], "never")}),
    );
    let target = json!([code_field, numbered(&series(&["code"], "year")), second]);
    let plan = numbered_plan(&installed, &target, false).expect("plans");
    let subjects: Vec<(&str, &str)> = plan
        .steps
        .iter()
        .filter(|s| s.stage == Stage::Index)
        .map(|s| (s.subject.as_str(), s.reason.as_str()))
        .collect();
    assert_eq!(
        subjects,
        [
            (
                "demo:item.number",
                "installed numbered field: its unique index where missing"
            ),
            ("the numbers of other", "new numbered field")
        ]
    );
    let held = numbered_plan(&installed, &target, true).expect("plans");
    assert_eq!(
        held.steps
            .iter()
            .filter(|s| s.stage == Stage::Index)
            .map(|s| s.subject.as_str())
            .collect::<Vec<_>>(),
        ["the numbers of other"]
    );
}

#[test]
fn an_installed_numbered_fields_index_name_is_taken_whether_or_not_it_is_built() {
    let code_field = string("code", 2, None);
    let fields = json!([code_field, numbered(&series(&["code"], "year"))]);
    // A new unique constraint named after the field would claim the same index name.
    let with_constraint = |f: &Value| {
        demo(&json!([
            model(
                "demo:item",
                1,
                f,
                &json!({"constraints": [{"kind": "unique", "name": "number",
                    "fields": ["code"], "message": "m"}]})
            ),
            model("demo:tag", 2, &json!([text("name", 1)]), &json!({}))
        ]))
    };
    let installed = item(&fields, &json!({}));
    let target = with_constraint(&fields);
    let catalog = common::catalog_after(&common::fresh(&installed), &Catalog::default());
    for held in [true, false] {
        let err = zn_schema::plan(&zn_schema::PlanInput {
            installed: &installed,
            catalog: &catalog,
            target: &target,
            retired: &Retired::default(),
            app_role: &common::app_role(),
            path_indexes: None,
            path_indexes_recorded: None,
            older_files: false,
            numbered_held: held,
            ids: zn_schema::Ids::Held,
            keep_path_indexes: false,
        })
        .expect_err("the name is the numbered field's");
        assert_eq!(codes(&err), [code::NAME_TAKEN], "held {held}");
    }
}

/// The positions of the expand phase's `AddForeignKey` steps among that phase's steps.
fn key_positions(plan: &Plan) -> Vec<usize> {
    plan.steps
        .iter()
        .filter(|s| s.phase == Phase::Expand)
        .enumerate()
        .filter(|(_, s)| matches!(s.op, zn_sql::ddl::DdlOp::AddForeignKey(_)))
        .map(|(i, _)| i)
        .collect()
}

/// Whether `positions` (ascending) are one contiguous block.
fn one_block(positions: &[usize]) -> bool {
    positions.windows(2).all(|w| w[0] + 1 == w[1])
}

/// The install holds the delete jobs' edge key from the first expand `AddForeignKey` to the last
/// (docs/decisions.md 5 "The install waits for delete jobs"): that span must hold no table, index
/// or validation step, so every such step of a plan sits in one block, made in the foreign key
/// stage as a `NOT VALID` catalog change.
#[test]
fn an_expand_phases_foreign_keys_are_one_block_with_no_build_between() {
    let plan = upgrade(
        &item(&json!([text("name", 1)]), &json!({})),
        &demo(&json!([
            model(
                "demo:item",
                1,
                &json!([
                    text("name", 1),
                    reference("owner", 2, "set_null"),
                    string("code", 3, Some(20)),
                    field(
                        "rating",
                        4,
                        &json!({"kind": "int"}),
                        &json!({"index": true})
                    ),
                    field(
                        "note",
                        5,
                        &json!({"kind": "ref", "target": "demo:note", "on_delete": "restrict"}),
                        &json!({})
                    )
                ]),
                &json!({})
            ),
            model("demo:tag", 2, &json!([text("name", 1)]), &json!({})),
            model(
                "demo:note",
                3,
                &json!([
                    text("body", 1),
                    reference("tag", 2, "cascade"),
                    field(
                        "item",
                        3,
                        &json!({"kind": "ref", "target": "demo:item", "on_delete": "cascade"}),
                        &json!({"index": true})
                    )
                ]),
                &json!({})
            )
        ])),
        &Retired::default(),
    )
    .expect("upgrade plans");
    let stages: Vec<Stage> = plan
        .steps
        .iter()
        .filter(|s| s.phase == Phase::Expand)
        .map(|s| s.stage)
        .collect();
    for needed in [
        Stage::CreateTable,
        Stage::AddColumn,
        Stage::Check,
        Stage::Validate,
        Stage::Index,
    ] {
        assert!(stages.contains(&needed), "{needed:?} in {stages:?}");
    }
    let keys = key_positions(&plan);
    assert!(keys.len() >= 4, "{keys:?}: {stages:?}");
    assert!(one_block(&keys), "{keys:?}: {stages:?}");
    for i in keys {
        assert_eq!(stages[i], Stage::ForeignKey, "{stages:?}");
    }
    // The same for a fresh install of every kind of field.
    let fresh = common::fresh(&common::fixture("every_kind"));
    let keys = key_positions(&fresh);
    assert_ne!(keys, Vec::<usize>::new(), "a key in every_kind");
    assert!(one_block(&keys), "{keys:?}");
    let stages: Vec<Stage> = fresh
        .steps
        .iter()
        .filter(|s| s.phase == Phase::Expand)
        .map(|s| s.stage)
        .collect();
    for i in keys {
        assert_eq!(stages[i], Stage::ForeignKey, "{stages:?}");
    }
}

#[test]
fn one_block_is_adjacency() {
    assert!(one_block(&[]) && one_block(&[3]) && one_block(&[2, 3, 4]));
    assert!(!one_block(&[1, 3]) && !one_block(&[0, 1, 3]));
}

// ── ids generated always | docs/decisions.md 5 "Ids generated always" (#754) ──

/// The plan from `installed` (recorded as installed by a fresh plan) to `target` under `ids`.
fn ids_plan(
    installed: &[Manifest],
    target: &[Manifest],
    retired: &Retired,
    ids: zn_schema::Ids,
) -> Plan {
    let catalog = common::catalog_after(&common::fresh(installed), &Catalog::default());
    zn_schema::plan(&zn_schema::PlanInput {
        installed,
        catalog: &catalog,
        target,
        retired,
        app_role: &common::app_role(),
        path_indexes: Some(&std::collections::BTreeSet::new()),
        path_indexes_recorded: None,
        older_files: false,
        numbered_held: true,
        ids,
        keep_path_indexes: false,
    })
    .expect("plans")
}

#[test]
fn each_ids_mode_makes_new_tables_and_flips_installed_ones_as_it_says() {
    use zn_schema::Ids;
    let tag = || model("demo:tag", 2, &json!([text("name", 1)]), &json!({}));
    let installed = demo(&json!([
        model("demo:item", 1, &json!([text("name", 1)]), &json!({})),
        tag(),
        model("demo:old", 3, &json!([text("name", 1)]), &json!({}))
    ]));
    // `demo:old` retired, `demo:note` new, `demo:item` and `demo:tag` kept.
    let target = demo(&json!([
        model("demo:item", 1, &json!([text("name", 1)]), &json!({})),
        tag(),
        model("demo:note", 4, &json!([text("name", 1)]), &json!({}))
    ]));
    let mut retired = Retired::default();
    retired.models.insert(model_key("demo", 3));
    let always = "\"id\" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME \
                  \"demo_note__id__seq\" START WITH 1 MAXVALUE 9007199254740991)";
    let by_default = "\"id\" bigint NOT NULL GENERATED BY DEFAULT AS IDENTITY (SEQUENCE NAME \
                      \"demo_note__id__seq\" START WITH 1)";
    let flips = |plan: &Plan| -> Vec<(String, String, Phase, Risk)> {
        common::in_stage(plan, Stage::IdsAlways)
            .into_iter()
            .map(|s| {
                (
                    s.subject.clone(),
                    s.op.statements().concat(),
                    s.phase,
                    s.risk,
                )
            })
            .collect()
    };
    let flip = |table: &str, subject: &str| {
        (
            subject.to_owned(),
            format!(
                "ALTER TABLE \"{table}\" ALTER COLUMN \"id\" SET GENERATED ALWAYS SET MAXVALUE \
                 9007199254740991"
            ),
            Phase::Expand,
            Risk::R0,
        )
    };

    let adopt = ids_plan(&installed, &target, &retired, Ids::Adopt);
    assert!(has(&adopt, always) && !has(&adopt, by_default));
    assert_eq!(
        flips(&adopt),
        [flip("demo_item", "demo:item"), flip("demo_tag", "demo:tag")],
        "each installed model of the target, never the new or the retired one"
    );
    assert!(
        adopt.steps.iter().all(
            |s| matches!(s.op, zn_sql::ddl::DdlOp::IdentityAlways { .. })
                == (s.stage == Stage::IdsAlways)
        ),
        "the flips are their own stage"
    );
    let held = ids_plan(&installed, &target, &retired, Ids::Held);
    assert!(has(&held, always) && !has(&held, by_default));
    assert_eq!(flips(&held), []);
    let older = ids_plan(&installed, &target, &retired, Ids::Older);
    assert!(has(&older, by_default) && !has(&older, always));
    assert_eq!(flips(&older), []);
    // Held and Older differ only in the new table's text.
    assert_eq!(held.steps.len(), older.steps.len());

    // An unchanged target: Adopt plans only the flips, the others nothing.
    let same = ids_plan(&target, &target, &Retired::default(), Ids::Adopt);
    assert_eq!(
        flips(&same),
        [
            flip("demo_item", "demo:item"),
            flip("demo_tag", "demo:tag"),
            flip("demo_note", "demo:note")
        ],
        "in stable key order"
    );
    assert_eq!(same.steps.len(), 3, "{:?}", common::sql(&same));
    assert_eq!(same.risk(), Risk::R0);
    for ids in [Ids::Held, Ids::Older] {
        let plan = ids_plan(&target, &target, &Retired::default(), ids);
        assert!(plan.steps.is_empty(), "{ids:?}: {:?}", common::sql(&plan));
    }
    // A fresh database adopts with nothing to flip.
    let fresh = ids_plan(&[], &target, &Retired::default(), Ids::Adopt);
    assert_eq!(flips(&fresh), []);
    assert_eq!(
        fresh,
        ids_plan(&[], &target, &Retired::default(), Ids::Held)
    );
}

#[test]
fn an_installed_model_whose_file_is_disabled_is_flipped_too() {
    let item = || model("demo:item", 1, &json!([text("name", 1)]), &json!({}));
    let tag = model("demo:tag", 2, &json!([text("label", 1)]), &json!({}));
    let installed = demo(&json!([item(), tag]));
    let mut target = demo(&json!([item()]));
    target[0].module.disabled = vec!["models/tag.ts".to_owned()];
    let plan = ids_plan(
        &installed,
        &target,
        &Retired::default(),
        zn_schema::Ids::Adopt,
    );
    assert!(plan.has_disabled(), "{:?}", plan.warnings);
    let flipped: Vec<&str> = common::in_stage(&plan, Stage::IdsAlways)
        .into_iter()
        .map(|s| s.subject.as_str())
        .collect();
    assert_eq!(
        flipped,
        ["demo:item", "demo:tag"],
        "kept as installed, so flipped with the others while the release records the flag"
    );
}
