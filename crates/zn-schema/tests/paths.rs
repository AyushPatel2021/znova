//! Indexes for declared paths (CLAUDE.md rule 18, docs/decisions.md section 5 "Indexes for declared
//! paths"): what the plan creates and drops, that a second plan changes nothing, and that every path
//! `zn_engine::paths` calls covered is served by an index the plan really creates, over the shipped
//! modules and the examples.

#![cfg(test)]

mod common;

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Value, json};
use zn_engine::manifest::Manifest;
use zn_engine::paths::{Cover, Leaf, needs, orders};
use zn_engine::physical::{Catalog, ModelKey};
use zn_schema::{CatalogChange, PathColumn, PathIndex, Phase, Plan, Retired, Risk, Stage};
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
                 "filter": {"and": [["state", "=", "draft"], ["owner", "=", {"$ctx": "user"}],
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

/// The path indexes of `demo:item`: a filter's on `"column"` (then `id`), or one on the columns
/// listed, `"a desc, b, id"`.
fn held(indexes: &[&str]) -> BTreeSet<PathIndex> {
    indexes
        .iter()
        .map(|index| {
            if !index.contains(", ") && !index.ends_with(" desc") {
                return PathIndex::filter(model_key("demo", 1), ident(index))
                    .unwrap_or_else(|e| panic!("{e}"));
            }
            let columns = index
                .split(", ")
                .map(|c| {
                    let (column, desc) = c.strip_suffix(" desc").map_or((c, false), |c| (c, true));
                    PathColumn {
                        column: ident(column),
                        desc,
                    }
                })
                .collect();
            PathIndex {
                model: model_key("demo", 1),
                columns,
            }
        })
        .collect()
}

/// The index of `full()`'s default order.
const FULL_ORDER: &str = "ordered_at desc, number, id";

/// The list indexes of `full()`'s rule: each `=` column, then the default order.
const CODE_LIST: &str = "code, ordered_at desc, number, id";
const OWNER_LIST: &str = "owner, ordered_at desc, number, id";
const STATE_LIST: &str = "state, ordered_at desc, number, id";

/// Every path index of `full()`: the schedule's `region = ...` keeps only `(region, id)`.
const FULL: [&str; 6] = [
    FULL_ORDER,
    CODE_LIST,
    OWNER_LIST,
    STATE_LIST,
    "quoted_on",
    "region",
];

/// Every index the plan creates for a declared path: its name and columns, `"column desc"` for a
/// `DESC NULLS LAST` one.
fn created(plan: &Plan) -> Vec<(String, Vec<String>)> {
    plan.steps
        .iter()
        .filter_map(|s| match &s.op {
            DdlOp::CreateIndex(i) if i.name.as_str().ends_with("__px") => Some((
                i.name.as_str().to_owned(),
                i.columns
                    .iter()
                    .map(|c| {
                        if i.desc_nulls_last.contains(c) {
                            format!("{} desc", c.as_str())
                        } else {
                            c.as_str().to_owned()
                        }
                    })
                    .collect(),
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
    let list = |first: Option<&str>| {
        let name = first.map_or_else(String::new, |c| format!("{c}__"));
        let columns =
            ["tenant_id"]
                .into_iter()
                .chain(first)
                .chain(["ordered_at desc", "number", "id"]);
        (
            format!("demo_item__{name}ordered_at__0desc__number__px"),
            columns.map(str::to_owned).collect::<Vec<_>>(),
        )
    };
    assert_eq!(
        created(&fresh),
        [
            list(Some("code")),
            list(None),
            list(Some("owner")),
            ("demo_item__quoted_on__px".to_owned(), cols("quoted_on")),
            ("demo_item__region__px".to_owned(), cols("region")),
            list(Some("state")),
        ],
        "one index for the whole order, and one per `=` column of the rule followed by it (code \
         and owner beside their own); the schedule's region only in id order; number is unique, \
         quoted_on a range and notes a negation"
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
    assert!(notes.contains(
        &"expand R0 demo:item: declared path: the default order ordered_at desc, number, id".into()
    ));
    assert!(
        notes.contains(
            &"expand R0 demo:item.state: declared path: record rule drafts, in the default order"
                .into()
        )
    );
    assert!(notes.contains(&"expand R0 demo:item.region: declared path: schedule sweep".into()));
    assert!(sql(&fresh).iter().any(|s| s
        == "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__state__ordered_at__0desc__number__px\" ON \"demo_item\" (\"tenant_id\", \"state\", \"ordered_at\" DESC NULLS LAST, \"number\", \"id\")"));
    assert!(sql(&fresh).iter().any(|s| s
        == "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__ordered_at__0desc__number__px\" ON \"demo_item\" (\"tenant_id\", \"ordered_at\" DESC NULLS LAST, \"number\", \"id\")"));
    assert_eq!(paths_after(&fresh, &none), held(&FULL));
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
    assert_eq!(created(&upgrade).len(), 6);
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
    // The order goes too: an empty one reads the primary key.
    let target = demo(&json!([]), &json!([]));
    let before = held(&FULL);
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
            "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__code__ordered_at__0desc__number__px\"",
            "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__ordered_at__0desc__number__px\"",
            "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__owner__ordered_at__0desc__number__px\"",
            "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__state__ordered_at__0desc__number__px\"",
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
    let before = held(&FULL);
    let (turned, _) = plan(&full(), &target, Some(&before));
    let statements = sql(&turned);
    assert!(
        statements
            .iter()
            .any(|s| s.contains("\"demo_item__state__ix\""))
    );
    assert!(
        !statements.iter().any(|s| s.starts_with("DROP INDEX")),
        "the list index holds the default order, which the field's own does not"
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
    let before = held(&FULL);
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
        "the sort turned ascending and state's path went; region is retired and keeps its index"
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
    catalog.insert_table(model_key("other", 1), ident("demo_item__quoted_on__px"));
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
    /// `(table, column, descending)` of the second column of every tenant-led index and key.
    leading: HashSet<(Ident, Ident, bool)>,
    /// `(table, columns after tenant_id with their direction)` of every tenant-led index.
    exact: HashSet<(Ident, Vec<(Ident, bool)>)>,
    links: HashSet<Ident>,
}

fn provided(plan: &Plan) -> Provided {
    let mut p = Provided {
        tables: HashMap::new(),
        columns: HashMap::new(),
        leading: HashSet::new(),
        exact: HashSet::new(),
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
                    p.leading.insert((t.table.clone(), c.clone(), false));
                }
            }
            DdlOp::CreateIndex(i) if i.columns.first().map(Ident::as_str) == Some("tenant_id") => {
                if let Some(c) = i.columns.get(1) {
                    let desc = i.desc_nulls_last.contains(c);
                    p.leading.insert((i.table.clone(), c.clone(), desc));
                }
                let rest = i.columns.iter().skip(1);
                let rest = rest.map(|c| (c.clone(), i.desc_nulls_last.contains(c)));
                p.exact.insert((i.table.clone(), rest.collect()));
            }
            DdlOp::CreateLinkTable { table, .. } => {
                p.links.insert(table.clone());
            }
            _ => {}
        }
    }
    p
}

fn leaf_column(p: &Provided, leaf: &Leaf) -> Option<Ident> {
    match leaf {
        Leaf::System(s) => Some(ident(s)),
        Leaf::Field(key) => p.columns.get(key).cloned(),
    }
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
            let Some(column) = leaf_column(&p, &need.leaf) else {
                // A `children` relation stores nothing: its inverse reference is a need of its
                // own, checked here too.
                continue;
            };
            assert!(
                (!need.desc && p.links.contains(&column))
                    || p.leading
                        .contains(&(table.clone(), column.clone(), need.desc)),
                "{at}: no index of {table} leads with {column} (descending: {})",
                need.desc
            );
        }
        // Every default order is one index, exactly its terms then `id`.
        for order in orders(&manifests) {
            let at = format!("{name} {} {}", order.module, order.pointer);
            let table = p
                .tables
                .get(&order.model)
                .unwrap_or_else(|| panic!("{at}: no table"));
            let columns: Vec<(Ident, bool)> = order
                .terms
                .iter()
                .map(|(leaf, desc)| {
                    let column = leaf_column(&p, leaf).unwrap_or_else(|| panic!("{at}: {leaf:?}"));
                    (column, *desc)
                })
                .collect();
            assert!(
                p.exact.contains(&(table.clone(), columns.clone())),
                "{at}: no index of {table} on {columns:?}"
            );
        }
        assert!(
            derived > 0,
            "{name}: the shipped modules sort on uncovered fields"
        );
        // The planner's own indexes are a budget: three install statements each (docs/decisions.md
        // section 5 "Indexes for declared paths", "Measured"). The examples' sales list grouped by
        // state and salesperson adds its grouping's index (#602).
        let want = 8;
        let built = fresh
            .steps
            .iter()
            .filter(|s| matches!(&s.op, DdlOp::CreateIndex(i) if i.name.as_str().ends_with("__px")))
            .count();
        let recorded = fresh
            .catalog
            .iter()
            .filter(|c| matches!(c, CatalogChange::AddPathIndex(_)))
            .count();
        assert_eq!(
            (built, recorded),
            (want, want),
            "{name}: {:?}",
            created(&fresh)
        );
    }
}

#[test]
fn a_direction_change_builds_the_new_index_and_drops_the_old() {
    let before = held(&FULL);
    let mut target = full();
    if let Some(model) = target.first_mut().and_then(|m| m.models.first_mut())
        && let Some(first) = model.order.first_mut()
    {
        first.desc = false;
    }
    let (turned, _) = plan(&full(), &target, Some(&before));
    let after = [
        "code, ordered_at, number, id",
        "ordered_at, number, id",
        "owner, ordered_at, number, id",
        "state, ordered_at, number, id",
    ];
    let names: Vec<String> = created(&turned).into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        [
            "demo_item__code__ordered_at__number__px",
            "demo_item__ordered_at__number__px",
            "demo_item__owner__ordered_at__number__px",
            "demo_item__state__ordered_at__number__px",
        ]
    );
    let drops: Vec<_> = turned
        .steps
        .iter()
        .filter(|s| matches!(s.op, DdlOp::DropIndex { .. }))
        .collect();
    assert_eq!(drops.len(), 4);
    assert!(
        drops.iter().all(|s| s.phase == Phase::Contract
            && s.op
                .statements()
                .concat()
                .contains("__ordered_at__0desc__number__px")),
        "the old direction serves until the contract: {drops:?}"
    );
    let mut held_after = vec!["quoted_on", "region"];
    held_after.extend(after);
    assert_eq!(paths_after(&turned, &before), held(&held_after));
}

#[test]
fn a_descending_sort_by_id_reads_the_primary_key_and_drops_its_old_index() {
    // `id DESC NULLS FIRST` is the primary key read backward (docs/decisions.md section 3
    // "Tie-break and nulls of a descending order").
    let none = BTreeSet::new();
    let by_id_desc = demo(&json!([{"field": "id", "desc": true}]), &json!([]));
    let (fresh, _) = plan(&[], &by_id_desc, Some(&none));
    let px = created(&fresh);
    assert!(
        px.iter().all(|(name, _)| !name.contains("__id__")),
        "{px:?}"
    );
    // A database holding the `(tenant_id, id DESC NULLS LAST)` built before drops it in the
    // contract, and nothing replaces it.
    let before = held(&["id desc", "quoted_on", "region"]);
    let (upgrade, _) = plan(&by_id_desc, &by_id_desc, Some(&before));
    let steps: Vec<_> = upgrade
        .steps
        .iter()
        .map(|s| (s.stage, s.phase, s.op.statements().concat()))
        .collect();
    assert_eq!(
        steps,
        [(
            Stage::DropIndex,
            Phase::Contract,
            "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__id__0desc__px\"".to_owned()
        )]
    );
    assert_eq!(
        paths_after(&upgrade, &before),
        held(&["quoted_on", "region"])
    );
    let (ascending, _) = plan(
        &[],
        &demo(&json!([{"field": "id"}]), &json!([])),
        Some(&none),
    );
    assert!(
        created(&ascending)
            .iter()
            .all(|(name, _)| !name.contains("__id__")),
        "the primary key serves an ascending id"
    );
}

/// `full()` with the `region` field's type replaced.
fn region_as(kind: &Value) -> Vec<Manifest> {
    let mut target = full();
    if let Some(f) = target
        .first_mut()
        .and_then(|m| m.models.first_mut())
        .and_then(|m| m.fields.iter_mut().find(|f| f.name == "region"))
    {
        f.kind = serde_json::from_value(kind.clone()).unwrap_or_else(|e| panic!("{e}"));
    }
    target
}

#[test]
fn a_field_that_loses_its_bound_loses_its_index_first_in_expand() {
    let before = held(&FULL);
    for kind in [
        json!({"kind": "string", "max": 601}),
        json!({"kind": "string"}),
    ] {
        let (widened, _) = plan(&full(), &region_as(&kind), Some(&before));
        let position = |want: fn(&zn_schema::Step) -> bool| widened.steps.iter().position(want);
        let drop = position(|s| {
            s.op.statements().concat()
                == "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__region__px\""
        })
        .unwrap_or_else(|| panic!("{kind}: no drop in {:?}", widened.steps));
        let step = &widened.steps[drop];
        assert_eq!(
            (step.stage, step.phase, step.risk),
            (Stage::DropUnboundIndex, Phase::Expand, Risk::R1),
            "{kind}"
        );
        assert_eq!(
            step.note(),
            "expand R1 demo:item (region, id): its field lost its bound: dropped before long values are \
             allowed"
        );
        let relax = position(|s| matches!(s.stage, Stage::AlterColumn | Stage::Check))
            .unwrap_or_else(|| panic!("{kind}: nothing relaxes the column: {:?}", widened.steps));
        assert!(
            drop < relax,
            "{kind}: dropped before the column takes long values"
        );
        assert_eq!(
            paths_after(&widened, &before),
            held(&[FULL_ORDER, CODE_LIST, OWNER_LIST, STATE_LIST, "quoted_on"]),
            "{kind}"
        );
    }
    // Raised to the bound itself: still indexable, nothing dropped.
    let (raised, _) = plan(
        &full(),
        &region_as(&json!({"kind": "string", "max": 600})),
        Some(&before),
    );
    assert!(
        raised
            .steps
            .iter()
            .all(|s| !matches!(s.op, DdlOp::DropIndex { .. })),
        "{:?}",
        raised.steps
    );
    assert_eq!(paths_after(&raised, &before), before);
}

#[test]
fn an_order_and_a_filter_on_its_one_column_share_an_index() {
    let target = demo(
        &json!([{"field": "state"}]),
        &json!([{"name": "drafts", "model": "demo:item", "ops": {"read": true},
                 "filter": ["state", "=", "draft"]}, north()]),
    );
    let none = BTreeSet::new();
    let (fresh, _) = plan(&[], &target, Some(&none));
    let names: Vec<String> = created(&fresh).into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        [
            "demo_item__quoted_on__px",
            "demo_item__region__px",
            "demo_item__region__state__px",
            "demo_item__state__px"
        ]
    );
    // A reference leads its own foreign key index, but that holds no `id` order: the order gets one.
    let (by_owner, _) = plan(
        &[],
        &demo(&json!([{"field": "owner"}]), &json!([])),
        Some(&none),
    );
    assert!(
        created(&by_owner)
            .iter()
            .any(|(n, c)| n == "demo_item__owner__px" && c == &["tenant_id", "owner", "id"]),
        "{:?}",
        created(&by_owner)
    );
}

/// `demo()` sorted by `order`, with an int field named `desc` and the restriction `north()`.
fn with_desc_field(order: &Value) -> Vec<Manifest> {
    let mut target = demo(order, &json!([north()]));
    let desc = field("desc", 9, &json!({"kind": "int"}), &json!({"pii": false}));
    if let Some(model) = target.first_mut().and_then(|m| m.models.first_mut()) {
        model
            .fields
            .push(serde_json::from_value(desc).unwrap_or_else(|e| panic!("{e}")));
    }
    target
}

#[test]
fn a_field_named_desc_never_reads_as_a_direction() {
    // `ordered_at desc` and `ordered_at, desc` once shared `demo_item__ordered_at__desc__px`, so
    // the second order was refused while the first was held (`ZN-M007`).
    // `id` named ascending keeps the order mixed, so its index is `(ordered_at desc, id)`.
    let installed =
        with_desc_field(&json!([{"field": "ordered_at", "desc": true}, {"field": "id"}]));
    let none = BTreeSet::new();
    let (fresh, _) = plan(&[], &installed, Some(&none));
    assert!(
        created(&fresh).contains(&(
            "demo_item__ordered_at__0desc__px".to_owned(),
            ["tenant_id", "ordered_at desc", "id"]
                .map(str::to_owned)
                .to_vec()
        )),
        "{:?}",
        created(&fresh)
    );
    let before = paths_after(&fresh, &none);
    let target = with_desc_field(&json!([{"field": "ordered_at"}, {"field": "desc"}]));
    let (turned, _) = plan(&installed, &target, Some(&before));
    let names: Vec<String> = created(&turned).into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        [
            "demo_item__ordered_at__desc__px",
            "demo_item__region__ordered_at__desc__px"
        ]
    );
    let drops: Vec<_> = turned
        .steps
        .iter()
        .filter(|s| matches!(s.op, DdlOp::DropIndex { .. }))
        .map(|s| (s.phase, s.op.statements().concat()))
        .filter(|(_, sql)| !sql.contains("region"))
        .collect();
    assert_eq!(
        drops,
        [(
            Phase::Contract,
            "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__ordered_at__0desc__px\"".to_owned()
        )]
    );
    assert_eq!(zn_schema::DESC_MARK, "0desc");
}

