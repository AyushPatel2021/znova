//! Caller checks (docs/decisions.md 2.2 "Caller checks"): every case of `spec/vectors/checks.json` gives
//! exactly its findings in `zn check`, every meaning case is a clean caller check that compiles for
//! each kind of caller, an extending module switches one off by name, a schedule whose role writes a
//! model with one naming `$ctx user` or `$ctx company` is warned, and the depends are derived.

mod common;

use std::path::PathBuf;

use common::{all_json, manifest, user_ctx};
use serde_json::{Value as Json, json};
use zn_engine::check::{Severity, check, code};
use zn_engine::compile::{Compiler, Ctx, Date};
use zn_engine::manifest::Constraint;
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;
use zn_sql::query::Cond;

const CONTACTS: usize = 0;
const SALES: usize = 1;
const SALES_INVOICING: usize = 3;
const AT: &str = "/models/0/constraints/0";

fn vectors() -> Json {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/checks.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("checks.json: {e}"))
}

fn cases<'v>(v: &'v Json, key: &str) -> &'v [Json] {
    v[key]
        .as_array()
        .map_or_else(|| panic!("checks.json has no {key}"), Vec::as_slice)
}

/// The vectors' module with `constraint` its model's only constraint.
fn module_with(v: &Json, constraint: &Json) -> Json {
    let mut m = v["module"].clone();
    m["models"][0]["constraints"] = json!([constraint]);
    m
}

/// Every finding of `zn check` under the constraint, as `[code, pointer from the constraint]`, and
/// every error elsewhere as `[code, full pointer]`.
fn judged(module: Json) -> Vec<(String, String)> {
    check(&[manifest(module)])
        .into_iter()
        .filter_map(|f| match f.pointer.strip_prefix(AT) {
            Some(rest) => Some((f.code.to_owned(), rest.to_owned())),
            None => f.is_error().then(|| (f.code.to_owned(), f.pointer)),
        })
        .collect()
}

