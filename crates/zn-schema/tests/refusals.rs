//! Plans that are refused, one rule per test, each naming its `ZN-M0xx` code.

#![cfg(test)]

mod common;

use serde_json::{Value, json};
use zn_engine::check::Severity;
use zn_engine::physical::Catalog;
use zn_schema::{PlanError, Retired, code};

use common::{codes, demo, field, field_key, manifest, model, model_key, run, text, upgrade};

fn refused(target: &[zn_engine::manifest::Manifest]) -> PlanError {
    run(&[], &Catalog::default(), target, &Retired::default()).expect_err("plan is refused")
}

fn one_model(fields: &Value, extra: &Value) -> PlanError {
    refused(&demo(&json!([model("demo:item", 1, fields, extra)])))
}

#[test]
fn invalid_physical_names() {
    // Reserved words are fine (identifiers are always quoted); bad characters are not.
    let err = one_model(&json!([text("order", 1), text("Name", 2)]), &json!({}));
    assert_eq!(codes(&err), [code::INVALID_NAME]);
    assert_eq!(err.findings[0].pointer, "/models/0/fields/1");
    let plan = common::fresh(&demo(&json!([model(
        "demo:item",
        1,
        &json!([text("order", 1)]),
        &json!({})
    )])));
    assert!(common::has(&plan, "\"order\" text"));
    let err = refused(&demo(&json!([model(
        "demo:Item",
        1,
        &json!([]),
        &json!({})
    )])));
    assert_eq!(codes(&err), [code::INVALID_NAME]);
    assert!(err.findings[0].message.contains("table"));
}

#[test]
fn duplicate_stable_ids() {
    let err = refused(&demo(&json!([
        model("demo:item", 1, &json!([]), &json!({})),
        model("demo:tag", 1, &json!([]), &json!({}))
    ])));
    assert_eq!(codes(&err), [code::DUPLICATE_STABLE_ID]);
    assert_eq!(err.findings[0].pointer, "/models/1/stable_id");
    let err = one_model(&json!([text("a", 1), text("b", 1)]), &json!({}));
    assert_eq!(codes(&err), [code::DUPLICATE_STABLE_ID]);
    assert_eq!(err.findings[0].pointer, "/models/0/fields/1/stable_id");
}

#[test]
fn unknown_targets() {
    let err = one_model(
        &json!([
            field(
                "owner",
                1,
                &json!({"kind": "ref", "target": "demo:nobody"}),
                &json!({})
            ),
            field(
                "tags",
                2,
                &json!({"kind": "ref_many", "target": "demo:nothing"}),
                &json!({})
            )
        ]),
        &json!({}),
    );
    assert_eq!(codes(&err), [code::UNKNOWN_TARGET, code::UNKNOWN_TARGET]);
    assert_eq!(err.findings[0].pointer, "/models/0/fields/0/type/target");
    let ext = manifest(
        "other",
        &json!([]),
        &json!([{"target": "demo:item", "fields": [text("x", 1)]}]),
    );
    let err = refused(&[ext]);
    assert_eq!(codes(&err), [code::UNKNOWN_TARGET]);
    assert_eq!(err.findings[0].pointer, "/extensions/0/target");
}

#[test]
fn unique_on_unknown_or_column_less_fields() {
    let fields = json!([
        text("name", 1),
        field(
            "lines",
            2,
            &json!({"kind": "children", "target": "demo:item", "inverse": "name"}),
            &json!({})
        )
    ]);
    for listed in [json!(["missing"]), json!(["lines"])] {
        let extra = json!({"constraints": [{"kind": "unique", "name": "u", "fields": listed, "message": "m"}]});
        let err = one_model(&fields, &extra);
        assert_eq!(codes(&err), [code::UNIQUE_FIELD]);
        assert_eq!(
            err.findings[0].fix.as_deref(),
            Some("use fields stored on this model: name")
        );
    }
}

#[test]
fn bad_defaults_and_text() {
    let err = one_model(
        &json!([
            field(
                "flag",
                1,
                &json!({"kind": "bool"}),
                &json!({"default": "yes"})
            ),
            field(
                "note",
                2,
                &json!({"kind": "text"}),
                &json!({"help": "bad \u{0} help"})
            )
        ]),
        &json!({}),
    );
    assert_eq!(codes(&err), [code::BAD_VALUE, code::BAD_VALUE]);
    assert_eq!(err.findings[0].pointer, "/models/0/fields/0/default");
    let err = one_model(
        &json!([field(
            "kind",
            1,
            &json!({"kind": "enum", "values": [{"key": "a\u{0}", "label": "A"}]}),
            &json!({})
        )]),
        &json!({}),
    );
    assert_eq!(codes(&err), [code::BAD_VALUE]);
}

