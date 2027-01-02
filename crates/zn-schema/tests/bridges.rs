//! Bridges that wait (docs/decisions.md 5 "A held bridge", #1083): what a plan does when a bridge
//! loses a module it joins, while it waits, and when it returns. [`Db`] stands for the database:
//! it records what the install executor would after each plan.

#![cfg(test)]

mod common;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zn_engine::check::Severity;
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_schema::{
    Bridges, Held, Ids, Loose, PathIndex, Phase, Plan, PlanError, PlanInput, Recorded, Retired,
    Risk, Stage, modules,
};
use zn_sql::Ident;

use common::{catalog_after, codes, field, field_key, has, in_stage, model, paths_after, sql};

#[derive(Default)]
struct Db {
    installed: Vec<Manifest>,
    catalog: Catalog,
    held: Vec<Held>,
    loose: Vec<Loose>,
    paths: BTreeSet<PathIndex>,
}

impl Db {
    fn with(target: &[Manifest]) -> Self {
        let mut db = Self::default();
        db.run(target);
        db
    }

    fn input<'a>(
        &'a self,
        target: &'a [Manifest],
        retired: &'a Retired,
        role: &'a zn_sql::ddl::AppRole,
    ) -> PlanInput<'a> {
        PlanInput {
            path_indexes: Some(&self.paths),
            bridges: Bridges::Judged(&self.held),
            loose: &self.loose,
            ..PlanInput::new(&self.installed, &self.catalog, target, retired, role)
        }
    }

    fn plan(&self, target: &[Manifest]) -> Result<Plan, PlanError> {
        zn_schema::plan(&self.input(target, &Retired::default(), &common::app_role()))
    }

    /// Plans toward `target` and records it as a release does.
    fn run(&mut self, target: &[Manifest]) -> Plan {
        let plan = self.plan(target).expect("plans");
        let judged = modules(
            target,
            &Recorded {
                installed: &self.installed,
                held: &self.held,
            },
        );
        self.catalog = catalog_after(&plan, &self.catalog);
        self.paths = paths_after(&plan, &self.paths);
        self.installed = judged.active().to_vec();
        self.held = judged.held().to_vec();
        self.loose.clone_from(&plan.loose);
        plan
    }

    /// The loose columns, as `table.column`.
    fn loose(&self) -> Vec<String> {
        self.loose
            .iter()
            .map(|l| format!("{}.{}", l.table, l.column))
            .collect()
    }
}

fn module(name: &str, bridge: bool, depends: &[&str], rest: &Value) -> Manifest {
    let mut manifest = json!({
        "format": 1,
        "module": {"name": name, "version": "1.0.0", "framework": "^0.1", "label": name,
                   "summary": name, "bridge": bridge, "depends": depends}
    });
    for (key, value) in rest.as_object().into_iter().flatten() {
        manifest[key] = value.clone();
    }
    serde_json::from_value(manifest).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn string(name: &str, id: u32, extra: &Value) -> Value {
    let mut field = field(name, id, &json!({"kind": "string", "max": 40}), extra);
    field["pii"] = false.into();
    field
}

fn required() -> Value {
    json!({"required": true})
}

fn plain() -> Value {
    json!({})
}

fn to(target: &str, on_delete: &str) -> Value {
    json!({"kind": "ref", "target": target, "on_delete": on_delete})
}

const TAG: &str = "contacts:tag";

/// `contacts` with its tag called `tag`.
fn contacts(tag: &str) -> Manifest {
    let name = json!([string("name", 1, &plain())]);
    let models = json!([
        model("contacts:contact", 1, &name, &plain()),
        model(tag, 2, &name, &plain()),
    ]);
    module("contacts", false, &[], &json!({"models": models}))
}

fn sales() -> Manifest {
    let name = json!([string("name", 1, &plain())]);
    let models = json!([model("sales:order", 1, &name, &plain())]);
    module("sales", false, &["contacts"], &json!({"models": models}))
}

/// The bridge: `fields` on the tag, and a model of its own with a required field and a reference to
/// the tag.
fn joined(tag: &str, fields: &Value) -> Manifest {
    let own = json!([
        string("note", 1, &required()),
        field("tag", 2, &to(tag, "restrict"), &required()),
    ]);
    let rest = json!({
        "models": [model("joined:link", 1, &own, &plain())],
        "extensions": [{"target": tag, "fields": fields}],
    });
    module("joined", true, &["contacts", "sales"], &rest)
}

/// What [`joined`] adds to the tag in most tests: a required field, an optional one, a required one
/// with a default, and a required reference.
fn four() -> Value {
    json!([
        string("code", 1, &required()),
        string("remark", 2, &plain()),
        string("grade", 3, &json!({"required": true, "default": "a"})),
        field("owner", 4, &to("contacts:contact", "restrict"), &required()),
    ])
}

fn all(fields: &Value) -> [Manifest; 3] {
    [contacts(TAG), sales(), joined(TAG, fields)]
}

/// [`all`] without `sales`.
fn without(fields: &Value) -> [Manifest; 2] {
    [contacts(TAG), joined(TAG, fields)]
}

fn warnings<'p>(plan: &'p Plan, code: &str) -> Vec<&'p str> {
    plan.warnings
        .iter()
        .filter(|f| f.code == code && f.severity == Severity::Warning)
        .map(|f| f.message.as_str())
        .collect()
}

