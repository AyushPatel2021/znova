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
    assert_eq!(
        user(json!(["api_token", "=", "x"])),
        err(code::NOT_READABLE, "/0")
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
        err(code::NOT_READABLE, "/0")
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
        Ok("t0.date_order DESC NULLS LAST, t0.id ASC NULLS LAST".to_owned())
    );
    assert_eq!(
        order(m, "sales:order", &[("id", true)]),
        Ok("t0.id DESC NULLS LAST".to_owned())
    );
    assert_eq!(
        order(
            m,
            "sales:order",
            &[("customer", false), ("created_at", true)]
        ),
        Ok(
            "t0.customer ASC NULLS LAST, t0.created_at DESC NULLS LAST, t0.id ASC NULLS LAST"
                .to_owned()
        )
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
            (code::NOT_READABLE, "/4/field".to_owned()),
        ])
    );
}
