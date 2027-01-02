use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::json;
use zn_engine::manifest::Manifest;
use zn_engine::physical::{FieldKey, ModelKey};
use zn_schema::{Ids, PlanInput, Retired};
use zn_sql::ddl::PrimaryKey;

use super::*;
use crate::apply::plan_sha256;
use crate::release::State;

/// `path` of the repository.
fn repository(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn ident(s: &str) -> Ident {
    Ident::new(s).unwrap_or_else(|e| panic!("{e}"))
}

fn role(name: &str) -> AppRole {
    AppRole::new(ident(name)).unwrap_or_else(|e| panic!("{e}"))
}

/// The manifests of a planner fixture (`crates/zn-schema/tests/fixtures`).
fn fixture(name: &str) -> Vec<Manifest> {
    let path = repository("crates/zn-schema/tests/fixtures").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The ids the fixture `upgrade.json` retires of `every_kind.json`.
fn upgrade_retired() -> Retired {
    let model = |stable_id| ModelKey {
        module: "demo".to_owned(),
        stable_id,
    };
    let mut retired = Retired::default();
    retired.models.insert(model(7));
    retired.fields.extend([3, 23].map(|stable_id| FieldKey {
        model: model(2),
        declared_by: "demo".to_owned(),
        stable_id,
    }));
    retired
}

/// The built modules under `folders`.
fn built(folders: &[&str]) -> (Vec<Manifest>, Retired) {
    let folders: Vec<PathBuf> = folders.iter().map(|f| repository(f)).collect();
    let modules = crate::load_path(&folders).unwrap_or_else(|e| panic!("{e}"));
    let retired = crate::source::retired(&modules);
    (modules.into_iter().map(|m| m.manifest).collect(), retired)
}

/// The plan from `state` to `target`, and the state after it.
fn planned(state: &State, target: &[Manifest], retired: &Retired, ids: Ids) -> (Plan, State) {
    let catalog = state.catalog().unwrap_or_else(|e| panic!("{e}"));
    let held = state.held_path_indexes().unwrap_or_else(|e| panic!("{e}"));
    let plan = zn_schema::plan(&PlanInput {
        installed: &state.installed,
        catalog: &catalog,
        target,
        retired,
        app_role: &role("zn_app"),
        path_indexes: Some(&held),
        path_indexes_recorded: None,
        older_files: false,
        numbered_held: false,
        ids,
        keep_path_indexes: false,
    })
    .unwrap_or_else(|e| panic!("{e}"));
    let next = state.next(target, retired, &plan.catalog);
    (plan, next)
}

/// One module `demo` of one model `demo:item` holding `fields`, with `extra` keys.
fn item(fields: &Value, extra: &Value) -> Vec<Manifest> {
    let mut model = json!({"id": "demo:item", "stable_id": 1, "label": "Item", "help": "An item",
                           "fields": fields});
    if let (Some(model), Some(extra)) = (model.as_object_mut(), extra.as_object()) {
        model.extend(extra.clone());
    }
    let manifest = json!({"format": 1,
        "module": {"name": "demo", "version": "0.1.0", "framework": "^0.1", "label": "Demo",
                   "summary": "Steps fixture"},
        "models": [model]});
    vec![serde_json::from_value(manifest).unwrap_or_else(|e| panic!("{e}"))]
}

fn text(name: &str, id: u32, more: &Value) -> Value {
    let mut field = json!({"name": name, "stable_id": id, "label": name, "help": "",
                           "type": {"kind": "string"}, "pii": false});
    if let (Some(field), Some(more)) = (field.as_object_mut(), more.as_object()) {
        field.extend(more.clone());
    }
    field
}

/// Plans that together hold every kind of step the planner emits: the shipped modules with
/// each version of the upgrade fixture, every field kind and its upgrade, and one model
/// whose fields lose their bound, default, index and reference.
fn plans() -> Vec<Plan> {
    let mut plans = Vec::new();
    let mut chain = |steps: &[(Vec<Manifest>, Retired)]| {
        let mut state = State::default();
        for (target, retired) in steps {
            let (plan, next) = planned(&state, target, retired, Ids::Adopt);
            plans.push(plan);
            state = next;
        }
    };
    chain(&[
        built(&["modules"]),
        built(&["modules", "spec/upgrade/fixture/1"]),
        built(&["modules", "spec/upgrade/fixture/2"]),
        built(&["modules", "spec/upgrade/fixture/3"]),
    ]);
    chain(&[
        (fixture("every_kind.json"), Retired::default()),
        (fixture("upgrade.json"), upgrade_retired()),
    ]);
    let before = item(
        &json!([
            text("name", 1, &json!({"type": {"kind": "string", "max": 40}, "required": true,
                                    "default": "it's \\ \u{1F980}\n"})),
            text("code", 2, &json!({"index": true})),
            {"name": "parent", "stable_id": 3, "label": "Parent", "help": "",
             "type": {"kind": "ref", "target": "demo:item"}},
        ]),
        &json!({"order": [{"field": "name"}],
                "constraints": [{"kind": "unique", "name": "code_unique", "fields": ["code"],
                                 "message": "Each code once"}]}),
    );
    let after = item(
        &json!([text("name", 1, &json!({})), text("code", 2, &json!({}))]),
        &json!({}),
    );
    chain(&[(before, Retired::default()), (after, Retired::default())]);
    plans
}

/// `plan`'s steps stored, then read back from the text of the document.
fn there_and_back(plan: &Plan) -> Result<Vec<Step>, NotRecorded> {
    let sha = plan_sha256(plan);
    let stored = to_json(plan, &sha).unwrap_or_else(|e| panic!("{e}"));
    let text = stored.to_string();
    let stored: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}"));
    read(&sha, Some(&stored))
}

fn plan_of(steps: Vec<Step>) -> Plan {
    Plan {
        lock_timeout_ms: zn_schema::LOCK_TIMEOUT_MS,
        steps,
        catalog: vec![],
        warnings: vec![],
        disabled: vec![],
    }
}

fn step(stage: Stage, op: DdlOp) -> Step {
    Step {
        op,
        stage,
        phase: stage.phase(),
        risk: Risk::R0,
        subject: "demo:item".to_owned(),
        reason: "a reason".to_owned(),
    }
}

fn drop_index() -> Step {
    step(
        Stage::DropIndex,
        DdlOp::DropIndex {
            name: ident("demo_item__code__uq"),
        },
    )
}

/// The document of `steps`, and the hash it is of.
fn stored(steps: Vec<Step>) -> (Value, String) {
    let plan = plan_of(steps);
    let sha = plan_sha256(&plan);
    let doc = to_json(&plan, &sha).unwrap_or_else(|e| panic!("{e}"));
    (doc, sha)
}

/// The document of `steps` without the checks of [`to_json`], as a damaged one could be.
fn unchecked(steps: &[Step]) -> (Value, String) {
    let sha = plan_sha256(&plan_of(steps.to_vec()));
    let steps = steps
        .iter()
        .map(|s| StoredStep::of(s).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    let doc = serde_json::to_value(Stored {
        v: VERSION,
        plan_sha256: sha.clone(),
        steps,
    });
    (doc.unwrap_or_else(|e| panic!("{e}")), sha)
}

fn cause(sha: &str, doc: &Value) -> String {
    match read(sha, Some(doc)) {
        Err(NotRecorded(why)) => why,
        Ok(steps) => panic!("read as recorded: {steps:?}"),
    }
}

#[test]
fn every_op_the_planner_emits_reads_back() {
    let plans = plans();
    let mut stages: BTreeSet<Stage> = BTreeSet::new();
    let mut kinds: BTreeSet<String> = BTreeSet::new();
    for plan in &plans {
        let back = there_and_back(plan).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(back, plan.steps);
        assert_eq!(plan_sha256(&plan_of(back)), plan_sha256(plan));
        stages.extend(plan.steps.iter().map(|s| s.stage));
        let (doc, _) = stored(plan.steps.clone());
        let steps = doc["steps"].as_array().map_or(&[][..], Vec::as_slice);
        kinds.extend(
            steps
                .iter()
                .filter_map(|s| s["op"]["kind"].as_str().map(str::to_owned)),
        );
    }
    assert_eq!(stages.len(), 13, "every stage is planned: {stages:?}");
    assert_eq!(
        kinds.iter().map(String::as_str).collect::<Vec<_>>(),
        [
            "add_check",
            "add_column",
            "add_foreign_key",
            "comment",
            "create_index",
            "create_link_table",
            "create_partial_index",
            "create_table",
            "drop_constraint",
            "drop_index",
            "drop_not_null",
            "identity_always",
            "set_default",
            "validate_constraint",
        ]
    );
}

#[test]
fn every_type_and_default_reads_back() {
    let types = [
        ColumnType::Text,
        ColumnType::Boolean,
        ColumnType::Bigint,
        ColumnType::Numeric(None),
        ColumnType::Numeric(Some((12, 2))),
        ColumnType::Date,
        ColumnType::Timestamptz,
        ColumnType::Jsonb,
        ColumnType::Bytea,
        ColumnType::Int4Array,
    ];
    let text = |s: &str| SqlText::new(s).unwrap_or_else(|| panic!("text"));
    let defaults = [
        DefaultExpr::Value(Literal::Bool(true)),
        DefaultExpr::Value(Literal::Int(i64::MIN)),
        DefaultExpr::Value(Literal::Decimal(
            Decimal::new("-1234567890123456789.10").unwrap_or_else(|| panic!("decimal")),
        )),
        DefaultExpr::Value(Literal::Text(text(""))),
        DefaultExpr::Now,
        DefaultExpr::SessionUser,
    ];
    let column = |ty, default| Column {
        name: ident("c"),
        ty,
        not_null: false,
        default,
    };
    let mut steps = vec![step(
        Stage::CreateTable,
        DdlOp::CreateTable(CreateTable {
            table: ident("t"),
            columns: [Generated::Always, Generated::ByDefault]
                .map(|generated| {
                    TableColumn::Identity(Identity {
                        column: ident("id"),
                        sequence: ident("t__id__seq"),
                        start: 1,
                        generated,
                    })
                })
                .into_iter()
                .chain(types.map(|ty| TableColumn::Plain(column(ty, None))))
                .collect(),
            primary_key: PrimaryKey {
                name: ident("t__id__pk"),
                columns: vec![ident("tenant_id"), ident("id")],
            },
            checks: vec![],
            app_role: role("zn_app"),
        }),
    )];
    let add = |column| {
        let op = DdlOp::AddColumn {
            table: ident("t"),
            column,
        };
        step(Stage::AddColumn, op)
    };
    steps.extend(types.map(|ty| add(column(ty, None))));
    steps.extend(defaults.map(|d| add(column(ColumnType::Text, Some(d)))));
    for (i, risk) in [Risk::R0, Risk::R1, Risk::R2, Risk::R3]
        .into_iter()
        .enumerate()
    {
        steps[i].risk = risk;
    }
    let plan = plan_of(steps);
    assert_eq!(there_and_back(&plan), Ok(plan.steps));
}

#[test]
fn every_check_and_delete_action_reads_back() {
    let text = |s: &str| SqlText::new(s).unwrap_or_else(|| panic!("text"));
    let c = || ident("c");
    let checks = [
        Check::MaxChars {
            column: c(),
            max: 9,
        },
        Check::OneOf {
            column: c(),
            values: vec![text("a"), text("b'")],
        },
        Check::Octets {
            column: c(),
            min: 1,
            max: 2,
        },
        Check::AtLeast {
            column: c(),
            min: -1,
        },
        Check::Between {
            column: c(),
            min: 0,
            max: i64::MAX,
        },
        Check::JsonOctets {
            column: c(),
            max: 7,
        },
    ];
    let mut steps = Vec::from(checks.map(|check| {
        let op = DdlOp::AddCheck {
            table: ident("t"),
            check: NamedCheck {
                name: ident("t__c__ck"),
                check,
            },
            replace: true,
        };
        step(Stage::Check, op)
    }));
    let actions = [
        OnDelete::Restrict,
        OnDelete::Cascade,
        OnDelete::SetNull(vec![c()]),
    ];
    steps.extend(actions.map(|on_delete| {
        let op = DdlOp::AddForeignKey(ForeignKey {
            table: ident("t"),
            name: ident("t__c__fk"),
            columns: vec![ident("tenant_id"), c()],
            ref_table: ident("u"),
            ref_columns: vec![ident("tenant_id"), ident("id")],
            on_delete,
            replace: false,
        });
        step(Stage::ForeignKey, op)
    }));
    let plan = plan_of(steps);
    assert_eq!(there_and_back(&plan), Ok(plan.steps));
}

/// `jsonb` keeps a number's value, not how it was written, so a JSON default is stored as its text.
#[test]
fn json_defaults_survive_jsonb() {
    let value: Value =
        serde_json::from_str(r#"{"b": [1.10, 1e21, 0.1], "a": "\u00e9\n"}"#).unwrap_or_default();
    let default = Json::new(&value).unwrap_or_else(|| panic!("json"));
    let add = step(
        Stage::AddColumn,
        DdlOp::AddColumn {
            table: ident("t"),
            column: Column {
                name: ident("c"),
                ty: ColumnType::Jsonb,
                not_null: false,
                default: Some(DefaultExpr::Value(Literal::Json(default.clone()))),
            },
        },
    );
    let (mut doc, sha) = stored(vec![add.clone()]);
    let at = "/steps/0/op/column/default/json";
    assert_eq!(
        doc.pointer(at).and_then(Value::as_str),
        Some(default.text().as_str()),
        "a string, which jsonb keeps as it is"
    );
    assert_eq!(read(&sha, Some(&doc)), Ok(vec![add]));
    // Kept byte for byte: a text this printer would print otherwise is not printed again.
    if let Some(text) = doc.pointer_mut(at) {
        *text = json!("{\"b\":1.10}");
    }
    let back = read(&sha, Some(&doc)).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(
        back[0].op.statements().concat().contains("{\"b\":1.10}"),
        "{:?}",
        back[0].op.statements()
    );
    for bad in ["{", r#"{"a": "\u0000"}"#] {
        if let Some(text) = doc.pointer_mut(at) {
            *text = json!(bad);
        }
        assert!(cause(&sha, &doc).contains("not JSON"), "{bad}");
    }
}

#[test]
fn an_unknown_kind_or_version_is_not_recorded() {
    let (doc, sha) = stored(vec![drop_index()]);
    assert_eq!(read(&sha, Some(&doc)), Ok(vec![drop_index()]));
    assert_eq!(
        read(&sha, None),
        Err(NotRecorded("it recorded no steps".to_owned()))
    );
    for v in [json!(2), json!("1"), json!(null)] {
        let mut other = doc.clone();
        other["v"] = v;
        assert!(cause(&sha, &other).contains("not of the form 1"));
    }
    assert!(cause(&sha, &json!([])).contains("not of the form 1"));
    // A kind, a stage, a risk or a key a later framework added.
    for (at, value) in [
        ("/steps/0/op/kind", json!("fill")),
        ("/steps/0/stage", json!("later")),
        ("/steps/0/risk", json!("r9")),
        (
            "/steps/0/op",
            json!({"kind": "drop_index", "name": "a", "more": 1}),
        ),
        ("/steps/0/op", json!({"kind": "drop_index"})),
        // A null is written, so a key left out is damage, never a null.
        (
            "/steps/0/op",
            json!({"kind": "comment", "table": "t", "text": "x"}),
        ),
        (
            "/steps/0/op",
            json!({"kind": "set_default", "table": "t", "column": "c"}),
        ),
        (
            "/steps/0/op",
            json!({"kind": "add_column", "table": "t",
                   "column": {"name": "c", "type": "text", "not_null": false}}),
        ),
        ("/steps/0", json!({"stage": "drop_index"})),
        ("/steps", json!(null)),
    ] {
        let mut other = doc.clone();
        match other.pointer_mut(at) {
            Some(place) => *place = value,
            None => panic!("{at}"),
        }
        assert!(cause(&sha, &other).contains("cannot be read"), "{at}");
    }
}

#[test]
fn steps_of_another_plan_are_not_recorded() {
    let (doc, _) = stored(vec![drop_index()]);
    assert_eq!(cause("another", &doc), "its steps are of another plan");
}

#[test]
fn a_step_out_of_its_stage_is_refused() {
    let set = |default| DdlOp::SetDefault {
        table: ident("t"),
        column: ident("c"),
        default,
    };
    let drop = || DdlOp::DropIndex { name: ident("i") };
    let constraint = || DdlOp::DropConstraint {
        table: ident("t"),
        name: ident("t__c__ck"),
    };
    let now = || Some(DefaultExpr::Now);
    for (stage, op, taken) in [
        (Stage::DropDefault, set(None), true),
        (Stage::DropDefault, set(now()), false),
        (Stage::AlterColumn, set(now()), true),
        (Stage::AlterColumn, set(None), false),
        (Stage::DropForeignKey, constraint(), true),
        (Stage::Check, constraint(), true),
        (Stage::ForeignKey, constraint(), false),
        (Stage::DropForeignKey, drop(), false),
        (Stage::DropIndex, drop(), true),
        (Stage::DropUnboundIndex, drop(), true),
        (Stage::Index, drop(), false),
        (Stage::DropIndex, constraint(), false),
        (Stage::CreateTable, drop(), false),
        (Stage::AddColumn, drop(), false),
        (Stage::Comment, drop(), false),
        (Stage::Validate, drop(), false),
        (Stage::IdsAlways, drop(), false),
    ] {
        // Refused before it is stored, too: it would never be read back.
        let one = vec![step(stage, op.clone())];
        let refused = to_json(&plan_of(one.clone()), "").err();
        assert_eq!(
            refused.as_ref().map(InstallError::code),
            (!taken).then_some("ZN-M079"),
            "{stage:?} {op:?}"
        );
        let (doc, sha) = unchecked(&one);
        match read(&sha, Some(&doc)) {
            Ok(steps) => assert!(taken, "{stage:?} took {steps:?}"),
            Err(NotRecorded(why)) => {
                assert!(!taken, "{stage:?} refused {op:?}: {why}");
                assert!(why.contains("does not take"), "{why}");
            }
        }
    }
    // A stage never comes after a later one.
    let back = vec![drop_index(), step(Stage::DropDefault, set(None))];
    let refused = to_json(&plan_of(back.clone()), "").err();
    assert_eq!(refused.as_ref().map(InstallError::code), Some("ZN-M079"));
    let (doc, sha) = unchecked(&back);
    assert!(cause(&sha, &doc).contains("after a later stage"));
}

#[test]
fn a_bad_name_is_refused() {
    for (at, value, why) in [
        ("/steps/0/op/name", json!("Bad Name"), "Bad Name"),
        ("/steps/0/op/name", json!(""), "cannot be read"),
        (
            "/steps/0/op",
            json!({"kind": "create_link_table", "table": "t", "source": "a", "target": "b",
                   "primary_key": "p", "app_role": "public"}),
            "ZN-S340",
        ),
        (
            "/steps/0/op",
            json!({"kind": "comment", "table": "t", "column": null, "text": "a\u{0}"}),
            "NUL",
        ),
        (
            "/steps/0/op",
            json!({"kind": "set_default", "table": "t", "column": "c",
                   "default": {"decimal": "1e3"}}),
            "not a decimal",
        ),
    ] {
        let (mut doc, sha) = stored(vec![drop_index()]);
        match doc.pointer_mut(at) {
            Some(place) => *place = value,
            None => panic!("{at}"),
        }
        let cause = cause(&sha, &doc);
        assert!(cause.contains(why), "{cause}");
    }
}

#[test]
fn an_op_the_planner_never_emits_has_no_stored_form() {
    let index = DdlOp::CreatePartialIndex(PartialIndex {
        index: Index {
            name: ident("i"),
            table: ident("t"),
            columns: vec![ident("c")],
            unique: false,
            desc_nulls_last: vec![],
        },
        filter: IndexFilter::OneOf {
            column: ident("c"),
            values: vec![],
        },
    });
    // No stage takes a number's key yet: the planner makes none (#982).
    let key = zn_sql::ddl::NumberKey::new(
        ident("t__price__nk"),
        ident("t"),
        ident("price"),
        ident("price__nk"),
    );
    let Ok(key) = key else {
        panic!("a number's key");
    };
    for op in [index, DdlOp::NumberKey(key)] {
        let plan = plan_of(vec![step(Stage::Index, op)]);
        let refused = to_json(&plan, "x").err().map(|e| (e.code(), e.to_string()));
        let Some((code, text)) = refused else {
            panic!("stored");
        };
        assert_eq!(code, "ZN-M079");
        assert!(text.contains("has no stored form"), "{text}");
    }
}

#[test]
fn a_release_planned_for_another_role_is_refused() {
    let link = step(
        Stage::CreateTable,
        DdlOp::CreateLinkTable {
            table: ident("t"),
            source: ident("a"),
            target: ident("b"),
            primary_key: ident("p"),
            app_role: role("zn_app"),
        },
    );
    let steps = [link, drop_index()];
    assert!(same_role(4, &steps, &role("zn_app")).is_ok());
    assert!(same_role(4, &steps[1..], &role("zn_other")).is_ok());
    let refused = same_role(4, &steps, &role("zn_other")).err();
    assert_eq!(refused.as_ref().map(InstallError::code), Some("ZN-M079"));
    let text = refused.map_or_else(String::new, |e| e.to_string());
    assert!(text.contains("release 4 was planned for"), "{text}");
}