fn refusal(result: Result<Plan, PlanError>, code: &str) -> String {
    let error = result.expect_err("refused");
    assert_eq!(codes(&error), [code], "{error}");
    error.errors().map(|f| f.message.clone()).collect()
}

/// The statements of the tag's table that contain `needle`.
fn on_tag(plan: &Plan, needle: &str) -> Vec<String> {
    sql(plan)
        .into_iter()
        .filter(|s| s.contains("contacts_tag") && s.contains(needle))
        .collect()
}

fn frees(plan: &Plan) -> Vec<String> {
    on_tag(plan, "DROP NOT NULL")
}

fn version(of: &Manifest, version: &str) -> Manifest {
    let mut manifest = of.clone();
    manifest.module.version = version.into();
    manifest
}

#[test]
fn a_bridge_that_never_was_active_plans_nothing_until_it_is() {
    let over = module("over", false, &["contacts"], &plain());
    let mut db = Db::default();
    let first = db.run(&[contacts(TAG), over.clone(), joined(TAG, &four())]);
    assert!(!has(&first, "joined"), "{:#?}", sql(&first));
    assert!(!has(&first, "\"code\""));
    assert_eq!(
        warnings(&first, "ZN-M280"),
        [] as [&str; 0],
        "it keeps nothing"
    );
    assert_eq!(db.held[0].kept, None);
    // Its columns come with the module it waited for, like a new module's.
    let optional = json!([string("remark", 2, &plain())]);
    let second = db.run(&[contacts(TAG), over, sales(), joined(TAG, &optional)]);
    assert!(has(&second, "CREATE TABLE \"sales_order\""));
    assert!(has(&second, "CREATE TABLE \"joined_link\""));
    assert!(has(&second, "ADD COLUMN \"remark\""));
    assert!(!has(&second, "CREATE TABLE \"contacts_"));
    assert_eq!(db.held, []);
}

#[test]
fn a_bridge_that_waits_keeps_everything_and_frees_its_required_columns_once() {
    let mut db = Db::with(&all(&four()));
    let held = db.run(&without(&four()));
    // One kind of step, in the expand, for a required column without a default on a model that
    // stays: nothing of its own model, nothing retired, no foreign key dropped.
    assert_eq!(
        sql(&held),
        [
            "ALTER TABLE \"contacts_tag\" ALTER COLUMN \"code\" DROP NOT NULL",
            "ALTER TABLE \"contacts_tag\" ALTER COLUMN \"owner\" DROP NOT NULL",
        ]
    );
    assert!(
        held.steps
            .iter()
            .all(|s| (s.stage, s.risk, s.phase) == (Stage::AlterColumn, Risk::R0, Phase::Expand))
    );
    assert_eq!(held.steps[0].subject, "contacts:tag.code");
    let sales_only = held
        .catalog
        .iter()
        .all(|c| format!("{c:?}").contains("sales"));
    assert!(sales_only, "{:?}", held.catalog);
    assert_eq!(
        warnings(&held, "ZN-M280"),
        [
            "joined waits for sales: 1 model(s) and 4 field(s) on models of other modules are kept with \
          their records, not loaded"
        ]
    );
    assert_eq!(db.loose(), ["contacts_tag.code", "contacts_tag.owner"]);
    assert_eq!(db.loose[0].field, field_key("contacts", 2, "joined", 1));

    // Held to held: nothing, whatever its manifest says by now, and no column is freed again.
    let other = json!([string("other", 9, &required())]);
    let again = db.run(&[contacts(TAG), version(&joined(TAG, &other), "2.0.0")]);
    assert_eq!(sql(&again), [] as [String; 0]);
    assert_eq!(again.catalog, []);
    assert_eq!(db.loose(), ["contacts_tag.code", "contacts_tag.owner"]);
    assert_eq!(db.held[0].version, "2.0.0");

    // Held to active: nothing to make, and the columns stay loose.
    let back = db.run(&all(&four()));
    assert!(
        !has(&back, "contacts_tag") && !has(&back, "joined"),
        "{:#?}",
        sql(&back)
    );
    assert_eq!(db.loose(), ["contacts_tag.code", "contacts_tag.owner"]);
    let said = warnings(&back, "ZN-M280");
    assert_eq!(said.len(), 2);
    assert!(said[0].starts_with("contacts:tag.code is required, but records made while joined"));

    // A release after the return, and the next loss: in all one `DROP NOT NULL` for each.
    assert_eq!(sql(&db.run(&all(&four()))), [] as [String; 0]);
    assert!(!has(&db.run(&without(&four())), "NOT NULL"));
}

