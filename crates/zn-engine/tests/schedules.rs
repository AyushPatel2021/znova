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

// ── `$ctx companies` on a column that is no reference (ZN-E193) ──

/// A module declaring the principal, so role runs have a company model (`people:company`).
fn people() -> Json {
    let text = |name: &str, id: u32| {
        json!({"name": name, "stable_id": id, "label": "Text", "help": "Text",
               "type": {"kind": "string"}, "required": true, "pii": false})
    };
    let mut key = text("key", 1);
    key["readonly"] = json!(true);
    json!({"format": 1,
        "module": {"name": "people", "version": "0.1.0", "framework": "^0.1", "label": "People",
                   "summary": "Users of the fixtures"},
        "models": [
            {"id": "people:company", "stable_id": 1, "label": "Company", "help": "A company",
             "display": "name", "fields": [text("name", 1)]},
            {"id": "people:role", "stable_id": 2, "label": "Role", "help": "A role users hold",
             "display": "label", "fields": [key, text("label", 2)],
             "constraints": [{"kind": "unique", "name": "key_unique", "fields": ["key"],
                              "message": "Each role once"}]},
            {"id": "people:user", "stable_id": 3, "label": "User", "help": "A person who signs in",
             "fields": [
                {"name": "login", "stable_id": 1, "label": "Login", "help": "Sign-in name",
                 "type": {"kind": "email"}, "required": true, "pii": true},
                {"name": "active", "stable_id": 2, "label": "Active", "help": "Can sign in",
                 "type": {"kind": "bool"}, "default": true},
                {"name": "roles", "stable_id": 3, "label": "Roles", "help": "Roles held",
                 "type": {"kind": "ref_many", "target": "people:role"}},
                {"name": "companies", "stable_id": 4, "label": "Companies", "help": "Allowed companies",
                 "type": {"kind": "ref_many", "target": "people:company"}},
                {"name": "company", "stable_id": 5, "label": "Company", "help": "Current company",
                 "type": {"kind": "ref", "target": "people:company"}}],
             "constraints": [{"kind": "unique", "name": "login_unique", "fields": ["login"],
                              "message": "Each login once"}]}],
        "principal": {"model": "people:user", "login": "login", "active": "active",
                      "roles": "roles.key", "company": "company", "companies": "companies"}})
}

/// The fixtures with the principal module first; with `as_ref`, the contacts' `company` is a
/// reference to `people:company` instead of a plain int.
fn with_people(as_ref: bool) -> Vec<Json> {
    let mut m = with(&[nightly()]);
    if as_ref {
        m[CONTACTS]["module"]["depends"] = json!(["people"]);
        let fields = m[CONTACTS]["models"][1]["fields"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("contact fields"));
        let company = fields
            .iter_mut()
            .find(|f| f["name"] == "company")
            .unwrap_or_else(|| panic!("no company field"));
        company["type"] = json!({"kind": "ref", "target": "people:company"});
    }
    let mut all = vec![people()];
    all.extend(m);
    all
}

#[test]
fn companies_on_a_plain_int_column_warns_and_on_a_reference_does_not() {
    let warning = (
        code::SCHEDULE_COMPANIES,
        "sales".to_owned(),
        format!("{AT}/run_as"),
    );
    // The contacts' restrict rule tests the int `company` against `$ctx companies`.
    assert_eq!(
        findings(with_people(false)),
        std::slice::from_ref(&warning),
        "a plain int"
    );
    // As a reference to the company model the run only tests that it is set.
    assert_eq!(findings(with_people(true)), [], "a reference");
    // A contact's own id is no company id, even inside an `or` under a `not`.
    let mut m = with_people(true);
    m[SALES + 1]["rules"][0]["filter"] = json!({"not": {"or": [
        ["state", "=", "draft"],
        ["customer.id", "not_in", {"$ctx": "companies"}]
    ]}});
    m[SALES + 1]["schedules"][0]["run_as"] = json!("sales:user");
    assert_eq!(findings(m), [warning], "an id of another model");
    // Without a principal a role run fails closed and probes nothing.
    assert_eq!(findings(with(&[nightly()])), [], "no principal");
}