// ── Tie-break and nulls of a descending order (docs/decisions.md section 3) ──

/// `demo()` sorted by `order`, with the fields `required` made required, and `rules`.
fn demo_required(order: &Value, required: &[&str], rules: &Value) -> Vec<Manifest> {
    let mut target = demo(order, rules);
    for f in target
        .iter_mut()
        .flat_map(|m| m.models.iter_mut())
        .flat_map(|m| m.fields.iter_mut())
    {
        if required.contains(&f.name.as_str()) {
            f.required = true;
        }
    }
    target
}

#[test]
fn an_all_descending_order_of_never_null_terms_shares_the_ascending_filter_index() {
    // `state desc` on a required `state` sorts `state DESC NULLS FIRST, id DESC NULLS FIRST`: the
    // rule's `(tenant_id, state, id)` read backward serves it, so one index serves both.
    let rule = json!([{"name": "drafts", "model": "demo:item", "ops": {"read": true},
                       "filter": ["state", "=", "draft"]}, north()]);
    let target = demo_required(
        &json!([{"field": "state", "desc": true}]),
        &["state"],
        &rule,
    );
    let none = BTreeSet::new();
    let (fresh, _) = plan(&[], &target, Some(&none));
    assert_eq!(
        created(&fresh),
        [
            (
                "demo_item__quoted_on__px".to_owned(),
                ["tenant_id", "quoted_on", "id"].map(str::to_owned).to_vec()
            ),
            (
                "demo_item__region__px".to_owned(),
                ["tenant_id", "region", "id"].map(str::to_owned).to_vec()
            ),
            (
                "demo_item__region__state__px".to_owned(),
                ["tenant_id", "region", "state", "id"]
                    .map(str::to_owned)
                    .to_vec()
            ),
            (
                "demo_item__state__px".to_owned(),
                ["tenant_id", "state", "id"].map(str::to_owned).to_vec()
            ),
        ]
    );
    // Optional, the order keeps its own `DESC NULLS LAST` index, `id` descending in it.
    let optional = demo_required(&json!([{"field": "state", "desc": true}]), &[], &rule);
    let names: Vec<String> = created(&plan(&[], &optional, Some(&none)).0)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert!(
        names.contains(&"demo_item__state__0desc__id__0desc__px".to_owned())
            && names.contains(&"demo_item__state__id__0desc__px".to_owned()),
        "{names:?}"
    );
}

