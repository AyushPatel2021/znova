//! Caller checks built without a database: when a write runs one (the `runs` vectors of
//! `spec/vectors/checks.json`), which failure answers, and the `ZN-H950` body for each place.

use serde_json::{Value as Json, json};
use zn_engine::compile::{Access, Ctx, Date};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_engine::registry::{Field, Operation, Registry};

use super::*;

const ITEM: &str = "vectors:item";

fn vectors() -> Json {
    let text = include_str!("../../../../../spec/vectors/checks.json");
    serde_json::from_str(text).unwrap_or(Json::Null)
}

/// The vectors' module with `checks` (`(name, filter, field)`) as the caller checks of its item, in
/// that order.
fn registry(checks: &[(&str, Json, Option<&str>)]) -> Registry {
    let mut module = vectors()["module"].clone();
    module["models"][0]["constraints"] = checks
        .iter()
        .map(|(name, filter, field)| {
            let mut c = json!({
                "kind": "caller", "name": name, "filter": filter, "message": format!("{name} fails"),
            });
            if let Some(field) = field {
                c["field"] = json!(field);
            }
            c
        })
        .collect();
    let manifest: Result<Manifest, _> = serde_json::from_value(module);
    let manifests: Vec<Manifest> = manifest.into_iter().collect();
    assert_eq!(manifests.len(), 1, "the vectors' module reads");
    crate::load_registry(&manifests, &Catalog::default(), false)
        .unwrap_or_else(|e| panic!("the vectors' registry: {e}"))
}

fn item(reg: &Registry) -> &Model {
    reg.model(ITEM).unwrap_or_else(|| panic!("no {ITEM}"))
}

/// An update of `model` naming the stored fields `sets` (only the names matter here).
fn changes<'m>(model: &'m Model, sets: &[&str]) -> Changes<'m> {
    let fields: Vec<&Field> = sets
        .iter()
        .map(|s| model.field(s).unwrap_or_else(|| panic!("no field {s}")))
        .collect();
    Changes {
        columns: Vec::new(),
        values: Vec::new(),
        fields,
        links: Vec::new(),
        refs: Vec::new(),
        children: Vec::new(),
        files: Vec::new(),
    }
}

#[test]
fn every_runs_vector_gives_whether_the_write_runs_the_check() {
    let cases = vectors()["runs"].as_array().cloned().unwrap_or_default();
    assert!(!cases.is_empty(), "the runs vectors");
    for case in cases {
        let name = case["name"].as_str().unwrap_or_default();
        let reg = registry(&[("only", case["filter"].clone(), None)]);
        let model = item(&reg);
        let sets: Vec<&str> = case["sets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Json::as_str)
            .collect();
        let fires = if case["op"] == "create" {
            on_create(model)
        } else {
            on_update(model, &changes(model, &sets))
        };
        let want = case["runs"].as_bool().unwrap_or_default();
        assert_eq!(fires, if want { vec![0] } else { vec![] }, "{name}");
    }
}

#[test]
fn a_model_without_caller_checks_runs_nothing() {
    let reg = registry(&[]);
    let model = item(&reg);
    assert_eq!(on_create(model), Vec::<usize>::new());
    assert_eq!(
        on_update(model, &changes(model, &["company", "name"])),
        Vec::<usize>::new()
    );
}

#[test]
fn a_create_runs_every_check_and_an_update_those_it_reaches_in_order() {
    let reg = registry(&[
        ("by_owner", json!(["owner", "=", { "$ctx": "user" }]), None),
        (
            "by_company",
            json!(["company", "in", { "$ctx": "companies" }]),
            None,
        ),
    ]);
    let model = item(&reg);
    assert_eq!(on_create(model), vec![0, 1]);
    assert_eq!(on_update(model, &changes(model, &["company"])), vec![1]);
    assert_eq!(
        on_update(model, &changes(model, &["company", "owner"])),
        vec![0, 1]
    );
    assert_eq!(
        on_update(model, &changes(model, &["name"])),
        Vec::<usize>::new()
    );
}

/// A series date the write filled adds the checks that read it to those the update runs, in
/// constraint order and each once; a row it filled nothing on keeps them as they are.
#[test]
fn a_filled_date_adds_the_checks_that_read_it() {
    let reg = registry(&[
        ("by_owner", json!(["owner", "=", { "$ctx": "user" }]), None),
        (
            "by_company",
            json!(["company", "in", { "$ctx": "companies" }]),
            None,
        ),
    ]);
    let model = item(&reg);
    // The names alone decide, so `owner` stands for the date.
    let runs = |update: &str, filled: &[&str]| {
        let mut runs = on_update(model, &changes(model, &[update]));
        on_filled(model, &mut runs, filled);
        runs
    };
    assert_eq!(runs("company", &["owner"]), vec![0, 1]);
    assert_eq!(runs("owner", &["owner"]), vec![0]);
    assert_eq!(runs("company", &[]), vec![1]);
    assert_eq!(runs("name", &["name"]), Vec::<usize>::new());
}

/// The vectors' user's update scope of the item, as a role run.
fn scope(reg: &Registry) -> Scope {
    let ctx = Ctx::role_run(1, Date::new(2026, 1, 1).unwrap_or_else(|| panic!("a date")));
    let roles = reg.role_set(["vectors:user"]);
    match Compiler::new(reg, &ctx).scope(item(reg).handle(), &roles, Operation::Update, None) {
        Ok(Access::Allow(scope)) => scope,
        other => panic!("no update scope: {other:?}"),
    }
}

/// A statement whose branches judge `model`'s checks `indexes` in that order.
fn statement<'a>(model: &'a Model, indexes: &[usize]) -> Statement<'a> {
    Statement {
        query: Failing {
            tenant: zn_sql::query::TenantId(1),
            checks: Vec::new(),
        },
        judging: indexes
            .iter()
            .map(|&index| Judging {
                model,
                index,
                rows: Vec::new(),
            })
            .collect(),
    }
}

