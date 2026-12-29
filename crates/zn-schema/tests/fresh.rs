//! Planning a fresh install: what each kind of declaration produces.

#![cfg(test)]

mod common;

use serde_json::json;
use zn_schema::{CatalogChange, Phase, Risk, Stage};
use zn_sql::ddl::{DdlOp, OnDelete, TableColumn};

use common::{demo, fresh, has, manifest, model, sql, text};

#[test]
fn a_model_gets_a_table_with_system_columns_named_keys_rls_and_comment() {
    let plan = fresh(&demo(&json!([model(
        "demo:tag",
        1,
        &json!([text("name", 1)]),
        &json!({})
    )])));
    let stages: Vec<Stage> = plan.steps.iter().map(|s| s.stage).collect();
    assert_eq!(stages, [Stage::CreateTable, Stage::Comment, Stage::Comment]);
    let DdlOp::CreateTable(create) = &plan.steps[0].op else {
        panic!("first step creates the table");
    };
    assert_eq!(create.table.as_str(), "demo_tag");
    let names: Vec<&str> = create
        .columns
        .iter()
        .map(|c| match c {
            TableColumn::Plain(column) => column.name.as_str(),
            TableColumn::Identity(identity) => identity.column.as_str(),
        })
        .collect();
    assert_eq!(
        names,
        [
            "tenant_id",
            "id",
            "version",
            "created_at",
            "updated_at",
            "created_by",
            "updated_by",
            "name"
        ]
    );
    let pk: Vec<&str> = create
        .primary_key
        .columns
        .iter()
        .map(zn_sql::Ident::as_str)
        .collect();
    assert_eq!(
        (create.primary_key.name.as_str(), pk.as_slice()),
        ("demo_tag__id__pk", ["tenant_id", "id"].as_slice())
    );
    let statements = plan.steps[0].op.statements();
    assert_eq!(
        statements.len(),
        5,
        "the table, its row-level security and its grants are one op"
    );
    assert_eq!(
        statements[3..],
        [
            "GRANT SELECT, INSERT, UPDATE, DELETE ON \"demo_tag\" TO \"zn_app\"",
            "GRANT USAGE, SELECT ON SEQUENCE \"demo_tag__id__seq\" TO \"zn_app\"",
        ]
    );
    assert!(
        statements[0]
            .contains("CONSTRAINT \"demo_tag__id__pk\" PRIMARY KEY (\"tenant_id\", \"id\")")
    );
    assert!(statements[0].contains(
        "GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME \"demo_tag__id__seq\" START WITH 1 \
         MAXVALUE 9007199254740991)"
    ));
    assert!(statements[1].ends_with("ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"));
    assert!(statements[2].starts_with("CREATE POLICY \"tenant\" ON \"demo_tag\""));
    assert!(has(
        &plan,
        "COMMENT ON TABLE \"demo_tag\" IS E'demo:tag help'"
    ));
    assert_eq!(plan.risk(), Risk::R0);
    assert!(
        plan.steps
            .iter()
            .all(|s| s.phase == Phase::Expand && s.risk == Risk::R0)
    );
    assert_eq!(plan.warnings, [] as [zn_engine::check::Finding; 0]);
    let script = plan.script(Phase::Expand);
    assert!(script.starts_with("SET lock_timeout = '3000ms';\n"));
    assert!(
        script.contains("BEGIN;\nCREATE TABLE \"demo_tag\""),
        "{script}"
    );
    assert_eq!(
        plan.catalog,
        [
            CatalogChange::AddTable {
                model: common::model_key("demo", 1),
                table: zn_sql::Ident::new("demo_tag").expect("valid"),
            },
            CatalogChange::AddColumn {
                field: common::field_key("demo", 1, "demo", 1),
                column: zn_sql::Ident::new("name").expect("valid"),
            },
        ]
    );
}

#[test]
fn empty_help_writes_no_comment() {
    let mut tag = model(
        "demo:tag",
        1,
        &json!([text("name", 1)]),
        &json!({"help": ""}),
    );
    tag["fields"][0]["help"] = json!("");
    let plan = fresh(&demo(&json!([tag])));
    assert!(!plan.steps.iter().any(|s| s.stage == Stage::Comment));
}

