//! Indexes for declared paths (CLAUDE.md rule 18, docs/decisions.md section 5 "Indexes for declared
//! paths"): what the plan creates and drops, that a second plan changes nothing, and that every path
//! `zn_engine::paths` calls covered is served by an index the plan really creates, over the shipped
//! modules and the examples.

#![cfg(test)]

mod common;

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Value, json};
use zn_engine::manifest::Manifest;
use zn_engine::paths::{Cover, Leaf, needs};
use zn_engine::physical::{Catalog, ModelKey};
use zn_schema::{CatalogChange, PathIndex, Phase, Plan, Retired, Risk, Stage};
use zn_sql::Ident;
use zn_sql::ddl::DdlOp;

use common::{catalog_after, field, model, model_key, paths_after, run_with, sql};

/// `demo:item` sorted by `ordered_at`, with a rule on `state`, a schedule on `quoted_on` and
/// `region`, and fields an index already covers (`number` unique, `code` index, `owner` a ref).
fn demo(order: &Value, rules: &Value) -> Vec<Manifest> {
    let fields = json!([
        field(
            "number",
            1,
            &json!({"kind": "string", "max": 32}),
            &json!({"pii": false})
        ),
        field(
            "code",
            2,
            &json!({"kind": "string", "max": 8}),
            &json!({"pii": false, "index": true})
        ),
        field(
            "owner",
            3,
            &json!({"kind": "ref", "target": "demo:item"}),
            &json!({})
        ),
        field(
            "ordered_at",
            4,
            &json!({"kind": "datetime"}),
            &json!({"pii": false})
        ),
        field(
            "state",
            5,
            &json!({"kind": "enum", "values": [{"key": "draft", "label": "Draft"}]}),
            &json!({})
        ),
        field(
            "quoted_on",
            6,
            &json!({"kind": "date"}),
            &json!({"pii": false})
        ),
        field(
            "region",
            7,
            &json!({"kind": "string", "max": 20}),
            &json!({"pii": false})
        ),
        field("notes", 8, &json!({"kind": "text"}), &json!({"pii": false}))
    ]);
    let extra = json!({
        "order": order,
        "constraints": [{"kind": "unique", "name": "number_unique", "fields": ["number"],
                         "message": "Each number once"}]
    });
    let manifest = json!({
        "format": 1,
        "module": {"name": "demo", "version": "0.1.0", "framework": "^0.1", "label": "Demo",
                   "summary": "test module"},
        "models": [model("demo:item", 1, &fields, &extra)],
        "rules": rules,
        "schedules": [{"name": "sweep", "label": "Sweep", "help": "Old quotes", "cron": "0 * * * *",
                       "function": "sweep", "run_as": "demo:user", "model": "demo:item",
                       "filter": {"and": [["quoted_on", "<", {"$date": "today-30d"}],
                                          ["region", "=", "north"]]}}]
    });
    vec![serde_json::from_value(manifest).unwrap_or_else(|e| panic!("{e}"))]
}

fn full() -> Vec<Manifest> {
    demo(
        &json!([{"field": "ordered_at", "desc": true}, {"field": "number"}]),
        &json!([{"name": "drafts", "model": "demo:item", "ops": {"read": true},
                 "filter": {"or": [["state", "=", "draft"], ["owner", "=", {"$ctx": "user"}],
                                   ["number", "in", ["1"]], ["code", "=", "x"],
                                   ["notes", "!=", null]]}}]),
    )
}

fn plan(
    installed: &[Manifest],
    target: &[Manifest],
    held: Option<&BTreeSet<PathIndex>>,
) -> (Plan, Catalog) {
    let catalog = if installed.is_empty() {
        Catalog::default()
    } else {
        let none = BTreeSet::new();
        let first = run_with(
            &[],
            &Catalog::default(),
            installed,
            &Retired::default(),
            Some(&none),
        );
        catalog_after(
            &first.unwrap_or_else(|e| panic!("{e}")),
            &Catalog::default(),
        )
    };
    let planned = run_with(installed, &catalog, target, &Retired::default(), held)
        .unwrap_or_else(|e| panic!("{e}"));
    (planned, catalog)
}