/// The paths the compiler treats as company ids give no `ZN-E193`; a system column, a followed
/// parent's rule and a repeated path give exactly one each.
#[test]
fn companies_follow_the_compilers_company_columns() {
    let warning = (
        code::SCHEDULE_COMPANIES,
        "sales".to_owned(),
        format!("{AT}/run_as"),
    );
    let contacts_rule = |filter: Json| {
        let mut m = with_people(true);
        let fields = m[CONTACTS + 1]["models"][1]["fields"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("contact fields"));
        fields.push(
            json!({"name": "companies", "stable_id": 99, "label": "Companies",
                           "help": "Companies it works for",
                           "type": {"kind": "ref_many", "target": "people:company"}}),
        );
        m[CONTACTS + 1]["rules"][0]["filter"] = filter;
        findings(m)
    };
    let ctx = json!({"$ctx": "companies"});
    assert_eq!(
        contacts_rule(json!(["companies", "in", ctx])),
        [],
        "a link to companies"
    );
    assert_eq!(
        contacts_rule(json!(["company.id", "in", ctx])),
        [],
        "the company's own id"
    );
    assert_eq!(
        contacts_rule(json!(["created_by", "in", ctx])),
        std::slice::from_ref(&warning),
        "a system column"
    );
    assert_eq!(
        contacts_rule(json!({"or": [["created_by", "in", ctx], ["created_by", "not_in", ctx]]})),
        std::slice::from_ref(&warning),
        "a repeated path"
    );
    // A schedule on lines meets the rule of the order they follow.
    let mut m = with_people(true);
    m[SALES + 1]["models"][LINE]["follow"] = json!("order");
    m[SALES + 1]["rules"][0]["filter"] = json!(["customer.id", "in", ctx]);
    let s = &mut m[SALES + 1]["schedules"][0];
    s["run_as"] = json!("sales:user");
    s["model"] = json!("sales:order_line");
    s.as_object_mut()
        .map(|o| (o.remove("filter"), o.remove("reads")));
    assert_eq!(findings(m), [warning], "a followed parent's rule");
}

// ── A run role is the module's own and never manages users or roles ──

/// `with_people(true)` where sales depends on people, and people declares `people:admin` (may update
/// users) and `people:reader` (may only read them and their roles).
fn with_people_roles() -> Vec<Json> {
    let mut m = with_people(true);
    m[0]["roles"] = json!([
        {"id": "people:admin", "label": "Administrator", "help": "Manages users", "implies": []},
        {"id": "people:reader", "label": "Reader", "help": "Reads users", "implies": []}]);
    m[0]["access"] = json!([
        {"model": "people:user", "role": "people:admin", "read": true, "update": true},
        {"model": "people:role", "role": "people:admin", "read": true},
        {"model": "people:user", "role": "people:reader", "read": true},
        {"model": "people:role", "role": "people:reader", "read": true}]);
    m[SALES + 1]["module"]["depends"] = json!(["contacts", "people"]);
    m
}

#[test]
fn a_schedule_runs_only_as_a_role_of_its_own_module() {
    let at = format!("{AT}/run_as");
    // Another module's role, even one in depends, directly.
    let mut m = with_people_roles();
    m[SALES + 1]["schedules"][0]["run_as"] = json!("people:admin");
    assert_eq!(
        findings(m),
        [(code::SCHEDULE_ROLE, "sales".to_owned(), at.clone())],
        "another module's role"
    );
    let mut m = with_people_roles();
    m[SALES + 1]["schedules"][0]["run_as"] = json!("contacts:manager");
    assert_eq!(
        findings(m),
        [(code::SCHEDULE_ROLE, "sales".to_owned(), at.clone())],
        "a role of a module in depends"
    );
    // Its own role implying a role that may change users: refused at the same pointer.
    let mut m = with_people_roles();
    m[SALES + 1]["roles"][1]["implies"] = json!(["sales:user", "contacts:manager", "people:admin"]);
    assert_eq!(
        findings(m),
        [(code::SCHEDULE_ROLE, "sales".to_owned(), at.clone())],
        "implies a role that manages users"
    );
    // Its own role granted a write on the role model itself: refused too.
    let mut m = with_people_roles();
    m[SALES + 1]["access"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("sales access"))
        .push(
            json!({"model": "people:role", "role": "sales:manager", "read": true, "create": true}),
        );
    assert_eq!(
        findings(m),
        [(code::SCHEDULE_ROLE, "sales".to_owned(), at)],
        "creates roles"
    );
    // Two hops: sales:manager implies contacts:manager, which implies people:admin.
    let mut m = with_people_roles();
    m[CONTACTS + 1]["roles"][1]["implies"] = json!(["contacts:user", "people:admin"]);
    assert_eq!(
        findings(m),
        [(
            code::SCHEDULE_ROLE,
            "sales".to_owned(),
            format!("{AT}/run_as")
        )],
        "implies it two hops away"
    );
    // Reading users through an implied role of another module stays allowed.
    let mut m = with_people_roles();
    m[SALES + 1]["roles"][1]["implies"] =
        json!(["sales:user", "contacts:manager", "people:reader"]);
    assert_eq!(findings(m), [], "reads users");
    assert_eq!(findings(with_people_roles()), [], "the clean fixture");
}