#[test]
fn bridges_on_a_bridge_wait_and_return_together_or_one_by_one() {
    let over = || {
        let fields = json!([string("mark", 1, &required())]);
        let rest = json!({"extensions": [{"target": "joined:link", "fields": fields}]});
        module("over", true, &["joined", "stock"], &rest)
    };
    let stock = || module("stock", false, &[], &plain());
    let optional = json!([string("remark", 2, &plain())]);
    let set = |sales_too: bool, stock_too: bool| {
        let mut set = vec![contacts(TAG), joined(TAG, &optional), over()];
        set.extend(sales_too.then(sales));
        set.extend(stock_too.then(stock));
        set
    };
    let mut db = Db::with(&set(true, true));
    // Both wait: nobody writes the table of `joined`, so its columns stay as they are.
    let held = db.run(&set(false, true));
    assert_eq!(sql(&held), [] as [String; 0]);
    assert_eq!(warnings(&held, "ZN-M280").len(), 2);
    // Both return.
    let back = db.run(&set(true, true));
    assert!(!has(&back, "joined"), "{:#?}", sql(&back));
    assert_eq!(db.loose(), [] as [String; 0]);
    // Both wait, and only the lower one returns: records are made in its table again, and the
    // other still waits with a required column there.
    db.run(&set(false, false));
    let one = db.run(&set(true, false));
    assert!(has(
        &one,
        "ALTER TABLE \"joined_link\" ALTER COLUMN \"mark\" DROP NOT NULL"
    ));
    assert_eq!(db.loose(), ["joined_link.mark"]);
    // The lower one waits too: the column of the other is still loose, and is listed.
    db.run(&set(false, false));
    assert_eq!(db.loose(), ["joined_link.mark"]);
}

/// The rows of the table "required, by the last active definition" (decisions 5).
#[test]
fn required_is_judged_by_the_last_active_definition() {
    let req = json!([string("code", 1, &required())]);
    let opt = json!([string("code", 1, &plain())]);
    // Required then, optional now, the column loose: no step, and it leaves the list.
    let mut db = Db::with(&all(&req));
    db.run(&without(&req));
    let back = db.run(&all(&opt));
    assert!(!has(&back, "\"code\""), "{:#?}", sql(&back));
    assert_eq!(db.loose(), [] as [String; 0]);
    assert_eq!(warnings(&back, "ZN-M280"), [] as [&str; 0]);
    // The same with the column not loose: freed as ever.
    let mut db = Db::with(&all(&req));
    assert_eq!(
        sql(&db.run(&all(&opt))),
        ["ALTER TABLE \"contacts_tag\" ALTER COLUMN \"code\" DROP NOT NULL"]
    );
    assert_eq!(
        db.loose(),
        [] as [String; 0],
        "an optional field is not loose"
    );
    // Optional then, required now, also when it became so while the bridge waited.
    let mut db = Db::with(&all(&opt));
    let said = refusal(db.plan(&all(&req)), "ZN-M020");
    assert!(
        said.starts_with("contacts:tag.code becomes required"),
        "{said}"
    );
    db.run(&without(&opt));
    db.run(&without(&req));
    let said = refusal(db.plan(&all(&req)), "ZN-M020");
    assert!(
        said.starts_with("joined becomes active with sales; contacts:tag.code becomes required"),
        "{said}"
    );
}

#[test]
fn a_required_field_that_comes_with_the_return_is_refused_and_says_why_now() {
    let req = json!([string("code", 1, &required())]);
    // Never active: whoever adds `sales` changed nothing in the bridge.
    let db = Db::with(&without(&req));
    let said = refusal(db.plan(&all(&req)), "ZN-M020");
    assert!(
        said.starts_with(
            "joined becomes active with sales; required field contacts:tag.code is added"
        ),
        "{said}"
    );
    // Added to one that is active already: the plain text.
    let db = Db::with(&all(&json!([])));
    let said = refusal(db.plan(&all(&req)), "ZN-M020");
    assert!(
        said.starts_with("required field contacts:tag.code"),
        "{said}"
    );
}