#[test]
fn references_get_composite_foreign_keys_validated_and_indexed() {
    let item = model(
        "demo:item",
        2,
        &json!([
            {"name": "group", "stable_id": 1, "label": "S", "help": "", "type": {"kind": "ref", "target": "demo:group", "on_delete": "set_null"}},
            {"name": "owner", "stable_id": 2, "label": "O", "help": "", "type": {"kind": "ref", "target": "demo:group"}}
        ]),
        &json!({}),
    );
    // The target is declared after the reference: foreign keys come after every table.
    let group = model("demo:group", 1, &json!([text("name", 1)]), &json!({}));
    let plan = fresh(&demo(&json!([item, group])));
    let fks: Vec<_> = plan
        .steps
        .iter()
        .filter_map(|s| match &s.op {
            DdlOp::AddForeignKey(fk) => Some(fk),
            _ => None,
        })
        .collect();
    assert_eq!(fks.len(), 2);
    assert_eq!(fks[0].name.as_str(), "demo_item__group__fk");
    assert_eq!(
        fks[0].on_delete,
        OnDelete::SetNull(vec![zn_sql::Ident::new("group").expect("valid")])
    );
    assert_eq!(fks[1].on_delete, OnDelete::Restrict);
    let cols: Vec<&str> = fks[0].columns.iter().map(zn_sql::Ident::as_str).collect();
    assert_eq!(cols, ["tenant_id", "group"]);
    assert!(has(&plan, "VALIDATE CONSTRAINT \"demo_item__group__fk\""));
    assert!(has(
        &plan,
        "\"demo_item__owner__ix\" ON \"demo_item\" (\"tenant_id\", \"owner\")"
    ));
    let last_create = plan
        .steps
        .iter()
        .rposition(|s| s.stage == Stage::CreateTable);
    let first_fk = plan.steps.iter().position(|s| s.stage == Stage::ForeignKey);
    assert!(last_create < first_fk);
}

#[test]
fn ref_many_gets_a_link_table() {
    let item = model(
        "demo:item",
        2,
        &json!([{"name": "tags", "stable_id": 1, "label": "T", "help": "Labels",
                 "type": {"kind": "ref_many", "target": "demo:tag"}}]),
        &json!({}),
    );
    let tag = model("demo:tag", 1, &json!([text("name", 1)]), &json!({}));
    let plan = fresh(&demo(&json!([item, tag])));
    let statements = sql(&plan);
    assert!(
        statements
            .iter()
            .any(|s| s.starts_with("CREATE TABLE \"demo_item__tags\""))
    );
    assert!(has(
        &plan,
        "ALTER TABLE \"demo_item__tags\" ENABLE ROW LEVEL SECURITY"
    ));
    assert!(has(
        &plan,
        "\"demo_item__tags__source__fk\" FOREIGN KEY (\"tenant_id\", \"source\") REFERENCES \"demo_item\""
    ));
    assert!(has(
        &plan,
        "\"demo_item__tags__target__fk\" FOREIGN KEY (\"tenant_id\", \"target\") REFERENCES \"demo_tag\""
    ));
    assert!(has(&plan, "ON DELETE CASCADE"));
    assert!(has(&plan, "\"demo_item__tags__target__ix\""));
    assert!(has(
        &plan,
        "COMMENT ON TABLE \"demo_item__tags\" IS E'Labels'"
    ));
    assert!(plan.catalog.contains(&CatalogChange::AddColumn {
        field: common::field_key("demo", 2, "demo", 1),
        column: zn_sql::Ident::new("demo_item__tags").expect("valid"),
    }));
}

#[test]
fn children_and_live_computes_store_nothing() {
    let fields = json!([
        {"name": "lines", "stable_id": 1, "label": "L", "help": "", "type": {"kind": "children", "target": "demo:part", "inverse": "order"}},
        {"name": "live", "stable_id": 2, "label": "L", "help": "", "type": {"kind": "int"}, "compute": {"function": "f", "depends": []}},
        {"name": "kept", "stable_id": 3, "label": "K", "help": "", "type": {"kind": "int"}, "compute": {"function": "f", "depends": [], "store": true}}
    ]);
    let plan = fresh(&demo(&json!([model("demo:box", 1, &fields, &json!({}))])));
    assert!(has(&plan, "\"kept\" bigint"));
    assert!(!has(&plan, "\"live\""));
    assert!(!has(&plan, "\"lines\""));
}