#[test]
fn a_held_descending_order_index_is_replaced_by_its_twin_through_expand_and_contract() {
    // Built before: `(tenant_id, state DESC NULLS LAST, id)` for `state desc`.
    let before = held(&["state desc, id", "quoted_on", "region", "region, state, id"]);
    let target = demo_required(
        &json!([{"field": "state", "desc": true}]),
        &["state"],
        &json!([north()]),
    );
    let (upgrade, _) = plan(&target, &target, Some(&before));
    let steps: Vec<_> = upgrade
        .steps
        .iter()
        .map(|s| (s.stage, s.phase, s.risk, s.op.statements().concat()))
        .collect();
    assert_eq!(
        steps,
        [
            (
                Stage::Index,
                Phase::Expand,
                Risk::R1,
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__state__px\" ON \"demo_item\" (\"tenant_id\", \"state\", \"id\")".to_owned()
            ),
            (
                Stage::DropIndex,
                Phase::Contract,
                Risk::R1,
                "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__state__0desc__px\"".to_owned()
            ),
        ]
    );
    let after = paths_after(&upgrade, &before);
    assert_eq!(
        after,
        held(&["state", "quoted_on", "region", "region, state, id"])
    );
    let (again, _) = plan(&target, &target, Some(&after));
    assert_eq!(again.steps, [], "a second plan changes nothing");
}