/// A write on users narrowed to the user's own record meets nothing in a role run (it has no user), so
/// it is no finding; a write narrowed by anything else still changes users and is refused.
#[test]
fn a_run_role_may_hold_a_write_on_the_users_own_record() {
    let narrowed = |filter: Json| {
        let mut m = with_people_roles();
        m[0]["access"][2]["update"] = json!(true);
        m[0]["rules"] = json!([{"name": "own_user", "model": "people:user", "roles": ["people:reader"],
                                "filter": filter, "ops": {"update": true}}]);
        m[SALES + 1]["roles"][1]["implies"] =
            json!(["sales:user", "contacts:manager", "people:reader"]);
        findings(m)
    };
    // The rule's own warning (ZN-E520, below) comes with it either way.
    let rule = (
        code::ACCOUNT_RULE,
        "people".to_owned(),
        "/rules/0/ops".to_owned(),
    );
    assert_eq!(
        narrowed(json!(["id", "=", {"$ctx": "user"}])),
        std::slice::from_ref(&rule),
        "own record"
    );
    assert_eq!(
        narrowed(json!(["active", "=", true])),
        [
            rule,
            (
                code::SCHEDULE_ROLE,
                "sales".to_owned(),
                format!("{AT}/run_as")
            )
        ],
        "every active user"
    );
}

// ── A record rule writing user records (ZN-E520, docs/decisions.md 7.9 "Account administration") ──

/// `with_people_roles()` with one rule on `model` for `people:reader`, its `ops` as given: the
/// findings, every severity.
fn with_rule(model: &str, ops: &Json) -> Vec<(&'static str, String, String, bool)> {
    let mut m = with_people_roles();
    m[0]["access"][2]["update"] = json!(true);
    m[0]["access"][2]["create"] = json!(true);
    m[0]["access"][2]["delete"] = json!(true);
    m[0]["rules"] = json!([{"name": "own_user", "model": model, "roles": ["people:reader"],
                            "filter": ["id", "=", {"$ctx": "user"}], "ops": ops.clone()}]);
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .map(|f| (f.code, f.module.clone(), f.pointer.clone(), f.is_error()))
        .collect()
}

#[test]
fn a_rule_writing_user_records_warns_that_its_roles_administer_no_account() {
    let warning = (
        code::ACCOUNT_RULE,
        "people".to_owned(),
        "/rules/0/ops".to_owned(),
        false,
    );
    for ops in [
        json!({"update": true}),
        json!({"create": true}),
        json!({"delete": true}),
        json!({"read": true, "update": true, "create": true, "delete": true}),
    ] {
        assert_eq!(
            with_rule("people:user", &ops),
            std::slice::from_ref(&warning),
            "{ops}"
        );
    }
    // Reading users through a rule, and writing another model through one, are no finding.
    assert_eq!(
        with_rule("people:user", &json!({"read": true})),
        [],
        "reads"
    );
    assert_eq!(
        with_rule("people:company", &json!({"update": true})),
        [],
        "another model"
    );
    // Without a principal there is no user model to warn about.
    let mut m = with(&[nightly()]);
    m[SALES]["rules"] = json!([{"name": "own_order", "model": "sales:order",
                                "roles": ["sales:user"], "filter": ["state", "=", "draft"],
                                "ops": {"update": true}}]);
    assert_eq!(findings(m), [], "no principal");
}

// ── A reference on the user model that deletes users (ZN-E521, docs/decisions.md 7.9) ──

/// `with_people_roles()` with one more reference on `people:user` to `people:company`, deleting as
/// `on_delete` says: declared by the people module itself, or added by sales through an extension.
fn with_user_ref(on_delete: &str, extension: bool) -> Vec<(&'static str, String, String, bool)> {
    let mut m = with_people_roles();
    let field = json!({"name": "home", "stable_id": 9, "label": "Home company",
                       "help": "Company the user belongs to",
                       "type": {"kind": "ref", "target": "people:company", "on_delete": on_delete}});
    if extension {
        m[SALES + 1]["extensions"] = json!([{"target": "people:user", "fields": [field]}]);
    } else {
        m[0]["models"][2]["fields"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("user fields"))
            .push(field);
    }
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .map(|f| (f.code, f.module.clone(), f.pointer.clone(), f.is_error()))
        .collect()
}