#[test]
fn a_rename_while_it_waits_is_followed_on_the_return() {
    let label = "contacts:label";
    let mut db = Db::with(&all(&four()));
    db.run(&without(&four()));
    db.run(&[contacts(label), joined(TAG, &four())]);
    // The model it extends and the target of its reference have another name by now.
    let back = db.run(&[contacts(label), sales(), joined(label, &four())]);
    assert!(
        !has(&back, "joined") && !has(&back, "contacts_tag"),
        "{:#?}",
        sql(&back)
    );
    assert_eq!(db.loose.len(), 2);
}

#[test]
fn a_held_bridge_taken_off_the_module_path_is_retired() {
    let mut db = Db::with(&all(&four()));
    db.run(&without(&four()));
    let gone = db.run(&[contacts(TAG)]);
    // Its foreign keys go in the contract, as for any module; its loose columns leave the list.
    let dropped = in_stage(&gone, Stage::DropForeignKey);
    assert_eq!(dropped.len(), 2, "{:#?}", sql(&gone));
    // The one with a default was never freed: it is now, as any retired column.
    assert_eq!(
        frees(&gone),
        ["ALTER TABLE \"contacts_tag\" ALTER COLUMN \"grade\" DROP NOT NULL"]
    );
    assert_eq!(db.loose(), [] as [String; 0]);
    assert_eq!(db.held, [] as [zn_schema::Held; 0]);
    assert!(format!("{:?}", gone.catalog).contains("RetireModel"));
}

#[test]
fn a_model_that_goes_while_a_bridge_extends_it_takes_its_loose_columns() {
    let mut db = Db::with(&all(&four()));
    db.run(&without(&four()));
    let mut small = contacts(TAG);
    small.models.pop();
    db.run(&[small.clone(), joined(TAG, &four())]);
    assert_eq!(db.loose(), [] as [String; 0]);
    // A later upgrade of another module is free: nothing of the bridge is compared.
    db.run(&[version(&small, "1.1.0"), joined(TAG, &four())]);
}

#[test]
fn what_a_held_bridge_holds_is_taken() {
    let mut db = Db::with(&all(&four()));
    db.run(&without(&four()));
    let mut taken = contacts(TAG);
    taken.models[1]
        .fields
        .push(serde_json::from_value(string("code", 7, &plain())).expect("a field"));
    refusal(db.plan(&[taken, joined(TAG, &four())]), "ZN-M007");
}

#[test]
fn an_index_for_a_path_of_a_held_bridge_stays() {
    let bridge = || {
        let mut bridge = joined(TAG, &four());
        bridge.rules = serde_json::from_value(json!([{"name": "coded", "model": TAG,
            "ops": {"read": true}, "filter": {"and": [["code", "=", "x"]]}}]))
        .expect("a rule");
        bridge
    };
    let mut db = Db::with(&[contacts(TAG), sales(), bridge()]);
    let index = "\"contacts_tag__code__px\"";
    let on_code = |db: &Db| {
        db.paths
            .iter()
            .any(|p| p.columns.iter().any(|c| c.column.as_str() == "code"))
    };
    assert!(on_code(&db), "{:?}", db.paths);
    assert!(!has(&db.run(&[contacts(TAG), bridge()]), index));
    assert!(!has(&db.run(&[contacts(TAG), sales(), bridge()]), index));
    assert!(on_code(&db));
}

#[test]
fn a_release_planned_again_takes_every_module_as_listed() {
    let role = common::app_role();
    let fields = json!([string("code", 1, &required())]);
    let (target, retired) = (without(&fields), Retired::default());
    let db = Db::with(&[contacts(TAG)]);
    let listed = |installed: &Db| {
        zn_schema::plan(&PlanInput {
            bridges: Bridges::AsListed,
            ..installed.input(&target, &retired, &role)
        })
    };
    // As the planner did before it knew of held bridges: the waiting one is planned, and refused
    // for its required field as any.
    refusal(listed(&db), "ZN-M020");
    let fresh = listed(&Db::default()).expect("plans");
    assert!(has(&fresh, "CREATE TABLE \"joined_link\""));
    assert!(has(&fresh, "\"code\""));
    assert_eq!(warnings(&fresh, "ZN-M280"), [] as [&str; 0]);
    assert_eq!(fresh.loose, []);
}