#[test]
fn a_required_descending_field_made_optional_replaces_its_twin() {
    let order = json!([{"field": "state", "desc": true}]);
    let required = demo_required(&order, &["state"], &json!([north()]));
    let optional = demo_required(&order, &[], &json!([north()]));
    let before = held(&["state", "quoted_on", "region", "region, state, id"]);
    let (relaxed, _) = plan(&required, &optional, Some(&before));
    let px: Vec<_> = relaxed
        .steps
        .iter()
        .filter(|s| {
            matches!(&s.op, DdlOp::CreateIndex(i) if i.name.as_str().ends_with("__px"))
                || matches!(s.op, DdlOp::DropIndex { .. })
        })
        .map(|s| (s.phase, s.op.statements().concat()))
        .collect();
    assert_eq!(
        px,
        [
            (
                Phase::Expand,
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__region__state__0desc__id__0desc__px\" ON \"demo_item\" (\"tenant_id\", \"region\", \"state\" DESC NULLS LAST, \"id\" DESC NULLS LAST)".to_owned()
            ),
            (
                Phase::Expand,
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"demo_item__state__0desc__id__0desc__px\" ON \"demo_item\" (\"tenant_id\", \"state\" DESC NULLS LAST, \"id\" DESC NULLS LAST)".to_owned()
            ),
            (
                Phase::Contract,
                "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__region__state__px\"".to_owned()
            ),
            (
                Phase::Contract,
                "DROP INDEX CONCURRENTLY IF EXISTS \"demo_item__state__px\"".to_owned()
            ),
        ]
    );
}