#[test]
fn the_lowest_position_answers_then_the_first_check_in_constraint_order() {
    let reg = registry(&[
        (
            "first",
            json!(["owner", "=", { "$ctx": "user" }]),
            Some("owner"),
        ),
        (
            "second",
            json!(["company", "in", { "$ctx": "companies" }]),
            Some("company"),
        ),
    ]);
    let model = item(&reg);
    let s = scope(&reg);
    let written: Vec<Written<'_>> = (0..3)
        .map(|op| Written {
            model,
            scope: &s,
            id: 10 + i64::from(op),
            at: op,
            spot: Spot::Op {
                index: usize::try_from(op).unwrap_or(usize::MAX),
                label: None,
            },
            fires: &[],
        })
        .collect();
    // Branches in the order the rows met them: `second` first.
    let st = statement(model, &[1, 0]);
    let check = |found: &[(usize, u32)]| {
        st.refusal(found, &written)
            .and_then(|e| e.extra.map(|x| x.1["check"].clone()))
    };
    assert_eq!(
        check(&[(0, 2), (1, 1)]),
        Some(json!("first")),
        "position 1 first"
    );
    assert_eq!(
        check(&[(0, 1), (1, 2)]),
        Some(json!("second")),
        "position 1 first"
    );
    assert_eq!(
        check(&[(0, 2), (1, 2)]),
        Some(json!("first")),
        "a tie: constraint order"
    );
    assert_eq!(check(&[]), None, "every row passed");
    assert_eq!(check(&[(7, 0)]), None, "a branch it did not send");
}

#[test]
fn the_refusal_points_at_its_place_and_names_the_check_never_an_id() {
    let reg = registry(&[
        (
            "with_field",
            json!(["company", "in", { "$ctx": "companies" }]),
            Some("company"),
        ),
        ("no_field", json!(["owner", "=", { "$ctx": "user" }]), None),
    ]);
    let model = item(&reg);
    let body = |index: usize, spot: Option<Spot<'_>>| {
        let e = refusal(model, index, spot);
        (
            e.status,
            e.code,
            e.message.clone(),
            e.pointer.clone(),
            e.extra.map(|x| (x.0, x.1)),
        )
    };
    let member = |extra: Json| Some(("caller_check", extra));
    assert_eq!(
        body(0, Some(Spot::Values)),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "ZN-H950",
            "with_field fails".to_owned(),
            Some("/values/company".to_owned()),
            member(json!({ "model": ITEM, "check": "with_field", "field": "company" })),
        )
    );
    assert_eq!(
        body(
            0,
            Some(Spot::Child {
                field: "kids/x",
                index: 3
            })
        )
        .3,
        Some("/values/kids~1x/3/company".to_owned()),
        "a child's place, escaped"
    );
    assert_eq!(
        body(
            1,
            Some(Spot::Op {
                index: 4,
                label: Some("n")
            })
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "ZN-H950",
            "no_field fails".to_owned(),
            Some("/ops/4/values".to_owned()),
            member(json!({ "model": ITEM, "check": "no_field", "op": 4, "label": "n" })),
        )
    );
    assert_eq!(
        body(
            1,
            Some(Spot::Op {
                index: 0,
                label: None
            })
        )
        .4,
        member(json!({ "model": ITEM, "check": "no_field", "op": 0 }))
    );
    assert_eq!(body(1, None).3, Some("/values".to_owned()));
    assert_eq!(
        body(9, None).1,
        crate::error::code::INTERNAL,
        "no such check"
    );
}

#[test]
fn a_judged_write_set_row_keeps_its_op_and_label() {
    let reg = registry(&[("c", json!(["company", "in", { "$ctx": "companies" }]), None)]);
    let model = item(&reg);
    let judged = Judged {
        model,
        scope: scope(&reg),
        id: 5,
        op: 2,
        label: Some("t".to_owned()),
        fires: vec![0],
    };
    let w = judged.written();
    assert_eq!((w.id, w.at, w.fires), (5, 2, &[0][..]));
    assert_eq!(
        w.spot,
        Spot::Op {
            index: 2,
            label: Some("t")
        }
    );
}