#[test]
fn a_reference_on_the_user_model_never_deletes_users_by_cascade() {
    assert_eq!(
        with_user_ref("cascade", false),
        [(
            code::USER_CASCADE,
            "people".to_owned(),
            "/models/2/fields/5/type/on_delete".to_owned(),
            true
        )],
        "declared by the principal's module"
    );
    assert_eq!(
        with_user_ref("cascade", true),
        [(
            code::USER_CASCADE,
            "sales".to_owned(),
            "/extensions/0/fields/0/type/on_delete".to_owned(),
            true
        )],
        "added by another module's extension"
    );
    for on_delete in ["restrict", "set_null"] {
        for extension in [false, true] {
            assert_eq!(
                with_user_ref(on_delete, extension),
                [],
                "{on_delete}, extension {extension}"
            );
        }
    }
    // A cascade on another model's reference to the user model deletes that model's rows, not users.
    let mut m = with_people_roles();
    m[0]["models"][0]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("company fields"))
        .push(
            json!({"name": "owner", "stable_id": 9, "label": "Owner", "help": "Owning user",
                     "type": {"kind": "ref", "target": "people:user", "on_delete": "cascade"}}),
        );
    assert_eq!(findings(m), [], "a cascade into another model");
    // Without a principal a cascade is an ordinary reference.
    let mut m = with(&[nightly()]);
    m[CONTACTS]["models"][1]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("contact fields"))
        .push(json!({"name": "parent", "stable_id": 99, "label": "Parent", "help": "Parent contact",
                     "type": {"kind": "ref", "target": "contacts:contact", "on_delete": "cascade"}}));
    assert_eq!(findings(m), [], "no principal");
}

/// `with_people_roles()` where a company lists its users as children through `home`, a reference of
/// `people:user` answered `subject` (none when `Json::Null`): the findings, every severity.
fn with_user_children(subject: &Json) -> Vec<(&'static str, String, String, bool)> {
    let mut m = with_people_roles();
    let mut home = json!({"name": "home", "stable_id": 9, "label": "Home company",
                          "help": "Company that lists the user",
                          "type": {"kind": "ref", "target": "people:company", "on_delete": "set_null"}});
    if !subject.is_null() {
        home["subject"] = subject.clone();
    }
    m[0]["models"][2]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("user fields"))
        .push(home);
    m[0]["models"][0]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("company fields"))
        .push(
            json!({"name": "members", "stable_id": 9, "label": "Members", "help": "Its users",
                     "type": {"kind": "children", "target": "people:user", "inverse": "home"}}),
        );
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    check(&manifests)
        .into_iter()
        .filter(|f| f.code != code::NO_ACCESS)
        .map(|f| (f.code, f.module.clone(), f.pointer.clone(), f.is_error()))
        .collect()
}

/// An erasure reaching a company would delete the users it lists as children (they follow their
/// parent) unless the inverse is answered `retain`; `delete` and `anonymise` change users too.
#[test]
fn an_erasure_never_deletes_or_rewrites_users_through_a_reference() {
    let refused = |pointer: &str| {
        vec![(
            code::USER_CASCADE,
            "people".to_owned(),
            pointer.to_owned(),
            true,
        )]
    };
    assert_eq!(
        with_user_children(&Json::Null),
        refused("/models/2/fields/5"),
        "children whose inverse has no subject"
    );
    assert_eq!(
        with_user_children(&json!("delete")),
        refused("/models/2/fields/5/subject"),
        "answered delete"
    );
    assert_eq!(
        with_user_children(&json!("anonymise")),
        refused("/models/2/fields/5/subject"),
        "answered anonymise"
    );
    assert_eq!(
        with_user_children(&json!({"retain": "A user keeps their account"})),
        [],
        "answered retain"
    );
    // The inverse added by another module's extension is reported there.
    let mut m = with_people_roles();
    m[SALES + 1]["extensions"] = json!([{"target": "people:user", "fields": [
        {"name": "desk", "stable_id": 1, "label": "Desk", "help": "Order the user came with",
         "type": {"kind": "ref", "target": "sales:order", "on_delete": "set_null"}}]}]);
    m[SALES + 1]["models"][1]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("order fields"))
        .push(
            json!({"name": "staff", "stable_id": 99, "label": "Staff", "help": "Its users",
                     "type": {"kind": "children", "target": "people:user", "inverse": "desk"}}),
        );
    assert_eq!(
        findings(m),
        [(
            code::USER_CASCADE,
            "sales".to_owned(),
            "/extensions/0/fields/0".to_owned()
        )],
        "an extension's inverse"
    );
}