#[test]
fn system_column_names_and_taken_names() {
    let err = one_model(&json!([text("version", 1)]), &json!({}));
    assert_eq!(codes(&err), [code::SYSTEM_COLUMN]);
    let err = one_model(&json!([text("name", 1), text("name", 2)]), &json!({}));
    assert_eq!(codes(&err), [code::NAME_TAKEN]);
    assert!(
        err.findings[0]
            .message
            .contains("already used by field demo:item.name")
    );
    let err = refused(&demo(&json!([
        model(
            "demo:item",
            1,
            &json!([field(
                "tags",
                1,
                &json!({"kind": "ref_many", "target": "demo:item"}),
                &json!({})
            )]),
            &json!({})
        ),
        model("demo:item__tags", 2, &json!([]), &json!({}))
    ])));
    // A model can no longer take a link table's name: `__` is reserved for physical names.
    assert_eq!(codes(&err), [code::INVALID_NAME]);
    assert!(err.findings[0].message.contains("contains __"));
}

#[test]
fn renamed_names_stay_taken() {
    let before = demo(&json!([model(
        "demo:item",
        1,
        &json!([text("fee", 1)]),
        &json!({})
    )]));
    let after = demo(&json!([
        model(
            "demo:entry",
            1,
            &json!([text("amount", 1), text("fee", 2)]),
            &json!({})
        ),
        model("demo:item", 2, &json!([]), &json!({}))
    ]));
    let err =
        upgrade(&before, &after, &Retired::default()).expect_err("old names are still in use");
    assert_eq!(codes(&err), [code::NAME_TAKEN, code::NAME_TAKEN]);
    assert!(
        err.findings[0]
            .message
            .contains("would be named \"demo_item\"")
    );
    assert!(err.findings[1].message.contains("column \"fee\""));
}

#[test]
fn retired_ids_are_never_reused() {
    let mut retired = Retired::default();
    retired.models.insert(model_key("demo", 1));
    retired.fields.insert(field_key("demo", 2, "demo", 1));
    let target = demo(&json!([
        model("demo:item", 1, &json!([]), &json!({})),
        model("demo:tag", 2, &json!([text("name", 1)]), &json!({}))
    ]));
    let err = run(&[], &Catalog::default(), &target, &retired).expect_err("reuse is refused");
    assert_eq!(codes(&err), [code::RETIRED_REUSED, code::RETIRED_REUSED]);
}

#[test]
fn decimal_out_of_range() {
    let err = one_model(
        &json!([
            field(
                "a",
                1,
                &json!({"kind": "decimal", "precision": 0, "scale": 0}),
                &json!({})
            ),
            field(
                "b",
                2,
                &json!({"kind": "decimal", "precision": 2, "scale": 3}),
                &json!({})
            )
        ]),
        &json!({}),
    );
    assert_eq!(codes(&err), [code::DECIMAL_RANGE, code::DECIMAL_RANGE]);
}

#[test]
fn required_set_null_reference() {
    let err = one_model(
        &json!([field(
            "parent",
            1,
            &json!({"kind": "ref", "target": "demo:item", "on_delete": "set_null"}),
            &json!({"required": true})
        )]),
        &json!({}),
    );
    assert_eq!(codes(&err), [code::SET_NULL_REQUIRED]);
    assert_eq!(err.findings[0].pointer, "/models/0/fields/0/type/on_delete");
}

#[test]
fn check_constraints_wait_for_the_filter_compiler() {
    let extra = json!({"constraints": [{"kind": "check", "name": "named",
                                       "filter": ["name", "!=", null], "message": "m"}]});
    let err = one_model(&json!([text("name", 1)]), &extra);
    assert_eq!(codes(&err), [code::CHECK_UNSUPPORTED]);
    assert_eq!(err.findings[0].pointer, "/models/0/constraints/0");
}

#[test]
fn every_finding_is_reported_and_described() {
    let err = one_model(&json!([text("Order", 1), text("version", 2)]), &json!({}));
    assert_eq!(err.findings.len(), 2);
    assert!(
        err.findings
            .iter()
            .all(|f| f.severity == Severity::Error && f.module == "demo")
    );
    let text = err.to_string();
    assert!(
        text.starts_with("schema plan refused with 2 error(s)"),
        "{text}"
    );
    assert!(text.contains("ZN-M001 demo/models/0/fields/0"), "{text}");
}

#[test]
fn installed_manifest_problems_are_marked() {
    let broken = demo(&json!([
        model("demo:item", 1, &json!([]), &json!({})),
        model("demo:tag", 1, &json!([]), &json!({}))
    ]));
    let err = run(&broken, &Catalog::default(), &[], &Retired::default()).expect_err("refused");
    assert!(err.findings[0].message.starts_with("installed manifest: "));
}