fn ident(s: &str) -> Ident {
    Ident::new(s).unwrap_or_else(|e| panic!("{e}"))
}

fn held(columns: &[&str]) -> BTreeSet<PathIndex> {
    columns
        .iter()
        .map(|c| PathIndex {
            model: model_key("demo", 1),
            column: ident(c),
        })
        .collect()
}

/// Every index the plan creates for a declared path: its name and columns.
fn created(plan: &Plan) -> Vec<(String, Vec<String>)> {
    plan.steps
        .iter()
        .filter_map(|s| match &s.op {
            DdlOp::CreateIndex(i) if i.name.as_str().ends_with("__px") => Some((
                i.name.as_str().to_owned(),
                i.columns.iter().map(|c| c.as_str().to_owned()).collect(),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn a_fresh_plan_indexes_each_uncovered_path_once() {
    let none = BTreeSet::new();
    let (fresh, _) = plan(&[], &full(), Some(&none));
    let cols = |c: &str| vec!["tenant_id".to_owned(), c.to_owned(), "id".to_owned()];
    assert_eq!(
        created(&fresh),
        [
            ("demo_item__ordered_at__px".to_owned(), cols("ordered_at")),
            ("demo_item__quoted_on__px".to_owned(), cols("quoted_on")),
            ("demo_item__region__px".to_owned(), cols("region")),
            ("demo_item__state__px".to_owned(), cols("state")),
        ],
        "number (unique), code (index), owner (ref) and notes (a negation) need none"
    );
    let px: Vec<_> = fresh
        .steps
        .iter()
        .filter(|s| matches!(&s.op, DdlOp::CreateIndex(i) if i.name.as_str().ends_with("__px")))
        .collect();
    assert!(
        px.iter()
            .all(|s| s.stage == Stage::Index && s.risk == Risk::R0)
    );
    let notes: Vec<String> = px.iter().map(|s| s.note()).collect();
    assert_eq!(
        notes.first().map(String::as_str),
        Some("expand R0 demo:item.ordered_at: declared path: the default order")
    );
    assert!(notes.contains(&"expand R0 demo:item.state: declared path: record rule drafts".into()));
    assert!(notes.contains(&"expand R0 demo:item.region: declared path: schedule sweep".into()));
    assert!(sql(&fresh).iter().any(|s| s
        == "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__state__px\" ON \"demo_item\" (\"tenant_id\", \"state\", \"id\")"));
    assert_eq!(
        paths_after(&fresh, &none),
        held(&["ordered_at", "quoted_on", "region", "state"])
    );
}

#[test]
fn a_second_plan_changes_nothing() {
    let none = BTreeSet::new();
    let (fresh, _) = plan(&[], &full(), Some(&none));
    let after = paths_after(&fresh, &none);
    let (again, _) = plan(&full(), &full(), Some(&after));
    assert_eq!(again.steps, [], "{:?}", again.steps);
    assert_eq!(again.catalog, []);
}

#[test]
fn a_database_installed_before_gets_them_on_an_existing_table() {
    let none = BTreeSet::new();
    let (upgrade, _) = plan(&full(), &full(), Some(&none));
    assert_eq!(created(&upgrade).len(), 4);
    assert!(
        upgrade
            .steps
            .iter()
            .all(|s| s.stage == Stage::Index && s.risk == Risk::R1 && s.phase == Phase::Expand),
        "built concurrently on a table that may hold rows"
    );
    assert_eq!(upgrade.risk(), Risk::R1);
}

#[test]
fn without_the_installed_set_nothing_is_planned() {
    let (fresh, _) = plan(&[], &full(), None);
    assert_eq!(created(&fresh), []);
    let (dropped, _) = plan(&full(), &demo(&json!([]), &json!([])), None);
    assert!(dropped.catalog.iter().all(|c| !matches!(
        c,
        CatalogChange::AddPathIndex(_) | CatalogChange::DropPathIndex(_)
    )));
}

#[test]
fn a_path_that_goes_is_dropped_in_the_contract_phase() {
    let target = demo(&json!([{"field": "number"}]), &json!([]));
    let before = held(&["ordered_at", "quoted_on", "region", "state"]);
    let (shrunk, _) = plan(&full(), &target, Some(&before));
    let drops: Vec<String> = shrunk
        .steps
        .iter()
        .map(|s| {
            assert_eq!(
                (s.stage, s.phase, s.risk),
                (Stage::DropIndex, Phase::Contract, Risk::R1)
            );
            s.op.statements().concat()
        })
        .collect();
    assert_eq!(
        drops,
        [
            "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__ordered_at__px\"",
            "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__state__px\"",
        ]
    );
    assert_eq!(
        paths_after(&shrunk, &before),
        held(&["quoted_on", "region"]),
        "the schedule still needs these"
    );
}

#[test]
fn an_index_turned_on_replaces_the_path_index() {
    let mut target = full();
    if let Some(f) = target
        .first_mut()
        .and_then(|m| m.models.first_mut())
        .and_then(|m| m.fields.iter_mut().find(|f| f.name == "state"))
    {
        f.index = true;
    }
    let before = held(&["ordered_at", "quoted_on", "region", "state"]);
    let (turned, _) = plan(&full(), &target, Some(&before));
    let statements = sql(&turned);
    assert!(
        statements
            .iter()
            .any(|s| s.contains("\"demo_item__state__ix\""))
    );
    assert!(
        statements.contains(&"DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__state__px\"".into())
    );
}

#[test]
fn a_retired_field_and_model_keep_theirs() {
    // `region` retired: the schedule no longer names it, the field is gone, its index stays.
    let mut target = demo(&json!([{"field": "ordered_at"}]), &json!([]));
    if let Some(m) = target.first_mut() {
        if let Some(model) = m.models.first_mut() {
            model.fields.retain(|f| f.name != "region");
        }
        if let Some(schedule) = m.schedules.first_mut() {
            schedule.filter = serde_json::from_value(json!(["quoted_on", "<", 1]))
                .unwrap_or_else(|e| panic!("{e}"));
        }
    }
    let mut retired = Retired::default();
    retired
        .fields
        .insert(common::field_key("demo", 1, "demo", 7));
    let before = held(&["ordered_at", "quoted_on", "region", "state"]);
    let catalog = {
        let none = BTreeSet::new();
        let first = run_with(
            &[],
            &Catalog::default(),
            &full(),
            &Retired::default(),
            Some(&none),
        );
        catalog_after(
            &first.unwrap_or_else(|e| panic!("{e}")),
            &Catalog::default(),
        )
    };
    let planned = run_with(&full(), &catalog, &target, &retired, Some(&before))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        paths_after(&planned, &before),
        held(&["ordered_at", "quoted_on", "region"]),
        "only state's path went; region is retired and keeps its index"
    );
    // The whole model retired: its indexes stay with its table.
    let mut gone = full();
    if let Some(m) = gone.first_mut() {
        m.models.clear();
        m.rules.clear();
        m.schedules.clear();
    }
    let mut retired = Retired::default();
    retired.models.insert(model_key("demo", 1));
    let planned = run_with(&full(), &catalog, &gone, &retired, Some(&before))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(paths_after(&planned, &before), before);
}

#[test]
fn a_held_name_is_refused() {
    // The catalog says another model's table already took the path index's name.
    let mut catalog = Catalog::default();
    catalog.insert_table(model_key("other", 1), ident("demo_item__state__px"));
    let other = json!({
        "format": 1,
        "module": {"name": "other", "version": "0.1.0", "framework": "^0.1", "label": "O",
                   "summary": "S"},
        "models": [model("other:thing", 1, &json!([]), &json!({}))]
    });
    let other: Manifest = serde_json::from_value(other).unwrap_or_else(|e| panic!("{e}"));
    let mut target = full();
    target.push(other.clone());
    let none = BTreeSet::new();
    let refused = run_with(
        &[other],
        &catalog,
        &target,
        &Retired::default(),
        Some(&none),
    )
    .err()
    .unwrap_or_else(|| panic!("the name is taken"));
    assert_eq!(common::codes(&refused), ["ZN-M007"]);
}

/// The table and leading columns every index, key and link table of a fresh plan provides.
struct Provided {
    tables: HashMap<ModelKey, Ident>,
    columns: HashMap<zn_engine::physical::FieldKey, Ident>,
    leading: HashSet<(Ident, Ident)>,
    links: HashSet<Ident>,
}

fn provided(plan: &Plan) -> Provided {
    let mut p = Provided {
        tables: HashMap::new(),
        columns: HashMap::new(),
        leading: HashSet::new(),
        links: HashSet::new(),
    };
    for change in &plan.catalog {
        match change {
            CatalogChange::AddTable { model, table } => {
                p.tables.insert(model.clone(), table.clone());
            }
            CatalogChange::AddColumn { field, column } => {
                p.columns.insert(field.clone(), column.clone());
            }
            _ => {}
        }
    }
    for step in &plan.steps {
        match &step.op {
            DdlOp::CreateTable(t) => {
                if let Some(c) = t.primary_key.columns.get(1) {
                    p.leading.insert((t.table.clone(), c.clone()));
                }
            }
            DdlOp::CreateIndex(i) if i.columns.first().map(Ident::as_str) == Some("tenant_id") => {
                if let Some(c) = i.columns.get(1) {
                    p.leading.insert((i.table.clone(), c.clone()));
                }
            }
            DdlOp::CreateLinkTable { table, .. } => {
                p.links.insert(table.clone());
            }
            _ => {}
        }
    }
    p
}

fn shipped() -> Vec<(String, Vec<Manifest>)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |path: std::path::PathBuf| -> Manifest {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path:?}: {e}"))
    };
    let examples = ["base", "contacts", "sales", "invoicing", "sales_invoicing"]
        .iter()
        .map(|m| read(root.join(format!("spec/examples/{m}/dist/manifest.json"))))
        .collect();
    vec![
        (
            "modules".to_owned(),
            vec![read(root.join("modules/base/dist/manifest.json"))],
        ),
        ("spec/examples".to_owned(), examples),
    ]
}

#[test]
fn every_covered_path_of_the_shipped_modules_has_its_index() {
    for (name, manifests) in shipped() {
        // Check constraints cannot be planned yet (`ZN-M060`) and never bring an index.
        let mut plannable = manifests.clone();
        for m in plannable.iter_mut().flat_map(|m| m.models.iter_mut()) {
            m.constraints
                .retain(|c| !matches!(c, zn_engine::manifest::Constraint::Check { .. }));
        }
        let none = BTreeSet::new();
        let fresh = run_with(
            &[],
            &Catalog::default(),
            &plannable,
            &Retired::default(),
            Some(&none),
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        let p = provided(&fresh);
        let mut derived = 0;
        for need in needs(&manifests) {
            let at = format!("{name} {} {}", need.module, need.pointer);
            match need.cover {
                Cover::Planned | Cover::Derived => {}
                other => panic!("{at}: {other:?}"),
            }
            derived += usize::from(need.cover == Cover::Derived);
            let table = p
                .tables
                .get(&need.model)
                .unwrap_or_else(|| panic!("{at}: no table"));
            let column = match &need.leaf {
                Leaf::System(s) => ident(s),
                Leaf::Field(key) => match p.columns.get(key) {
                    Some(c) => c.clone(),
                    // A `children` relation stores nothing: its inverse reference is a need of
                    // its own, checked here too.
                    None => continue,
                },
            };
            assert!(
                p.links.contains(&column) || p.leading.contains(&(table.clone(), column.clone())),
                "{at}: no index of {table} leads with {column}"
            );
        }
        assert!(
            derived > 0,
            "{name}: the shipped modules sort on uncovered fields"
        );
    }
}
