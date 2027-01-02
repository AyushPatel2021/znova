//! Golden access and order results through the one caller entry (`scope`): model rights, record
//! rules per role set and operation, monotonic roles, read checks and caps on caller filters, sorts.

mod common;

use std::collections::BTreeSet;

use common::{compile, ctx, handle, registry, scoped, show_order};
use serde_json::{Value as Json, json};
use zn_engine::check::code;
use zn_engine::compile::{Access, Compiler, MAX_FILTER_NODES, MAX_LIST_VALUES};
use zn_engine::manifest::OrderTerm;
use zn_engine::registry::{Operation, Registry};
use zn_sql::query::Cond;

fn rows(reg: &Registry, roles: &[&str], model: &str, op: Operation) -> String {
    scoped(reg, roles, model, op, None).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn access_per_role_set_and_operation() {
    let reg = registry();
    let c = "contacts:contact";
    let user = "(t0.company IN [3, 4] AND t0.owner = 7)";
    assert_eq!(rows(&reg, &["contacts:user"], c, Operation::Read), user);
    assert_eq!(
        rows(&reg, &["contacts:user"], c, Operation::Create),
        "t0.company IN [3, 4]"
    );
    assert_eq!(rows(&reg, &["contacts:user"], c, Operation::Delete), "DENY");
    // The manager role has the right and no grant rule of its own: every row the restrict rule allows.
    assert_eq!(
        rows(&reg, &["contacts:manager"], c, Operation::Read),
        "t0.company IN [3, 4]"
    );
    assert_eq!(
        rows(&reg, &["contacts:manager"], c, Operation::Delete),
        "t0.company IN [3, 4]"
    );
    assert_eq!(rows(&reg, &[], c, Operation::Read), "DENY");
    assert_eq!(
        rows(&reg, &["sales:user"], "sales:order", Operation::Read),
        "EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE t1.owner = 7)"
    );
    assert_eq!(
        rows(&reg, &["sales:user"], "sales:order", Operation::Create),
        "TRUE"
    );
    assert_eq!(
        rows(&reg, &["sales:manager"], "sales:order", Operation::Read),
        "TRUE"
    );
    assert_eq!(
        rows(&reg, &["sales:user"], "sales:order_line", Operation::Read),
        "TRUE"
    );
    assert_eq!(
        rows(&reg, &["invoicing:user"], "sales:order", Operation::Read),
        "DENY"
    );
}

/// Truth value of `cond` when each leaf (shown as text) takes the value in `atoms`.
fn holds(cond: &Cond, atoms: &BTreeSet<String>) -> bool {
    match cond {
        Cond::True => true,
        Cond::False => false,
        Cond::And(parts) => parts.iter().all(|p| holds(p, atoms)),
        Cond::Or(parts) => parts.iter().any(|p| holds(p, atoms)),
        Cond::Not(inner) => !holds(inner, atoms),
        leaf => atoms.contains(&common::show(leaf)),
    }
}

fn leaves(cond: &Cond, out: &mut BTreeSet<String>) {
    match cond {
        Cond::True | Cond::False => {}
        Cond::And(parts) | Cond::Or(parts) => parts.iter().for_each(|p| leaves(p, out)),
        Cond::Not(inner) => leaves(inner, out),
        leaf => {
            out.insert(common::show(leaf));
        }
    }
}

#[test]
fn adding_a_role_never_narrows_access() {
    let reg = registry();
    let ctx = ctx();
    let roles: Vec<String> = reg.roles().iter().map(|r| r.id.clone()).collect();
    let rows_of = |set: &[&str], model: &str, op: Operation| -> Option<Cond> {
        let set = reg.role_set(set.iter().copied());
        match Compiler::new(&reg, &ctx).access(handle(&reg, model), &set, op) {
            Ok(Access::Allow(scope)) => Some(scope.rows),
            Ok(Access::Deny) => None,
            Err(e) => panic!("{e:?}"),
        }
    };
    let mut checked = 0;
    for model in reg.models().iter().map(|m| m.id.clone()) {
        for op in Operation::ALL {
            for mask in 0..(1_u32 << roles.len()) {
                let base: Vec<&str> = roles
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask & (1 << i) != 0)
                    .map(|(_, r)| r.as_str())
                    .collect();
                let Some(before) = rows_of(&base, &model, op) else {
                    continue;
                };
                for extra in &roles {
                    let mut more = base.clone();
                    more.push(extra);
                    let after = rows_of(&more, &model, op).unwrap_or_else(|| {
                        panic!("{model} {op:?}: adding {extra} to {base:?} denies")
                    });
                    let mut atoms = BTreeSet::new();
                    leaves(&before, &mut atoms);
                    leaves(&after, &mut atoms);
                    let atoms: Vec<String> = atoms.into_iter().collect();
                    for bits in 0..(1_u32 << atoms.len()) {
                        let on: BTreeSet<String> = atoms
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| bits & (1 << i) != 0)
                            .map(|(_, a)| a.clone())
                            .collect();
                        assert!(
                            !holds(&before, &on) || holds(&after, &on),
                            "{model} {op:?}: adding {extra} to {base:?} removes rows"
                        );
                    }
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 100, "only {checked} cases");
}

#[test]
fn caller_filters_need_read_access() {
    let reg = registry();
    let order = "sales:order";
    let acme = json!(["customer.name", "icontains", "acme"]);
    assert_eq!(
        scoped(&reg, &["sales:user"], order, Operation::Read, Some(&acme)),
        Ok("(EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE t1.owner = 7) AND EXISTS(contacts_contact t2 ON t2.id = t0.customer WHERE ((t2.company IN [3, 4] AND t2.owner = 7) AND t2.name ILIKE '%acme%')))".to_owned())
    );
    assert_eq!(
        scoped(&reg, &[], order, Operation::Read, Some(&acme)),
        Ok("DENY".to_owned())
    );
    let user = |filter: Json| {
        scoped(
            &reg,
            &["contacts:user"],
            "contacts:contact",
            Operation::Read,
            Some(&filter),
        )
    };
    let err = |code: &'static str, at: &str| Err(vec![(code, at.to_owned())]);
    // A secret field and a path into an unreadable model look missing (see
    // `unreadable_looks_missing_in_every_caller_error`).
    assert_eq!(
        user(json!(["api_token", "=", "x"])),
        err(code::UNKNOWN_FIELD, "/0")
    );
    assert_eq!(
        compile(
            &reg,
            "contacts:contact",
            &json!(["api_token", "=", "x"]),
            "contacts"
        ),
        "t0.api_token = 'x'"
    );
    assert_eq!(
        user(json!(["orders.number", "=", "S1"])),
        err(code::UNKNOWN_FIELD, "/0")
    );
    assert_eq!(
        scoped(
            &reg,
            &["contacts:user"],
            order,
            Operation::Read,
            Some(&json!(["number", "=", "S1"]))
        ),
        Ok("DENY".to_owned())
    );
    let rules = "(t0.company IN [3, 4] AND t0.owner = 7)";
    assert_eq!(
        user(json!(["tags.name", "=", "vip"])),
        Ok(format!(
            "({rules} AND EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE EXISTS(contacts_tag t2 ON t2.id = t1.target WHERE t2.name = 'vip')))"
        ))
    );
    assert_eq!(
        user(json!(["employees", "!=", null])),
        Ok(format!(
            "({rules} AND EXISTS(contacts_contact t1 ON t1.employer = t0.id WHERE (t1.company IN [3, 4] AND t1.owner = 7)))"
        ))
    );
    assert_eq!(
        user(json!({"and": [["a", "~", 1]]})),
        err(code::FILTER_SYNTAX, "/and/0/1")
    );
}

#[test]
fn caller_filters_are_capped() {
    let reg = registry();
    let user = |filter: Json| {
        scoped(
            &reg,
            &["contacts:user"],
            "contacts:contact",
            Operation::Read,
            Some(&filter),
        )
    };
    let many: Vec<Json> = (0..MAX_FILTER_NODES)
        .map(|i| json!(["owner", "=", i]))
        .collect();
    assert_eq!(
        user(json!({"or": many})),
        Err(vec![(code::FILTER_SIZE, String::new())])
    );
    let long: Vec<usize> = (0..=MAX_LIST_VALUES).collect();
    assert_eq!(
        user(json!(["owner", "in", long])),
        Err(vec![(code::LIST_SIZE, "/2".to_owned())])
    );
    let full: Vec<usize> = (0..MAX_LIST_VALUES).collect();
    let lists: Vec<Json> = (0..6)
        .map(|_| json!(["owner", "in", full.clone()]))
        .collect();
    assert_eq!(
        user(json!({"or": lists})),
        Err(vec![(code::LIST_SIZE, String::new())])
    );
}

#[test]
fn orders_need_a_scope_and_end_in_id() {
    let reg = registry();
    let ctx = ctx();
    let order = |roles: &[&str], model: &str, terms: &[(&str, bool)]| {
        let terms: Vec<OrderTerm> = terms
            .iter()
            .map(|(f, desc)| OrderTerm {
                field: (*f).to_owned(),
                desc: *desc,
            })
            .collect();
        let set = reg.role_set(roles.iter().copied());
        let mut c = Compiler::new(&reg, &ctx);
        let Ok(Access::Allow(scope)) = c.scope(handle(&reg, model), &set, Operation::Read, None)
        else {
            panic!("{roles:?} reads {model}");
        };
        c.order(&scope, &terms)
            .map(|o| show_order(&o))
            .map_err(common::pairs)
    };
    let m = &["sales:manager"];
    assert_eq!(
        order(m, "contacts:contact", &[]),
        Ok("t0.name ASC NULLS LAST, t0.id ASC NULLS LAST".to_owned())
    );
    assert_eq!(
        order(m, "sales:order", &[]),
        Ok("t0.ordered_on DESC NULLS LAST, t0.id DESC NULLS LAST".to_owned())
    );
    // All descending and never null: the exact reverse of the ascending twin.
    assert_eq!(
        order(m, "sales:order", &[("id", true)]),
        Ok("t0.id DESC NULLS FIRST".to_owned())
    );
    assert_eq!(
        order(
            m,
            "sales:order",
            &[("currency", false), ("created_at", true)]
        ),
        Ok(
            "t0.currency ASC NULLS LAST, t0.created_at DESC NULLS LAST, t0.id ASC NULLS LAST"
                .to_owned()
        )
    );
    // Contacts of other companies are out of everyone's reach, so the order of customer ids would
    // disclose them.
    assert_eq!(
        order(m, "sales:order", &[("customer", false)]),
        Err(vec![(code::NOT_READABLE, "/0/field".to_owned())])
    );
    assert_eq!(
        order(
            m,
            "contacts:contact",
            &[
                ("employer.name", false),
                ("tags", false),
                ("score", false),
                ("nope", false),
                ("api_token", false)
            ]
        ),
        Err(vec![
            (code::SORT_PATH, "/0/field".to_owned()),
            (code::NOT_SORTABLE, "/1/field".to_owned()),
            (code::NOT_STORED, "/2/field".to_owned()),
            (code::UNKNOWN_FIELD, "/3/field".to_owned()),
            (code::UNKNOWN_FIELD, "/4/field".to_owned()),
        ])
    );
}

#[test]
fn caller_conditions_on_a_ref_treat_hidden_targets_as_empty() {
    let reg = registry();
    let user = |filter: Json| {
        scoped(
            &reg,
            &["sales:user"],
            "sales:order",
            Operation::Read,
            Some(&filter),
        )
        .unwrap_or_else(|e| panic!("{e:?}"))
    };
    let rules = "EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE t1.owner = 7)";
    let seen = "EXISTS(contacts_contact t2 ON t2.id = t0.customer WHERE (t2.company IN [3, 4] AND t2.owner = 7))";
    // Positive comparisons hold only on a readable customer.
    assert_eq!(
        user(json!(["customer", "=", 5])),
        format!("({rules} AND ({seen} AND t0.customer = 5))")
    );
    assert_eq!(
        user(json!(["customer.id", "in", [5, 6]])),
        format!("({rules} AND ({seen} AND t0.customer IN [5, 6]))")
    );
    // Empty, and the two-valued negations, also hold on a hidden customer.
    assert_eq!(
        user(json!(["customer", "=", null])),
        format!("({rules} AND (t0.customer IS NULL OR NOT {seen}))")
    );
    assert_eq!(
        user(json!(["customer", "!=", 5])),
        format!("({rules} AND (t0.customer != 5 OR NOT {seen}))")
    );
    assert_eq!(
        user(json!(["customer", "!=", null])),
        format!("({rules} AND ({seen} AND t0.customer IS NOT NULL))")
    );
    // A target without read rules needs no guard: its foreign key keeps every id readable.
    assert_eq!(
        user(json!(["currency", "=", 2])),
        format!("({rules} AND t0.currency = 2)")
    );
    assert_eq!(
        user(json!(["customer", "not_in", [5]])),
        format!("({rules} AND ((t0.customer NOT IN [5] OR t0.customer IS NULL) OR NOT {seen}))")
    );
    // `not` negates the guarded condition as a whole (two-valued: `IS NOT TRUE`).
    assert_eq!(
        user(json!({"not": ["customer", "=", 5]})),
        format!("({rules} AND NOT ({seen} AND t0.customer = 5))")
    );
    assert_eq!(
        user(json!({"not": ["customer", "=", null]})),
        format!("({rules} AND NOT (t0.customer IS NULL OR NOT {seen}))")
    );
    // Constant lists need no guard.
    assert_eq!(user(json!(["customer", "in", []])), "FALSE");
    assert_eq!(user(json!(["customer", "not_in", []])), rules);
    // A context value is compared like any id.
    assert_eq!(
        user(json!(["customer", "=", {"$ctx": "user"}])),
        format!("({rules} AND ({seen} AND t0.customer = 7))")
    );
    // Through a hop: the order is cut to readable orders, then its customer guarded inside.
    let line = |filter: Json| {
        scoped(
            &reg,
            &["sales:user"],
            "sales:order_line",
            Operation::Read,
            Some(&filter),
        )
        .unwrap_or_else(|e| panic!("{e:?}"))
    };
    assert_eq!(
        line(json!(["order.customer", "=", 5])),
        "EXISTS(sales_order t1 ON t1.id = t0.order WHERE (EXISTS(contacts_contact t3 ON t3.id = t1.customer WHERE t3.owner = 7) AND (EXISTS(contacts_contact t2 ON t2.id = t1.customer WHERE (t2.company IN [3, 4] AND t2.owner = 7)) AND t1.customer = 5)))"
    );
    // Declared filters are trusted.
    assert_eq!(
        compile(&reg, "sales:order", &json!(["customer", "=", 5]), "sales"),
        "t0.customer = 5"
    );
}

#[test]
fn a_ref_to_an_unreadable_model_compares_as_empty() {
    // Without the right on currencies, every currency of an order is hidden from a salesperson.
    let mut manifests = common::all_json();
    for m in &mut manifests {
        if let Some(access) = m.get_mut("access").and_then(Json::as_array_mut) {
            access.retain(|a| a["model"] != "sales:currency");
        }
    }
    let manifests: Vec<_> = manifests.into_iter().map(common::manifest).collect();
    let reg = Registry::load(&manifests, &zn_engine::physical::Catalog::default())
        .unwrap_or_else(|f| panic!("{f:?}"));
    let user = |filter: Json| {
        scoped(
            &reg,
            &["sales:user"],
            "sales:order",
            Operation::Read,
            Some(&filter),
        )
        .unwrap_or_else(|e| panic!("{e:?}"))
    };
    let rules = "EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE t1.owner = 7)";
    assert_eq!(user(json!(["currency", "=", 2])), "FALSE");
    assert_eq!(user(json!(["currency", "=", null])), rules);
    assert_eq!(user(json!(["currency", "!=", 2])), rules);
    assert_eq!(user(json!(["currency", "in", []])), "FALSE");
}

#[test]
fn grouping_on_a_ref_needs_every_target_readable() {
    let reg = registry();
    let ctx = ctx();
    let set = reg.role_set(["sales:manager"]);
    let mut c = Compiler::new(&reg, &ctx);
    let model = handle(&reg, "sales:order");
    let Ok(Access::Allow(scope)) = c.scope(model, &set, Operation::Read, None) else {
        panic!("the manager reads orders");
    };
    let field = |name: &str| {
        reg.get(model)
            .and_then(|m| m.field(name))
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert!(c.sees_every_target_of(&scope, field("currency")));
    assert!(!c.sees_every_target_of(&scope, field("customer")));
    assert!(!c.sees_every_target_of(&scope, field("lines")), "not a ref");
    let line_currency = reg
        .model("sales:order_line")
        .and_then(|m| m.field("currency"))
        .unwrap_or_else(|| panic!("line currency"));
    assert!(
        !c.sees_every_target_of(&scope, line_currency),
        "a field of another model"
    );
    // The probes leave no errors behind.
    assert!(c.order(&scope, &[]).is_ok());
}

#[test]
fn zn_check_refuses_a_reference_in_a_default_order() {
    let mut manifests = common::all_json();
    for m in &mut manifests {
        let models = m.get_mut("models").and_then(Json::as_array_mut);
        for model in models.into_iter().flatten() {
            if model["id"] == "sales:order" {
                model["order"] = json!([{"field": "customer"}, {"field": "number"}]);
            }
        }
    }
    let manifests: Vec<_> = manifests.into_iter().map(common::manifest).collect();
    let found = Registry::load(&manifests, &zn_engine::physical::Catalog::default())
        .err()
        .unwrap_or_default();
    let codes: Vec<(&str, &str)> = found.iter().map(|f| (f.code, f.pointer.as_str())).collect();
    assert_eq!(codes, [(code::REF_ORDER, "/models/1/order/0/field")]);
}

/// Every error a caller holding `roles` gets for `filter` on `model`, or for sorting it by `sort`.
fn caller_errors(
    reg: &Registry,
    roles: &[&str],
    model: &str,
    filter: Option<&Json>,
    sort: &[&str],
) -> Vec<zn_engine::compile::CompileError> {
    let ctx = ctx();
    let set = reg.role_set(roles.iter().copied());
    let mut c = Compiler::new(reg, &ctx);
    match c.scope_json(handle(reg, model), &set, Operation::Read, filter) {
        Err(e) => e,
        Ok(Access::Deny) => panic!("{roles:?} reads {model}"),
        Ok(Access::Allow(scope)) => {
            let terms: Vec<OrderTerm> = sort
                .iter()
                .map(|f| OrderTerm {
                    field: (*f).to_owned(),
                    desc: false,
                })
                .collect();
            c.order(&scope, &terms).err().unwrap_or_default()
        }
    }
}

/// Unreadable means not found (CLAUDE.md rule 9; audit 4.3): a caller's filter or sort naming a
/// secret field, or a path into a model it cannot read, gets byte for byte the error of a field
/// that does not exist (code, pointer, message, fix), but for the name it typed.
#[test]
fn unreadable_looks_missing_in_every_caller_error() {
    let reg = registry();
    // `path` names `hidden`; the same path naming `nope` instead must fail the same way.
    let same = |roles: &[&str], model: &str, path: &str, hidden: &str| {
        let filter = |p: &str| json!([p, "!=", null]);
        let missing = path.replace(hidden, "nope");
        let got = caller_errors(&reg, roles, model, Some(&filter(path)), &[]);
        let want = caller_errors(&reg, roles, model, Some(&filter(&missing)), &[]);
        assert_eq!(got.len(), 1, "{path}: {got:?}");
        let shown = |e: &zn_engine::compile::CompileError| {
            (e.code, e.pointer.clone(), e.message.clone(), e.fix.clone())
        };
        let got = shown(&got[0]);
        let mut want = shown(&want[0]);
        want.2 = want.2.replace("nope", hidden);
        assert_eq!(got, want, "{path} looks like {missing}");
    };
    let contacts = &["contacts:user"];
    let invoicing = &["invoicing:user"];
    // The models out of reach of each caller.
    assert_eq!(rows(&reg, contacts, "sales:order", Operation::Read), "DENY");
    assert_eq!(
        rows(&reg, invoicing, "sales:order", Operation::Read),
        "DENY"
    );
    assert_eq!(
        rows(&reg, &["sales:user"], "invoicing:invoice", Operation::Read),
        "DENY"
    );
    // A secret field.
    same(contacts, "contacts:contact", "api_token", "api_token");
    // `children` into an unreadable model, as a value and as a path.
    same(contacts, "contacts:contact", "orders", "orders");
    same(contacts, "contacts:contact", "orders.number", "orders");
    // A `ref` path into an unreadable model, directly and after a readable hop.
    same(
        invoicing,
        "invoicing:invoice",
        "source_order.number",
        "source_order",
    );
    same(
        invoicing,
        "invoicing:invoice",
        "customer.orders.number",
        "orders",
    );
    same(
        invoicing,
        "invoicing:invoice",
        "customer.api_token",
        "api_token",
    );
    // `ref_many` into an unreadable model.
    same(&["sales:user"], "sales:order", "invoices", "invoices");
    same(
        &["sales:user"],
        "sales:order",
        "invoices.number",
        "invoices",
    );
    // Sorting on a secret field, or on `children`/`ref_many` into an unreadable model: the same
    // (code, pointer, message, fix) as sorting on a field that does not exist.
    let sorted = |roles: &[&str], model: &str, field: &str| {
        let got = caller_errors(&reg, roles, model, None, &[field]);
        let want = caller_errors(&reg, roles, model, None, &["nope"]);
        assert_eq!(got.len(), 1, "sort {field}: {got:?}");
        assert_eq!(want.len(), 1, "sort nope: {want:?}");
        let (g, w) = (&got[0], &want[0]);
        assert_eq!(
            (g.code, g.pointer.clone(), g.message.clone(), g.fix.clone()),
            (
                w.code,
                w.pointer.clone(),
                w.message.replace("nope", field),
                w.fix.clone()
            ),
            "sort {field} looks like sort nope"
        );
    };
    sorted(contacts, "contacts:contact", "api_token");
    sorted(contacts, "contacts:contact", "orders");
    sorted(&["sales:user"], "sales:order", "invoices");
}

/// No error a caller gets names a secret field or a model it cannot read, whichever field it gets
/// wrong and however (unknown field, operator, value, path, sort).
#[test]
fn no_caller_error_names_a_secret_field_or_an_unreadable_model() {
    let reg = registry();
    let cases: [(&[&str], &str, &[&str]); 3] = [
        (
            &["contacts:user"],
            "contacts:contact",
            &["api_token", "sales:order"],
        ),
        (
            &["invoicing:user"],
            "invoicing:invoice",
            &["sales:order", "api_token"],
        ),
        (&["sales:user"], "sales:order", &["invoicing:invoice"]),
    ];
    for (roles, model, hidden) in cases {
        let mut errors = Vec::new();
        for (filter, sort) in [
            (json!(["nope", "=", 1]), "nope"),
            (json!(["name", "~", 1]), "nope"),
            (json!(["employer.nope", "=", 1]), "tags"),
            (json!(["customer.nope", "=", 1]), "customer"),
            (json!(["number", "between", 1]), "data"),
            (
                json!({"and": [["nope.x", "=", 1], ["orders", "=", "x"]]}),
                "orders",
            ),
        ] {
            errors.extend(caller_errors(&reg, roles, model, Some(&filter), &[]));
            errors.extend(caller_errors(&reg, roles, model, None, &[sort]));
        }
        assert_ne!(errors.len(), 0);
        for e in &errors {
            let text = format!("{} {}", e.message, e.fix.as_deref().unwrap_or_default());
            for name in hidden {
                assert!(!text.contains(name), "{roles:?} on {model}: {text}");
            }
        }
    }
}

#[test]
fn caller_filter_limits_follow_the_operators_settings() {
    use zn_engine::compile::FilterLimits;
    let reg = registry();
    let set = reg.role_set(["contacts:user"]);
    let model = handle(&reg, "contacts:contact");
    let limits = FilterLimits {
        nodes: 3,
        list_values: 2,
        values: 3,
    };
    let ctx = ctx().with_filter_limits(limits);
    assert_eq!(ctx.filter_limits(), limits);
    let run = |filter: Json| {
        Compiler::new(&reg, &ctx)
            .scope_json(model, &set, Operation::Read, Some(&filter))
            .map(|_| ())
            .map_err(|e| {
                e.into_iter()
                    .map(|e| (e.code, e.pointer))
                    .collect::<Vec<_>>()
            })
    };
    // At each limit: compiles.
    assert_eq!(
        run(json!({"or": [["owner", "=", 1], ["owner", "=", 2]]})),
        Ok(())
    );
    assert_eq!(run(json!(["owner", "in", [1, 2]])), Ok(()));
    assert_eq!(
        run(json!({"or": [["owner", "in", [1, 2]], ["owner", "in", [3]]]})),
        Ok(())
    );
    // One past each: refused with its code, never cut.
    assert_eq!(
        run(json!({"or": [["owner", "=", 1], ["owner", "=", 2], ["owner", "=", 3]]})),
        Err(vec![(code::FILTER_SIZE, String::new())])
    );
    assert_eq!(
        run(json!(["owner", "in", [1, 2, 3]])),
        Err(vec![(code::LIST_SIZE, "/2".to_owned())])
    );
    assert_eq!(
        run(json!({"or": [["owner", "in", [1, 2]], ["owner", "in", [3, 4]]]})),
        Err(vec![(code::LIST_SIZE, String::new())])
    );
    // The defaults are the documented constants.
    assert_eq!(common::ctx().filter_limits(), FilterLimits::DEFAULT);
    assert_eq!(FilterLimits::DEFAULT.nodes, MAX_FILTER_NODES);
    assert_eq!(FilterLimits::DEFAULT.list_values, MAX_LIST_VALUES);
}

// ── the window filter from a caller | docs/decisions.md 4.2 part 3, #603 PR 0 ──

#[test]
fn a_callers_window_is_f217_at_its_pointer_until_it_compiles() {
    let reg = registry();
    let user = |filter: Json| {
        scoped(
            &reg,
            &["contacts:user"],
            "contacts:contact",
            Operation::Read,
            Some(&filter),
        )
    };
    let window =
        json!({"window": {"start": "last_contacted", "from": "2026-01-01", "to": "2026-02-01"}});
    assert_eq!(
        user(window.clone()),
        Err(vec![(code::WINDOW, "/window".to_owned())])
    );
    assert_eq!(
        user(json!({"and": [window.clone(), ["owner", "=", 7]]})),
        Err(vec![(code::WINDOW, "/and/0/window".to_owned())])
    );
    // The refusal names no field: an unknown or unreadable start answers the same.
    for start in ["nope", "company.name", "notes"] {
        let other = json!({"window": {"start": start, "end": "x", "from": "a", "to": "b"}});
        assert_eq!(
            user(other),
            Err(vec![(code::WINDOW, "/window".to_owned())]),
            "{start}"
        );
    }
    // A malformed window is the parser's, at its part.
    assert_eq!(
        user(json!({"window": {"start": "a..b", "from": "a", "to": "b"}})),
        Err(vec![(code::FILTER_SYNTAX, "/window/start".to_owned())])
    );
}

#[test]
fn a_window_counts_as_one_node_of_a_callers_filter() {
    use zn_engine::compile::FilterLimits;
    let reg = registry();
    let set = reg.role_set(["contacts:user"]);
    let model = handle(&reg, "contacts:contact");
    let ctx = ctx().with_filter_limits(FilterLimits {
        nodes: 3,
        list_values: 2,
        values: 3,
    });
    let run = |filter: Json| {
        Compiler::new(&reg, &ctx)
            .scope_json(model, &set, Operation::Read, Some(&filter))
            .map(|_| ())
            .map_err(|e| {
                e.into_iter()
                    .map(|e| (e.code, e.pointer))
                    .collect::<Vec<_>>()
            })
    };
    let window = json!({"window": {"start": "last_contacted", "end": "last_contacted", "from": "a", "to": "b"}});
    // The group, the window and one condition: at the limit, so only the window's own refusal.
    assert_eq!(
        run(json!({"or": [window.clone(), ["owner", "=", 1]]})),
        Err(vec![(code::WINDOW, "/or/0/window".to_owned())])
    );
    assert_eq!(
        run(json!({"or": [window, ["owner", "=", 1], ["owner", "=", 2]]})),
        Err(vec![(code::FILTER_SIZE, String::new())])
    );
}

#[test]
fn a_filter_logic_gives_is_capped_parsed_and_compiled_as_its_module_wrote_it() {
    use zn_engine::compile::FilterLimits;
    let reg = registry();
    let model = handle(&reg, "contacts:contact");
    let ctx = ctx().with_filter_limits(FilterLimits {
        nodes: 3,
        list_values: 2,
        values: 3,
    });
    let run = |filter: Json, module: &str| {
        Compiler::new(&reg, &ctx)
            .logic_filter_json(model, &filter, module)
            .map(|_| ())
            .map_err(|e| {
                e.into_iter()
                    .map(|e| (e.code, e.pointer))
                    .collect::<Vec<_>>()
            })
    };
    // At the caps: compiles, as the module wrote it (no caller read check here).
    assert_eq!(run(json!(["owner", "in", [1, 2]]), "contacts"), Ok(()));
    assert_eq!(
        run(
            json!({"or": [["owner", "=", 1], ["owner", "=", 2]]}),
            "contacts"
        ),
        Ok(())
    );
    // One past each cap: refused with its code, never cut.
    assert_eq!(
        run(
            json!({"or": [["owner", "=", 1], ["owner", "=", 2], ["owner", "=", 3]]}),
            "contacts"
        ),
        Err(vec![(code::FILTER_SIZE, String::new())])
    );
    assert_eq!(
        run(json!(["owner", "in", [1, 2, 3]]), "contacts"),
        Err(vec![(code::LIST_SIZE, "/2".to_owned())])
    );
    // Not a filter: the parser's code at its pointer.
    assert_eq!(
        run(json!({"and": [["owner", "~", 1]]}), "contacts"),
        Err(vec![(code::FILTER_SYNTAX, "/and/0/1".to_owned())])
    );
    // A field that does not exist is the compiler's refusal, at its pointer.
    assert_eq!(
        run(json!(["nope", "=", 1]), "contacts"),
        Err(vec![(code::UNKNOWN_FIELD, "/0".to_owned())])
    );
}

// ── a caller's path through a reference, and a related record's id | #989 ──

/// The read rules of a related record stand inside the `EXISTS`, so one the caller cannot read
/// answers as none: an unreadable customer matches `!=` like an empty one, and a condition on a
/// related record's id means what the SDK says.
#[test]
fn a_callers_negation_through_a_relation_keeps_the_read_rules_inside() {
    let reg = registry();
    let user = |model: &str, filter: Json| {
        scoped(&reg, &["sales:user"], model, Operation::Read, Some(&filter))
            .unwrap_or_else(|e| panic!("{e:?}"))
    };
    let rules = "EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE t1.owner = 7)";
    let seen = "(t2.company IN [3, 4] AND t2.owner = 7)";
    for (filter, leaf) in [
        (json!(["customer.name", "!=", "Acme"]), "t2.name = 'Acme'"),
        (json!(["customer.name", "=", null]), "t2.name IS NOT NULL"),
        (json!(["customer.owner", "not_in", [1]]), "t2.owner IN [1]"),
    ] {
        assert_eq!(
            user("sales:order", filter.clone()),
            format!(
                "({rules} AND NOT EXISTS(contacts_contact t2 ON t2.id = t0.customer WHERE ({seen} AND {leaf})))"
            ),
            "{filter}"
        );
    }
    // A reference at the end of the path: guarded inside, by the opposite operator.
    assert_eq!(
        user("sales:order_line", json!(["order.customer", "!=", 5])),
        "NOT EXISTS(sales_order t1 ON t1.id = t0.order WHERE (EXISTS(contacts_contact t3 ON t3.id = t1.customer WHERE t3.owner = 7) AND (EXISTS(contacts_contact t2 ON t2.id = t1.customer WHERE (t2.company IN [3, 4] AND t2.owner = 7)) AND t1.customer = 5)))"
    );
    let contact = |filter: Json| {
        scoped(
            &reg,
            &["contacts:user"],
            "contacts:contact",
            Operation::Read,
            Some(&filter),
        )
        .unwrap_or_else(|e| panic!("{e:?}"))
    };
    let own = "(t0.company IN [3, 4] AND t0.owner = 7)";
    assert_eq!(
        contact(json!(["employees.id", "!=", 5])),
        format!(
            "({own} AND EXISTS(contacts_contact t1 ON t1.employer = t0.id WHERE (t1.id != 5 AND (t1.company IN [3, 4] AND t1.owner = 7))))"
        )
    );
    // Tags have no read rule: the link alone answers.
    assert_eq!(
        contact(json!(["tags.id", "!=", 5])),
        format!(
            "({own} AND EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE t1.target != 5))"
        )
    );
    assert_eq!(contact(json!(["tags.id", "=", null])), "FALSE");
}