#[test]
fn each_check_vector_gives_exactly_its_findings() {
    let v = vectors();
    let list = cases(&v, "check");
    assert!(list.len() >= 17, "the vectors lost cases");
    for case in list {
        let name = case["name"].as_str().unwrap_or_default();
        let want: Vec<(String, String)> = case["findings"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: findings"))
            .iter()
            .map(|f| {
                (
                    f[0].as_str().unwrap_or_default().to_owned(),
                    f[1].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        assert_eq!(judged(module_with(&v, &case["constraint"])), want, "{name}");
    }
    // The vectors name the codes zn check raises, each at least once.
    let mut named: Vec<&str> = list
        .iter()
        .flat_map(|c| c["findings"].as_array().into_iter().flatten())
        .filter_map(|f| f[0].as_str())
        .collect();
    named.sort_unstable();
    named.dedup();
    assert_eq!(
        named,
        [code::CALLER_READ, code::CALLER_CONTEXT, code::CALLER_FIELD]
    );
    // The module itself, without a caller check, is clean.
    assert_eq!(judged(v["module"].clone()), Vec::new());
}

#[test]
fn each_meaning_vector_is_a_clean_caller_check_for_every_caller() {
    let v = vectors();
    let list = cases(&v, "meaning");
    assert!(list.len() >= 25, "the vectors lost cases");
    let mut folded = 0;
    for case in list {
        let name = case["name"].as_str().unwrap_or_default();
        let constraint = json!({"kind": "caller", "name": "vector", "filter": case["filter"],
            "message": "Not for you"});
        let module = module_with(&v, &constraint);
        assert_eq!(judged(module.clone()), Vec::new(), "{name}");
        let reg = Registry::load(&[manifest(module)], &Catalog::default())
            .unwrap_or_else(|f| panic!("{name}: {f:#?}"));
        let model = reg
            .model("vectors:item")
            .unwrap_or_else(|| panic!("{name}: the model"));
        let Some(Constraint::Caller { filter, .. }) = model.constraints.first() else {
            panic!("{name}: the caller check is stored");
        };
        // A portal caller (7.23) has no context of its own yet; the server half judges it.
        let callers = [user_ctx(7), Ctx::role_run(1, Date::UNIX_EPOCH)];
        let mut conds = Vec::new();
        for ctx in &callers {
            let mut compiler = Compiler::new(&reg, ctx);
            match compiler.filter(model.handle(), filter, "vectors") {
                Ok(cond) => conds.push(cond),
                Err(e) => panic!("{name}: does not compile for {ctx:?}: {e:?}"),
            }
        }
        // Under a role run a `$ctx user` or `$ctx company` condition folds to false whatever the row,
        // as a negation of one does: a case that fails is `Cond::False`, one that passes (another
        // branch) is not.
        if case["caller"]["kind"] == "role_run" && names_person(&case["filter"]) {
            let passes = case["passes"]
                .as_bool()
                .unwrap_or_else(|| panic!("{name}: passes"));
            assert_eq!(conds[1] == Cond::False, !passes, "{name}: {:?}", conds[1]);
            folded += usize::from(!passes);
        }
    }
    assert_eq!(folded, 4, "the role run cases folding to false");
}

/// Whether a filter names `$ctx user` or `$ctx company` anywhere.
fn names_person(filter: &Json) -> bool {
    match filter {
        Json::Object(o) => {
            matches!(
                o.get("$ctx").and_then(Json::as_str),
                Some("user" | "company")
            ) || o.values().any(names_person)
        }
        Json::Array(items) => items.iter().any(names_person),
        _ => false,
    }
}

#[test]
fn the_depends_are_the_paths_the_filter_reads_in_order() {
    let check: Constraint = serde_json::from_value(json!({"kind": "caller", "name": "own",
        "filter": {"and": [["company", "in", {"$ctx": "companies"}],
            {"or": [["owner", "=", null], {"not": ["owner", "=", {"$ctx": "user"}]}]},
            ["created_by", "=", {"$ctx": "user"}], ["company", "!=", 9]]},
        "message": "Not yours", "field": "owner"}))
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(check.caller_depends(), ["company", "owner", "created_by"]);
    assert_eq!(check.name(), "own");
    // Any other kind derives none.
    let logic: Constraint = serde_json::from_value(json!({"kind": "logic", "name": "within",
        "function": "f", "depends": ["owner"], "message": "No"}))
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(logic.caller_depends(), Vec::<&str>::new());
    // The optional field is written only when there is one, and the shape round trips.
    let text = serde_json::to_value(&check).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(text["field"], "owner");
    let back: Constraint = serde_json::from_value(text).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(back, check);
}

/// The fixtures with a caller check on `contacts:contact` (company among the caller's companies, or
/// `filter` when given).
fn with_check(filter: Option<Json>) -> Vec<Json> {
    let mut m = all_json();
    let filter = filter.unwrap_or_else(|| json!(["company", "in", {"$ctx": "companies"}]));
    m[CONTACTS]["models"][1]["constraints"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("contacts:contact has constraints"))
        .push(
            json!({"kind": "caller", "name": "own_company", "filter": filter,
            "message": "Pick one of your companies", "field": "company"}),
        );
    m
}

fn errors(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.severity == Severity::Error)
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

#[test]
fn a_caller_check_on_the_fixtures_is_clean_and_planned_as_nothing() {
    assert_eq!(errors(with_check(None)), vec![]);
    let reg = Registry::load(
        &with_check(None)
            .into_iter()
            .map(manifest)
            .collect::<Vec<_>>(),
        &Catalog::default(),
    )
    .unwrap_or_else(|f| panic!("{f:#?}"));
    let contact = reg
        .model("contacts:contact")
        .unwrap_or_else(|| panic!("contacts:contact"));
    assert!(contact.constraints.iter().all(Constraint::planner_renders));
    assert_eq!(
        contact.constraints.last().map(Constraint::name),
        Some("own_company")
    );
}

#[test]
fn a_children_field_and_a_field_of_another_module_are_judged() {
    let at = "/models/1/constraints/1";
    // A children field holds many records outside the row.
    let kids = json!({"and": [["employees", "=", null], ["company", "in", {"$ctx": "companies"}]]});
    assert_eq!(
        errors(with_check(Some(kids))),
        vec![(
            code::CALLER_READ,
            "contacts".to_owned(),
            format!("{at}/filter/and/0/0")
        )]
    );
    // A sensitive field compared beyond what 7.11 allows is the privacy check's, as in a rule.
    let mut m = with_check(None);
    m[CONTACTS]["models"][1]["fields"][1]["sensitive"] = json!(true);
    m[CONTACTS]["models"][1]["constraints"][1]["filter"] = json!({"and": [
        ["email", "contains", "x"], ["company", "in", {"$ctx": "companies"}]]});
    assert!(
        errors(m)
            .iter()
            .any(|(c, _, p)| *c == code::SEALED_PLACE && p.starts_with(at)),
        "a sensitive comparison in a caller check is refused"
    );
}

/// The fixtures with `sales_invoicing` switching `names` of `contacts:contact` off.
fn switching_off(names: &[&str]) -> Vec<Json> {
    let mut m = with_check(None);
    m[SALES_INVOICING]["module"]["depends"] = json!(["sales", "invoicing", "contacts"]);
    m[SALES_INVOICING]["extensions"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("sales_invoicing has extensions"))
        .push(
            json!({"target": "contacts:contact", "fields": [{"name": "invoice_note",
            "stable_id": 90, "label": "Invoice note", "help": "A note for invoices",
            "type": {"kind": "string", "max": 80}, "pii": false}], "disable": names}),
        );
    m
}

#[test]
fn an_extending_module_switches_a_caller_check_off_by_name() {
    let m = switching_off(&["own_company"]);
    assert_eq!(errors(m.clone()), vec![]);
    let reg = Registry::load(
        &m.into_iter().map(manifest).collect::<Vec<_>>(),
        &Catalog::default(),
    )
    .unwrap_or_else(|f| panic!("{f:#?}"));
    let names: Vec<&str> = reg.model("contacts:contact").map_or_else(Vec::new, |c| {
        c.constraints.iter().map(Constraint::name).collect()
    });
    assert_eq!(names, ["name_unique"]);
    // A unique rule stays the owner's; an unknown name lists the checks that can be switched off.
    let found: Vec<_> = {
        let manifests: Vec<_> = switching_off(&["nope"]).into_iter().map(manifest).collect();
        check(&manifests)
            .into_iter()
            .filter(|f| f.code == code::DISABLE)
            .collect()
    };
    let [f] = found.as_slice() else {
        panic!("one ZN-E232: {found:#?}");
    };
    assert!(
        f.fix.as_deref().is_some_and(|x| x.contains("own_company")),
        "{f:?}"
    );
    assert!(f.message.contains("logic or caller check"), "{f:?}");
    let found = errors(switching_off(&["name_unique"]));
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found.first().map(|f| f.0), Some(code::DISABLE));
}

/// A nightly schedule of sales run as the sales manager, which creates and updates orders.
fn nightly() -> Json {
    json!({"name": "nightly", "label": "Nightly", "help": "Looks at draft orders every night",
           "cron": "0 2 * * *", "function": "confirmOrders", "run_as": "sales:manager",
           "model": "sales:order", "filter": ["state", "=", "draft"], "reads": ["state"]})
}

fn role_run_warnings(filter: &Json) -> Vec<(String, String)> {
    role_run_warnings_in(all_json(), filter)
}

fn role_run_warnings_in(mut m: Vec<Json>, filter: &Json) -> Vec<(String, String)> {
    m[SALES]["schedules"] = json!([nightly()]);
    m[SALES]["models"][1]["constraints"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("sales:order has constraints"))
        .push(json!({"kind": "caller", "name": "mine", "filter": filter,
            "message": "Not yours"}));
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.code == code::CALLER_ROLE_RUN)
        .map(|f| {
            assert_eq!(f.severity, Severity::Warning);
            (f.module, f.pointer)
        })
        .collect()
}

#[test]
fn a_schedule_whose_role_writes_a_model_with_a_person_key_is_warned() {
    let warned = vec![("sales".to_owned(), "/schedules/0/run_as".to_owned())];
    assert_eq!(
        role_run_warnings(&json!(["created_by", "=", {"$ctx": "user"}])),
        warned
    );
    // Warned even beside a branch a run passes, as the contract says.
    assert_eq!(
        role_run_warnings(&json!({"or": [["created_by", "=", null],
            ["created_by", "=", {"$ctx": "user"}]]})),
        warned
    );
    // `$ctx companies` folds to any company in a run: nothing to warn.
    assert_eq!(
        role_run_warnings(&json!(["created_by", "in", {"$ctx": "companies"}])),
        vec![]
    );
}

#[test]
fn a_schedule_whose_role_does_not_write_the_model_is_not_warned() {
    let mut m = all_json();
    m[2]["models"][0]["constraints"] = json!([{"kind": "caller", "name": "mine",
        "filter": ["created_by", "=", {"$ctx": "user"}], "message": "Not yours"}]);
    m[SALES]["schedules"] = json!([nightly()]);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    let found = check(&manifests);
    // The sales manager writes orders (and contacts, through the roles it implies), not invoices.
    assert!(found.iter().all(|f| !f.is_error()), "{found:#?}");
    let warned: Vec<_> = found
        .into_iter()
        .filter(|f| f.code == code::CALLER_ROLE_RUN)
        .collect();
    assert_eq!(warned, vec![]);
}

#[test]
fn each_runs_vector_says_whether_a_write_runs_the_check() {
    let v = vectors();
    let list = cases(&v, "runs");
    assert!(list.len() >= 12, "the vectors lost cases");
    for case in list {
        let name = case["name"].as_str().unwrap_or_default();
        let constraint = json!({"kind": "caller", "name": "vector", "filter": case["filter"],
            "message": "Not for you"});
        // Each is a clean caller check of the vectors' model.
        assert_eq!(judged(module_with(&v, &constraint)), Vec::new(), "{name}");
        let check: Constraint =
            serde_json::from_value(constraint).unwrap_or_else(|e| panic!("{name}: {e}"));
        let create = match case["op"].as_str() {
            Some("create") => true,
            Some("update") => false,
            other => panic!("{name}: op {other:?}"),
        };
        let sets: Vec<&str> = case["sets"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: sets"))
            .iter()
            .filter_map(Json::as_str)
            .collect();
        let runs = case["runs"]
            .as_bool()
            .unwrap_or_else(|| panic!("{name}: runs"));
        assert_eq!(check.caller_runs(create, &sets), runs, "{name}");
    }
    // Never for any other kind, whatever the write.
    let logic: Constraint = serde_json::from_value(json!({"kind": "logic", "name": "within",
        "function": "f", "depends": ["owner"], "message": "No"}))
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(!logic.caller_runs(true, &["owner"]));
    assert!(!logic.caller_runs(false, &["owner"]));
}

#[test]
fn a_caller_check_carrying_depends_is_refused() {
    let v = vectors();
    let constraint = json!({"kind": "caller", "name": "own_company",
        "filter": ["company", "in", {"$ctx": "companies"}], "message": "Pick one of your companies",
        "depends": ["company"]});
    // The depends are derived, never stored: the key is unknown to the caller kind.
    match serde_json::from_value::<Constraint>(constraint.clone()) {
        Ok(c) => panic!("a caller check with depends was read: {c:?}"),
        Err(e) => assert!(e.to_string().contains("depends"), "{e}"),
    }
    let module = module_with(&v, &constraint);
    if let Ok(m) = serde_json::from_value::<zn_engine::manifest::Manifest>(module) {
        panic!("a manifest with it was read: {:?}", m.models[0].constraints);
    }
}

/// The fixtures with sales:order updated, never created, by every role.
fn update_only() -> Vec<Json> {
    let mut m = all_json();
    for a in m[SALES]["access"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("sales has access"))
        .iter_mut()
        .filter(|a| a["model"] == "sales:order")
    {
        a["create"] = json!(false);
    }
    m
}

#[test]
fn a_role_that_only_updates_is_warned_only_when_an_update_runs_the_check() {
    let warned = vec![("sales".to_owned(), "/schedules/0/run_as".to_owned())];
    // created_by is set on a create alone, so an update never runs a check reading only it.
    let mine = json!(["created_by", "=", {"$ctx": "user"}]);
    assert_eq!(role_run_warnings_in(update_only(), &mine), vec![]);
    assert_eq!(
        role_run_warnings_in(
            update_only(),
            &json!({"or": [["created_by", "=", null], ["created_at", "=", null], mine]})
        ),
        vec![]
    );
    // A field an op can name, or one the write path sets on every update, lets an update run it.
    assert_eq!(
        role_run_warnings_in(
            update_only(),
            &json!({"and": [mine, ["state", "=", "draft"]]})
        ),
        warned
    );
    assert_eq!(
        role_run_warnings_in(update_only(), &json!(["updated_by", "=", {"$ctx": "user"}])),
        warned
    );
    // The write path bumps version on every update too.
    assert_eq!(
        role_run_warnings_in(update_only(), &json!({"or": [["version", "=", 1], mine]})),
        warned
    );
    // A role that creates is warned whatever the check reads.
    assert_eq!(role_run_warnings(&mine), warned);
}
