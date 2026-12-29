//! Physical names and reference targets: primary key and sequence names, the `__` rule, collisions
//! across object kinds, and references whose target is gone.

#![cfg(test)]

mod common;

use serde_json::{Value, json};
use zn_engine::physical::Catalog;
use zn_schema::{CatalogChange, Retired, code};
use zn_sql::Ident;

use common::{codes, demo, field, fresh, has, model, model_key, run, text, upgrade};

fn reference(name: &str, id: u32, target: &str) -> Value {
    field(
        name,
        id,
        &json!({"kind": "ref", "target": target}),
        &json!({}),
    )
}

fn ident(name: &str) -> Ident {
    Ident::new(name).expect("valid")
}

#[test]
fn tables_name_their_primary_key_and_sequence_and_link_tables_their_key() {
    let tags = field(
        "tags",
        2,
        &json!({"kind": "ref_many", "target": "demo:tag"}),
        &json!({}),
    );
    let plan = fresh(&demo(&json!([
        model("demo:item", 1, &json!([text("name", 1), tags]), &json!({})),
        model("demo:tag", 2, &json!([text("name", 1)]), &json!({}))
    ])));
    assert!(has(
        &plan,
        "CONSTRAINT \"demo_item__id__pk\" PRIMARY KEY (\"tenant_id\", \"id\")"
    ));
    assert!(has(
        &plan,
        "(SEQUENCE NAME \"demo_item__id__seq\" START WITH 1 MAXVALUE 9007199254740991)"
    ));
    assert!(has(
        &plan,
        "CONSTRAINT \"demo_item__tags__link__pk\" PRIMARY KEY (\"tenant_id\", \"source\", \"target\")"
    ));
}

#[test]
fn double_underscores_are_refused_in_model_ids_and_field_names() {
    let err = run(
        &[],
        &Catalog::default(),
        &demo(&json!([model(
            "demo:item",
            1,
            &json!([text("first__name", 1)]),
            &json!({})
        )])),
        &Retired::default(),
    )
    .expect_err("refused");
    assert_eq!(codes(&err), [code::INVALID_NAME]);
    assert_eq!(err.findings[0].pointer, "/models/0/fields/0/name");
    let err = run(
        &[],
        &Catalog::default(),
        &demo(&json!([model("demo:old__item", 1, &json!([]), &json!({}))])),
        &Retired::default(),
    )
    .expect_err("refused");
    assert_eq!(codes(&err), [code::INVALID_NAME]);
    assert_eq!(err.findings[0].pointer, "/models/0/id");
}

#[test]
fn names_collide_across_object_kinds() {
    // An installed table whose recorded physical name equals the index a new field would get.
    let installed = demo(&json!([model("demo:item", 1, &json!([]), &json!({}))]));
    let mut catalog = Catalog::default();
    catalog.insert_table(model_key("demo", 1), ident("demo_tag__name__ix"));
    let indexed = field(
        "name",
        1,
        &json!({"kind": "text"}),
        &json!({"pii": false, "index": true}),
    );
    let target = demo(&json!([
        model("demo:item", 1, &json!([]), &json!({})),
        model("demo:tag", 2, &json!([indexed]), &json!({}))
    ]));
    let err = run(&installed, &catalog, &target, &Retired::default()).expect_err("refused");
    assert_eq!(codes(&err), [code::NAME_TAKEN]);
    assert!(
        err.findings[0]
            .message
            .contains("the index of demo:tag.name would be named \"demo_tag__name__ix\""),
        "{}",
        err.findings[0].message
    );

    // An installed sequence name is taken too: a new table may not reuse it as its own name.
    let mut catalog = Catalog::default();
    catalog.insert_table(model_key("demo", 1), ident("demo_tag"));
    let installed = demo(&json!([model("demo:item", 1, &json!([]), &json!({}))]));
    let mut target = installed.clone();
    target[0].models[0].id = "demo:entry".into();
    target[0]
        .models
        .push(serde_json::from_value(model("demo:tag", 2, &json!([]), &json!({}))).expect("model"));
    let err = run(&installed, &catalog, &target, &Retired::default()).expect_err("refused");
    assert_eq!(codes(&err), [code::NAME_TAKEN]);
    assert!(
        err.findings[0]
            .message
            .contains("already used by installed model demo:item")
    );
}

#[test]
fn renaming_a_model_without_updating_its_references_is_refused() {
    let before = demo(&json!([
        model("demo:item", 1, &json!([text("name", 1)]), &json!({})),
        model(
            "demo:note",
            2,
            &json!([reference("item", 1, "demo:item")]),
            &json!({})
        )
    ]));
    let after = demo(&json!([
        model("demo:entry", 1, &json!([text("name", 1)]), &json!({})),
        model(
            "demo:note",
            2,
            &json!([reference("item", 1, "demo:item")]),
            &json!({})
        )
    ]));
    let err = upgrade(&before, &after, &Retired::default()).expect_err("stale reference");
    assert_eq!(codes(&err), [code::UNKNOWN_TARGET]);
    assert_eq!(err.findings[0].pointer, "/models/1/fields/0/type/target");

    // Updated references follow the rename with no DDL.
    let fixed = demo(&json!([
        model("demo:entry", 1, &json!([text("name", 1)]), &json!({})),
        model(
            "demo:note",
            2,
            &json!([reference("item", 1, "demo:entry")]),
            &json!({})
        )
    ]));
    let plan = upgrade(&before, &fixed, &Retired::default()).expect("plans");
    let stages: Vec<zn_schema::Stage> = plan.steps.iter().map(|s| s.stage).collect();
    assert_eq!(
        stages,
        [zn_schema::Stage::Comment],
        "only the help text (derived from the id) changes"
    );
    assert!(matches!(
        plan.catalog.as_slice(),
        [CatalogChange::RenameModel { .. }]
    ));
}