#[test]
fn what_the_framework_changes_once_for_all_reaches_a_held_bridge() {
    let role = common::app_role();
    let retired = Retired::default();
    let series = json!({"kind": "gapless", "format": "N{n:4}", "reset": "never", "scope": [],
                        "date": null, "assign": "create", "start": 1});
    let fields = json!([string("number", 1, &json!({"sequence": series}))]);
    let mut db = Db::with(&all(&fields));
    // Ids generated always: the release says so of every table, so its own table is among them.
    let target = without(&fields);
    let adopt = zn_schema::plan(&PlanInput {
        ids: Ids::Adopt,
        ..db.input(&target, &retired, &role)
    })
    .expect("plans");
    let flipped: Vec<&str> = in_stage(&adopt, Stage::IdsAlways)
        .iter()
        .map(|s| s.subject.as_str())
        .collect();
    assert!(flipped.contains(&"joined:link"), "{flipped:?}");
    // The index of an installed numbered field is built where the state does not say it is, which
    // says nothing of a field that waited: its return plans the step, and the executor skips a
    // built one.
    let index = "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS \"contacts_tag__number__uq\"";
    assert!(!has(&db.run(&target), index));
    assert!(has(&db.run(&all(&fields)), index));
    assert!(!has(&db.run(&all(&fields)), index));
}

#[test]
fn a_loose_file_handle_moves_to_a_loose_reference() {
    let file = |extra: &Value| json!([field("photo", 1, &json!({"kind": "file"}), extra)]);
    let key = field_key("contacts", 2, "joined", 1);
    let handled = |fields: &Value| {
        let mut db = Db::with(&all(fields));
        db.catalog
            .insert_column(key.clone(), Ident::new("photo").expect("a name"));
        db.run(&without(fields));
        db
    };
    let mut db = handled(&file(&required()));
    assert_eq!(db.loose(), ["contacts_tag.photo"]);
    let back = db.run(&all(&file(&required())));
    // Records were made while the bridge waited, so the reference cannot start `NOT NULL`.
    assert!(has(&back, "ADD COLUMN \"photo__file\" bigint"));
    assert_eq!(on_tag(&back, "NOT NULL"), [] as [String; 0]);
    assert_eq!(db.loose(), ["contacts_tag.photo__file"]);
    assert_eq!(warnings(&back, "ZN-M280").len(), 1);
    // Optional by now: it leaves the list.
    let mut db = handled(&file(&required()));
    let back = db.run(&all(&file(&plain())));
    assert_eq!(on_tag(&back, "NOT NULL"), [] as [String; 0]);
    assert_eq!(db.loose(), [] as [String; 0]);
    // Optional then, required now.
    let db = handled(&file(&plain()));
    let said = refusal(db.plan(&all(&file(&required()))), "ZN-M020");
    assert!(
        said.starts_with("joined becomes active with sales; "),
        "{said}"
    );
}

#[test]
fn a_dev_build_keeps_what_it_switches_off_loose_and_is_named_while_it_waits() {
    let mut db = Db::with(&all(&four()));
    db.run(&without(&four()));
    let mut off = joined(TAG, &four());
    off.extensions.clear();
    off.module.disabled = vec!["models/contacts_tag.ts".into()];
    let waiting = db.plan(&[contacts(TAG), off.clone()]).expect("plans");
    assert_eq!(waiting.disabled, ["joined"]);
    // The file is off when the bridge returns: its columns are as they were, still loose.
    let back = db.plan(&[contacts(TAG), sales(), off]).expect("plans");
    assert_eq!(back.loose, db.loose);
}

#[test]
fn a_loose_column_is_written_by_stable_id_with_the_release_that_freed_it() {
    let loose = Loose {
        field: field_key("contacts", 2, "joined", 1),
        table: "contacts_tag".into(),
        column: "code".into(),
        since: Some(7),
    };
    let text = json!({
        "field": {"model": {"module": "contacts", "stable_id": 2},
                  "declared_by": "joined", "stable_id": 1},
        "table": "contacts_tag", "column": "code", "since": 7
    });
    assert_eq!(serde_json::to_value(&loose).expect("writes"), text);
    assert_eq!(
        serde_json::from_value::<Loose>(text.clone()).expect("reads"),
        loose
    );
    let mut new = text;
    new.as_object_mut().expect("an object").remove("since");
    let unstamped = Loose {
        since: None,
        ..loose
    };
    assert_eq!(
        serde_json::from_value::<Loose>(new.clone()).expect("reads"),
        unstamped
    );
    assert_eq!(serde_json::to_value(&unstamped).expect("writes"), new);
}