/// A restriction (a rule of no roles) on the schedule's `region = ...`, whose list index the
/// schedule alone would not get (docs/decisions.md 5 "Filter in the default order"): it replaces
/// the rule's `(region, id)`, which the schedule keeps.
fn north() -> Value {
    json!({"name": "north", "model": "demo:item", "ops": {"read": true},
           "filter": ["region", "=", "north"]})
}

/// A release recorded without its steps is planned again with the path indexes it recorded: one
/// this planner wants and the release lacks is not created, one the release dropped is dropped
/// though it is wanted now, and one it kept stays though nothing wants it (#985).
#[test]
fn a_plan_made_again_changes_only_the_path_indexes_the_release_recorded() {
    let again = |installed: &[&str], recorded: &[&str]| {
        let (installed, recorded) = (held(installed), held(recorded));
        let (_, catalog) = plan(&full(), &full(), Some(&installed));
        let plan = zn_schema::plan(&zn_schema::PlanInput {
            installed: &full(),
            catalog: &catalog,
            target: &full(),
            retired: &Retired::default(),
            app_role: &common::app_role(),
            path_indexes: Some(&installed),
            path_indexes_recorded: Some(&recorded),
            older_files: false,
            numbered_held: true,
            ids: zn_schema::Ids::Held,
            keep_path_indexes: false,
        })
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(paths_after(&plan, &installed), recorded);
        plan.steps
            .iter()
            .map(|s| (s.phase, s.reason.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(again(&[], &[]), [], "six wanted, none recorded");
    assert_eq!(again(&FULL, &FULL), []);
    let made = again(&["quoted_on"], &["quoted_on", "region"]);
    assert_eq!(made.len(), 1, "{made:?}");
    assert_eq!(made[0].0, Phase::Expand);
    let gone = (Phase::Contract, "no declared path needs it".to_owned());
    assert_eq!(again(&["quoted_on", "region"], &["region"]), [gone]);
    assert_eq!(again(&["ordered_at"], &["ordered_at"]), [], "kept");
}

/// A downgrade by an older binary on a newer database (#986): an index no declared path needs is
/// not dropped in contract and stays listed, a wanted one is still created, and one whose field
/// lost its bound is still dropped first in expand, since a long value would make an insert fail.
#[test]
fn unwanted_path_indexes_are_kept_for_a_newer_binary_but_not_unbound_ones() {
    let keeping = |target: &[Manifest], installed: &BTreeSet<PathIndex>| {
        let (_, catalog) = plan(&full(), &full(), Some(installed));
        zn_schema::plan(&zn_schema::PlanInput {
            installed: &full(),
            catalog: &catalog,
            target,
            retired: &Retired::default(),
            app_role: &common::app_role(),
            path_indexes: Some(installed),
            path_indexes_recorded: None,
            older_files: false,
            numbered_held: true,
            ids: zn_schema::Ids::Held,
            keep_path_indexes: true,
        })
        .unwrap_or_else(|e| panic!("{e}"))
    };
    let before = held(&FULL);
    let shrunk = keeping(&demo(&json!([]), &json!([])), &before);
    assert!(shrunk.steps.is_empty(), "{:?}", shrunk.steps);
    assert_eq!(paths_after(&shrunk, &before), before, "all still listed");

    // One this planner wants and the database lacks is made as ever.
    let made = keeping(&full(), &held(&["quoted_on"]));
    assert_eq!(paths_after(&made, &held(&["quoted_on"])), before);

    let widened = keeping(&region_as(&json!({"kind": "string"})), &before);
    let dropped: Vec<(Stage, Phase)> = widened
        .steps
        .iter()
        .filter(|s| matches!(s.op, DdlOp::DropIndex { .. }))
        .map(|s| (s.stage, s.phase))
        .collect();
    assert_eq!(dropped, [(Stage::DropUnboundIndex, Phase::Expand)]);
}
