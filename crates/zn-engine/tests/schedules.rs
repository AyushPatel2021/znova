//! Module schedules (docs/decisions.md "Jobs and schedules"): one mistake in a valid schedule of the
//! fixture `sales` gives exactly its finding at exactly its pointer, and the clean schedule resolves
//! into the registry with its cron, role and model.

mod common;

use common::{all_json, manifest};
use serde_json::{Value as Json, json};
use zn_engine::check::{check, code};
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;

const CONTACTS: usize = 0;
const SALES: usize = 1;
const LINE: usize = 2;
const AT: &str = "/schedules/0";

/// A nightly schedule that reads draft orders as the sales manager.
fn nightly() -> Json {
    json!({"name": "nightly", "label": "Nightly", "help": "Looks at draft orders every night",
           "cron": "0 2 * * *", "function": "confirmOrders", "run_as": "sales:manager",
           "model": "sales:order", "filter": ["state", "=", "draft"], "reads": ["state", "customer.name"]})
}

fn with(schedules: &[Json]) -> Vec<Json> {
    let mut m = all_json();
    m[SALES]["schedules"] = Json::Array(schedules.to_vec());
    m
}

/// `nightly()` with `key` set to `value` (`null` removes the key).
fn changed(key: &str, value: Json) -> Vec<Json> {
    let mut s = nightly();
    if value.is_null() {
        s.as_object_mut().map(|o| o.remove(key));
    } else {
        s[key] = value;
    }
    with(&[s])
}

fn findings(m: Vec<Json>) -> Vec<(&'static str, String, String)> {
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .map(|f| (f.code, f.module, f.pointer))
        .collect()
}

/// Each case: the code, its pointer, and the installation holding that one mistake.
fn cases() -> Vec<(&'static str, String, Vec<Json>)> {
    vec![
        (
            code::SCHEDULE_NAME,
            format!("{AT}/name"),
            changed("name", json!("Nightly")),
        ),
        (
            code::SCHEDULE_NAME,
            "/schedules/1/name".into(),
            with(&[nightly(), nightly()]),
        ),
        (
            code::SCHEDULE_NAME,
            format!("{AT}/name"),
            changed("name", json!(format!("n{}", "_x".repeat(32)))),
        ),
        (
            code::BLANK_TEXT,
            format!("{AT}/help"),
            changed("help", json!(" ")),
        ),
        (
            code::SCHEDULE_CRON,
            format!("{AT}/cron"),
            changed("cron", json!("0 2 * *")),
        ),
        (
            code::SCHEDULE_CRON,
            format!("{AT}/cron"),
            changed("cron", json!("0 0 31 2 *")),
        ),
        (
            code::NOT_EXPORTED,
            format!("{AT}/function"),
            changed("function", json!("expire")),
        ),
        (
            code::COMPUTE_FUNCTION,
            format!("{AT}/function"),
            changed("function", json!("x-y")),
        ),
        (
            code::SCHEDULE_ROLE,
            format!("{AT}/run_as"),
            changed("run_as", json!("sales:nobody")),
        ),
        (
            code::SCHEDULE_ROLE,
            format!("{AT}/run_as"),
            changed("run_as", json!("invoicing:user")),
        ),
        // contacts:user cannot read orders.
        (
            code::SCHEDULE_ROLE,
            format!("{AT}/run_as"),
            changed("run_as", json!("contacts:user")),
        ),
        (
            code::SCHEDULE_MODEL,
            format!("{AT}/model"),
            changed("model", json!("sales:nope")),
        ),
        (
            code::SCHEDULE_MODEL,
            format!("{AT}/model"),
            changed("model", json!("invoicing:invoice")),
        ),
        (code::SCHEDULE_MODEL, format!("{AT}/filter"), {
            let mut s = nightly();
            s.as_object_mut()
                .map(|o| (o.remove("model"), o.remove("reads")));
            with(&[s])
        }),
        (code::SCHEDULE_MODEL, format!("{AT}/reads"), {
            let mut s = nightly();
            s.as_object_mut()
                .map(|o| (o.remove("model"), o.remove("filter")));
            with(&[s])
        }),
        (
            code::UNKNOWN_FIELD,
            format!("{AT}/filter/0"),
            changed("filter", json!(["nope", "=", 1])),
        ),
        (
            code::COMPUTE_DEPENDS,
            format!("{AT}/reads/1"),
            changed("reads", json!(["state", "nope"])),
        ),
        (
            code::SECRET_MISUSE,
            format!("{AT}/reads/0"),
            changed("reads", json!(["customer.api_token"])),
        ),
        // A salesperson who no longer implies contacts:user reads orders but not their customers.
        (code::SCHEDULE_ROLE, format!("{AT}/reads/1"), {
            let mut m = changed("run_as", json!("sales:user"));
            m[SALES]["roles"][0]["implies"] = json!([]);
            m
        }),
    ]
}