#[test]
fn unique_constraints_become_tenant_led_unique_indexes() {
    let extra = json!({"constraints": [{"kind": "unique", "name": "code_name", "fields": ["code", "name"], "message": "m"}]});
    let plan = fresh(&demo(&json!([model(
        "demo:tag",
        1,
        &json!([text("code", 1), text("name", 2)]),
        &extra
    )])));
    assert!(has(
        &plan,
        "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS \"demo_tag__code_name__uq\" ON \"demo_tag\" (\"tenant_id\", \"code\", \"name\")"
    ));
}

#[test]
fn extension_fields_on_a_new_table_are_added_columns() {
    let owner = manifest(
        "demo",
        &json!([model("demo:item", 1, &json!([text("name", 1)]), &json!({}))]),
        &json!([]),
    );
    let ext = manifest(
        "demo_extra",
        &json!([]),
        &json!([{"target": "demo:item", "fields": [text("label", 1)]}]),
    );
    let plan = fresh(&[ext, owner]);
    assert!(has(
        &plan,
        "ALTER TABLE \"demo_item\" ADD COLUMN \"label\" text"
    ));
    let add = plan
        .steps
        .iter()
        .find(|s| s.stage == Stage::AddColumn)
        .expect("an added column");
    assert_eq!(
        (add.risk, add.subject.as_str()),
        (Risk::R0, "demo:item.label")
    );
    assert!(plan.catalog.contains(&CatalogChange::AddColumn {
        field: common::field_key("demo", 1, "demo_extra", 1),
        column: zn_sql::Ident::new("label").expect("valid"),
    }));
}

#[test]
fn long_names_are_shortened_by_the_physical_contract() {
    let entity = "a".repeat(55);
    let id = format!("demo:{entity}");
    let fields = json!([{"name": "reference_to_tag", "stable_id": 1, "label": "R", "help": "",
                         "type": {"kind": "ref", "target": "demo:tag"}}]);
    let plan = fresh(&demo(&json!([
        model(&id, 1, &fields, &json!({})),
        model("demo:tag", 2, &json!([text("name", 1)]), &json!({}))
    ])));
    let fk = plan
        .steps
        .iter()
        .find_map(|s| match &s.op {
            DdlOp::AddForeignKey(fk) => Some(fk.name.as_str().to_owned()),
            _ => None,
        })
        .expect("a foreign key");
    assert_eq!(fk.len(), 63);
    let table = zn_sql::Ident::new(&format!("demo_{entity}")).expect("valid");
    let expected = zn_engine::physical::object_name(
        &table,
        "reference_to_tag",
        zn_engine::physical::ObjectKind::ForeignKey,
    )
    .expect("shortened");
    assert_eq!(fk, expected.as_str());
}

#[test]
fn notes_name_phase_risk_subject_and_reason() {
    let plan = fresh(&demo(&json!([model(
        "demo:tag",
        1,
        &json!([]),
        &json!({})
    )])));
    assert_eq!(plan.steps[0].note(), "expand R0 demo:tag: new model");
}

#[test]
fn the_psql_script_waits_longer_around_each_concurrent_index_and_the_hashed_one_does_not() {
    let extra = json!({"constraints": [{"kind": "unique", "name": "code_name", "fields": ["code", "name"], "message": "m"}]});
    let plan = fresh(&demo(&json!([model(
        "demo:tag",
        1,
        &json!([text("code", 1), text("name", 2)]),
        &extra
    )])));
    let concurrent = zn_sql::control::ConcurrentLock::new(90_000).expect("in range");
    let psql = plan.psql_script(Phase::Expand, concurrent);
    let hashed = plan.script(Phase::Expand);
    let index = "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS \"demo_tag__code_name__uq\"";
    let wrapped = format!("SET lock_timeout = '90000ms';\n{index}");
    assert!(psql.contains(&wrapped), "{psql}");
    let after = psql.split(index).nth(1).unwrap_or_default();
    assert!(
        after.contains(";\nSET lock_timeout = '3000ms';\n"),
        "the plan's lock timeout is set again after it: {psql}"
    );
    let builds = plan.steps.iter().filter(|s| !s.op.in_transaction()).count();
    assert_eq!(psql.matches("SET lock_timeout = '90000ms'").count(), builds);
    assert!(!hashed.contains("90000ms"), "{hashed}");
    assert_eq!(hashed.matches("SET lock_timeout").count(), 1);
}