#[test]
fn unchanged_references_to_a_retired_model_are_refused() {
    let tags = field(
        "tags",
        2,
        &json!({"kind": "ref_many", "target": "demo:tag"}),
        &json!({}),
    );
    let before = demo(&json!([
        model(
            "demo:item",
            1,
            &json!([reference("owner", 1, "demo:tag"), tags.clone()]),
            &json!({})
        ),
        model("demo:tag", 2, &json!([text("name", 1)]), &json!({}))
    ]));
    let after = demo(&json!([model(
        "demo:item",
        1,
        &json!([reference("owner", 1, "demo:tag"), tags]),
        &json!({})
    )]));
    let mut retired = Retired::default();
    retired.models.insert(model_key("demo", 2));
    let err = upgrade(&before, &after, &retired).expect_err("references a retired model");
    assert_eq!(codes(&err), [code::UNKNOWN_TARGET, code::UNKNOWN_TARGET]);
}

/// The reserved relation spaces (`ZN-M161`), behind `zn check`'s `ZN-E340`: `zn_`, where module `zn`
/// with `tenant_change` and module `zn_tenant` with `change` both render the framework's
/// `zn_tenant_change`, and `pg_`, where module `pg` with `class` renders a table every unqualified
/// statement misses for the catalog's `pg_class`.
#[test]
fn relations_in_the_reserved_spaces_are_refused() {
    for (module, id, table) in [
        ("zn", "zn:tenant_change", "zn_tenant_change"),
        ("zn_tenant", "zn_tenant:change", "zn_tenant_change"),
        ("pg", "pg:class", "pg_class"),
    ] {
        let target = vec![common::manifest(
            module,
            &json!([model(id, 1, &json!([text("name", 1)]), &json!({}))]),
            &json!([]),
        )];
        let err = run(&[], &Catalog::default(), &target, &Retired::default()).expect_err("refused");
        assert_eq!(codes(&err), [code::RESERVED_RELATION], "{module}");
        assert_eq!(err.findings[0].module, module);
        assert_eq!(err.findings[0].pointer, "/models/0");
        assert!(
            err.findings[0]
                .message
                .contains(&format!("model {id} would be named \"{table}\"")),
            "{}",
            err.findings[0].message
        );
    }

    // A name the catalog hands a new model is checked too, whatever its module.
    let mut catalog = Catalog::default();
    catalog.insert_table(model_key("demo", 1), ident("zn_tenant"));
    let target = demo(&json!([model("demo:item", 1, &json!([]), &json!({}))]));
    let err = run(&[], &catalog, &target, &Retired::default()).expect_err("refused");
    assert_eq!(codes(&err), [code::RESERVED_RELATION]);

    // An installed table in the space (recorded unchecked) refuses the new link table and index built
    // from it: every `take_relation` caller is guarded, not only the model table's.
    let mut catalog = Catalog::default();
    catalog.insert_table(model_key("demo", 1), ident("zn_item"));
    let installed = demo(&json!([model("demo:item", 1, &json!([]), &json!({}))]));
    let tags = field(
        "tags",
        1,
        &json!({"kind": "ref_many", "target": "demo:item"}),
        &json!({}),
    );
    let indexed = field(
        "code",
        2,
        &json!({"kind": "string", "max": 20}),
        &json!({"pii": false, "index": true}),
    );
    let target = demo(&json!([model(
        "demo:item",
        1,
        &json!([tags, indexed]),
        &json!({})
    )]));
    let err = run(&installed, &catalog, &target, &Retired::default()).expect_err("refused");
    assert_eq!(
        codes(&err),
        [code::RESERVED_RELATION, code::RESERVED_RELATION],
        "{:?}",
        err.findings
    );
    let messages: Vec<_> = err.findings.iter().map(|f| f.message.as_str()).collect();
    assert!(
        messages.iter().any(|m| m.contains("\"zn_item__tags\""))
            && messages.iter().any(|m| m.contains("\"zn_item__code__ix\"")),
        "{messages:?}"
    );

    // Names beside the prefix whose tables never reach it plan as usual.
    for (module, id, table) in [
        ("znx", "znx:tenant_change", "znx_tenant_change"),
        ("z_n", "z_n:tenant_change", "z_n_tenant_change"),
    ] {
        let tags = field(
            "tags",
            2,
            &json!({"kind": "ref_many", "target": id}),
            &json!({}),
        );
        let target = vec![common::manifest(
            module,
            &json!([model(id, 1, &json!([text("name", 1), tags]), &json!({}))]),
            &json!([]),
        )];
        let plan = fresh(&target);
        assert!(has(&plan, &format!("CREATE TABLE \"{table}\"")), "{module}");
        assert!(has(&plan, &format!("\"{table}__tags\"")), "{module}");
    }
}