#[test]
fn each_mistake_gives_exactly_its_finding() {
    let mut wrong = Vec::new();
    for (i, (code, pointer, m)) in cases().into_iter().chain(company_cases()).enumerate() {
        let found = findings(m);
        if found != [(code, "sales".to_owned(), pointer.clone())] {
            wrong.push(format!("case {i} {code} {pointer}: got {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_clean_schedule_resolves() {
    let mut plain = nightly();
    plain["name"] = json!("ping");
    plain
        .as_object_mut()
        .map(|o| (o.remove("model"), o.remove("filter"), o.remove("reads")));
    let manifests: Vec<_> = with(&[nightly(), plain])
        .into_iter()
        .map(manifest)
        .collect();
    let reg = Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:#?}"));
    let s = reg
        .schedule("sales:nightly")
        .unwrap_or_else(|| panic!("no schedule"));
    assert_eq!(
        (s.name.as_str(), s.function.as_str()),
        ("nightly", "confirmOrders")
    );
    assert_eq!(Some(s.run_as), reg.role("sales:manager"));
    assert_eq!(
        s.model,
        reg.model("sales:order")
            .map(zn_engine::registry::Model::handle)
    );
    assert_eq!(s.reads, ["state", "customer.name"]);
    assert!(s.filter.is_some());
    // 2026-11-22 10:30 UTC: next 02:00 is the following day.
    let now = 1_795_343_400;
    assert_eq!(s.cron.next_after(now), Some(1_795_399_200));
    assert_eq!(s.origin.pointer, AT);
    let ping = reg
        .schedule("sales:ping")
        .unwrap_or_else(|| panic!("no ping"));
    assert_eq!((ping.model, ping.reads.len()), (None, 0));
    assert_eq!(reg.schedules().len(), 2);
    assert!(reg.schedule("sales:none").is_none());
}

/// A rule naming `$ctx company` that the run never meets gives no `ZN-E192`, each variant alone.
#[test]
fn a_company_rule_the_run_never_meets_is_no_finding() {
    let company = json!(["customer.company", "=", {"$ctx": "company"}]);
    // A grant to a role the run does not hold.
    let mut m = changed("run_as", json!("sales:user"));
    m[CONTACTS]["rules"][1]["roles"] = json!(["contacts:manager"]);
    m[CONTACTS]["rules"][1]["filter"] = json!(["company", "=", {"$ctx": "company"}]);
    assert_eq!(findings(m), [], "a grant to a role not held");
    // A grant that covers no read.
    let mut m = changed("run_as", json!("sales:user"));
    m[SALES]["rules"][0]["ops"] = json!({"update": true});
    m[SALES]["rules"][0]["filter"] = company.clone();
    assert_eq!(findings(m), [], "a grant without read");
    // A holder without a grant rule of its own: the manager reads orders without one, so the
    // compiler drops every grant rule there (the salesperson's included).
    let mut m = with(&[nightly()]);
    m[SALES]["rules"][0]["filter"] = company;
    assert_eq!(findings(m), [], "a holder without a grant rule");
    // `$ctx companies` is no current company.
    let mut m = changed("run_as", json!("sales:user"));
    m[SALES]["rules"][0]["filter"] = json!(["customer.company", "in", {"$ctx": "companies"}]);
    assert_eq!(findings(m), [], "$ctx companies");
}

/// A role run has no current company (`ZN-E192`, a warning): each case meets a read rule naming it.
fn company_cases() -> Vec<(&'static str, String, Vec<Json>)> {
    vec![
        // A restrict rule on a model the reads pass through names it,
        (code::SCHEDULE_COMPANY, format!("{AT}/run_as"), {
            let mut m = with(&[nightly()]);
            m[CONTACTS]["rules"][0]["filter"] = json!(["company", "=", {"$ctx": "company"}]);
            m
        }),
        // a grant to the run's role, its only holder on orders, names it inside a `not`,
        (code::SCHEDULE_COMPANY, format!("{AT}/run_as"), {
            let mut m = changed("run_as", json!("sales:user"));
            m[SALES]["rules"][0]["filter"] =
                json!({"not": ["customer.company", "=", {"$ctx": "company"}]});
            m
        }),
        // and a parent the schedule's model follows names it.
        (code::SCHEDULE_COMPANY, format!("{AT}/run_as"), {
            let mut s = nightly();
            s["run_as"] = json!("sales:user");
            s["model"] = json!("sales:order_line");
            s.as_object_mut()
                .map(|o| (o.remove("filter"), o.remove("reads")));
            let mut m = with(&[s]);
            m[SALES]["models"][LINE]["follow"] = json!("order");
            m[SALES]["rules"][0]["filter"] = json!(["customer.company", "=", {"$ctx": "company"}]);
            m
        }),
        // A restrict rule names it deep inside `and` and `or`, and is reported once although the
        // reads reach its model twice.
        (code::SCHEDULE_COMPANY, format!("{AT}/run_as"), {
            let mut m = changed("reads", json!(["customer.name", "customer.employer.name"]));
            m[CONTACTS]["rules"][0]["filter"] = json!({"and": [
                ["company", "in", {"$ctx": "companies"}],
                {"or": [["kind", "=", "person"], ["company", "=", {"$ctx": "company"}]]}
            ]});
            m
        }),
    ]
}
