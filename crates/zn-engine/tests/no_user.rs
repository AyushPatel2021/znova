//! A run as a role has no user (`Ctx::user` is `None`): every condition on `$ctx user` keeps rows
//! out, whatever its operator, inside any `and` / `or` and under any number of `not`s. Golden trees per
//! operator and shape, record rules through `scope`, errors still reported, and a property check: over
//! every small filter tree and every row, no user never matches a row some user would not match.

mod common;

use common::{ctx, handle, pairs, registry, role_ctx, show, today, user_ctx};
use serde_json::{Value as Json, json};
use zn_engine::check::code;
use zn_engine::compile::{Access, CompanyScope, Compiler, Ctx};
use zn_engine::filter::Filter;
use zn_engine::registry::{Operation, Registry};
use zn_sql::query::{CmpOp, Cond, Value};

const CONTACT: &str = "contacts:contact";
fn user() -> Json {
    json!({"$ctx": "user"})
}

fn ctx_for(user: Option<i64>) -> Ctx {
    user.map_or_else(role_ctx, user_ctx)
}

fn parse(filter: &Json) -> Filter {
    Filter::from_json(filter).unwrap_or_else(|e| panic!("{filter}: {e}"))
}

/// A filter declared by the module of `model`, compiled for `user`.
fn cond(reg: &Registry, model: &str, filter: &Json, user: Option<i64>) -> Cond {
    let ctx = ctx_for(user);
    let by = model.split(':').next().unwrap_or_default();
    Compiler::new(reg, &ctx)
        .filter(handle(reg, model), &parse(filter), by)
        .unwrap_or_else(|e| panic!("{filter}: {e:?}"))
}

fn shown(reg: &Registry, model: &str, filter: &Json) -> String {
    show(&cond(reg, model, filter, None))
}

#[test]
fn every_operator_and_shape_is_false() {
    let reg = registry();
    let ops = ["=", "!=", "<", "<=", ">", ">="];
    let mut cases: Vec<(&str, Json)> = Vec::new();
    // An int column takes every comparison.
    for op in ops {
        cases.push((CONTACT, json!(["owner", op, user()])));
    }
    // A ref column, a system id, a ref_many, a children relation and a dotted path take = != in
    // not_in; a list holding the placeholder counts too.
    for path in [
        "owner",
        "employer",
        "created_by",
        "tags",
        "employees",
        "employer.owner",
    ] {
        for op in ["=", "!="] {
            cases.push((CONTACT, json!([path, op, user()])));
        }
        for op in ["in", "not_in"] {
            cases.push((CONTACT, json!([path, op, [user()]])));
            cases.push((CONTACT, json!([path, op, [1, user()]])));
        }
    }
    cases.push(("sales:order", json!(["customer.owner", "=", user()])));
    cases.push(("sales:order", json!(["customer.owner", "!=", user()])));
    cases.push(("sales:order", json!(["lines", "not_in", [user()]])));
    for (model, leaf) in cases {
        assert_eq!(shown(&reg, model, &leaf), "FALSE", "{leaf}");
        let not = json!({ "not": leaf });
        assert_eq!(shown(&reg, model, &not), "FALSE", "{not}");
        let twice = json!({ "not": { "not": leaf } });
        assert_eq!(shown(&reg, model, &twice), "FALSE", "{twice}");
    }
}

#[test]
fn inside_and_or_not() {
    let reg = registry();
    let mine = json!(["owner", "=", user()]);
    let not_mine = json!(["owner", "!=", user()]);
    let company = json!(["kind", "=", "company"]);
    let cases = [
        (
            json!({"or": [company, mine]}),
            "(t0.kind = 'company' OR FALSE)",
        ),
        (
            json!({"and": [company, not_mine]}),
            "(t0.kind = 'company' AND FALSE)",
        ),
        (
            json!({"not": {"or": [company, not_mine]}}),
            "NOT (t0.kind = 'company' OR TRUE)",
        ),
        (
            json!({"not": {"and": [company, {"not": mine}]}}),
            "NOT (t0.kind = 'company' AND TRUE)",
        ),
        (
            json!({"or": [{"not": mine}, {"not": {"not": not_mine}}]}),
            "(FALSE OR FALSE)",
        ),
    ];
    for (filter, want) in cases {
        assert_eq!(shown(&reg, CONTACT, &filter), want, "{filter}");
    }
}

#[test]
fn other_placeholders_still_bind() {
    let reg = registry();
    let cases = [
        (json!(["owner", "=", 1]), "t0.owner = 1"),
        (json!(["owner", "in", [1, 2]]), "t0.owner IN [1, 2]"),
        (json!(["owner", "=", {"$ctx": "tenant"}]), "t0.owner = 1"),
        // The fixtures declare no principal, so no company model: a role run's `$ctx companies`
        // has nothing to test against and fails closed under any operator and polarity
        // (modules.rs proves the company table form on base). It has no current company either,
        // so `$ctx company` fails closed like `$ctx user`.
        (json!(["company", "in", {"$ctx": "companies"}]), "FALSE"),
        (json!(["company", "not_in", {"$ctx": "companies"}]), "FALSE"),
        (
            json!({"not": ["company", "in", {"$ctx": "companies"}]}),
            "FALSE",
        ),
        (
            json!({"not": ["company", "not_in", {"$ctx": "companies"}]}),
            "FALSE",
        ),
        (
            json!({"not": ["company", "=", {"$ctx": "company"}]}),
            "FALSE",
        ),
    ];
    for (filter, want) in cases {
        assert_eq!(shown(&reg, CONTACT, &filter), want, "{filter}");
    }
}

/// Rows of `model` that `roles` may `op` with no user.
fn rows(reg: &Registry, roles: &[&str], model: &str, filter: Option<&Json>) -> String {
    let ctx = ctx_for(None);
    let set = reg.role_set(roles.iter().copied());
    match Compiler::new(reg, &ctx).scope_json(handle(reg, model), &set, Operation::Read, filter) {
        Ok(Access::Deny) => "DENY".to_owned(),
        Ok(Access::Allow(scope)) => show(&scope.rows),
        Err(e) => panic!("{:?}", pairs(e)),
    }
}

#[test]
fn record_rules_on_the_user_grant_nothing() {
    let reg = registry();
    assert_eq!(rows(&reg, &["contacts:user"], CONTACT, None), "FALSE");
    // A role without a grant rule of its own keeps its company rule, which reads nothing here: the
    // fixtures declare no company model, so a role run's every company is none.
    assert_eq!(rows(&reg, &["contacts:manager"], CONTACT, None), "FALSE");
    assert_eq!(rows(&reg, &["sales:user"], "sales:order", None), "FALSE");
    // A caller's `not` does not flip the record rules that cut the related rows: with no user the
    // role reads no customer, which then compares as empty (as for any caller who cannot read it),
    // and the caller's filter stays within the role's own rows.
    let filter = json!({"not": ["customer.name", "=", "Ann"]});
    assert_eq!(
        rows(
            &reg,
            &["invoicing:user"],
            "invoicing:invoice",
            Some(&filter)
        ),
        "NOT EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE FALSE)"
    );
    let filter = json!({"not": ["owner", "!=", user()]});
    assert_eq!(
        rows(&reg, &["contacts:manager"], CONTACT, Some(&filter)),
        "FALSE"
    );
}

#[test]
fn errors_are_still_reported() {
    let reg = registry();
    let ctx = ctx_for(None);
    let check = |filter: Json| {
        Compiler::new(&reg, &ctx)
            .filter(handle(&reg, CONTACT), &parse(&filter), "contacts")
            .map_err(pairs)
    };
    assert_eq!(
        check(json!(["nope", "=", user()])),
        Err(vec![(code::UNKNOWN_FIELD, "/0".to_owned())])
    );
    assert_eq!(
        check(json!({"not": ["name", "=", user()]})),
        Err(vec![(code::CTX_KIND, "/not/2".to_owned())])
    );
    let set = reg.role_set(["contacts:manager"]);
    let err = Compiler::new(&reg, &ctx)
        .scope_json(
            handle(&reg, CONTACT),
            &set,
            Operation::Read,
            Some(&json!(["api_token", "=", user()])),
        )
        .map_err(pairs);
    // A secret field looks missing to a caller.
    assert_eq!(err, Err(vec![(code::UNKNOWN_FIELD, "/0".to_owned())]));
}

/// One row as the property check sees it.
#[derive(Clone, Copy)]
struct Row {
    owner: Option<i64>,
    kind: Option<&'static str>,
}

/// SQL truth of `cond` on `row` as the renderer emits it: `!=` is `IS DISTINCT FROM`, `not` is
/// `IS NOT TRUE`, otherwise three-valued.
fn truth(cond: &Cond, row: Row) -> Option<bool> {
    let int = |v: &Value| match v {
        Value::Int(i) => *i,
        other => panic!("unexpected {other:?}"),
    };
    match cond {
        Cond::True => Some(true),
        Cond::False => Some(false),
        Cond::Cmp { col, op, value } if col.column.as_str() == "owner" => {
            let (v, Some(o)) = (int(value), row.owner) else {
                return (*op == CmpOp::Ne).then_some(true);
            };
            Some(match op {
                CmpOp::Eq => o == v,
                CmpOp::Ne => o != v,
                CmpOp::Lt => o < v,
                CmpOp::Le => o <= v,
                CmpOp::Gt => o > v,
                CmpOp::Ge => o >= v,
            })
        }
        Cond::Cmp { col, op, value } if col.column.as_str() == "kind" => {
            let Value::Text(v) = value else {
                panic!("unexpected {value:?}")
            };
            assert_eq!(*op, CmpOp::Eq);
            row.kind.map(|k| k == v)
        }
        Cond::In {
            values, negated, ..
        } => row
            .owner
            .map(|o| values.iter().any(|v| int(v) == o) != *negated),
        Cond::IsNull { negated, .. } => Some(row.owner.is_none() != *negated),
        Cond::And(parts) | Cond::Or(parts) => {
            // `and` is decided by a false part, `or` by a true one; else unknown wins.
            let decides = matches!(cond, Cond::Or(_));
            let vals: Vec<Option<bool>> = parts.iter().map(|p| truth(p, row)).collect();
            if vals.contains(&Some(decides)) {
                Some(decides)
            } else if vals.contains(&None) {
                None
            } else {
                Some(!decides)
            }
        }
        Cond::Not(inner) => Some(truth(inner, row) != Some(true)),
        other => panic!("unexpected {other:?}"),
    }
}

fn matches(cond: &Cond, row: Row) -> bool {
    truth(cond, row) == Some(true)
}

/// Every filter tree of up to two levels over the user leaves and two others, each with whether it
/// names only the user.
fn trees() -> Vec<(Json, bool)> {
    let user_leaves: Vec<Json> = ["=", "!=", "<", "<=", ">", ">="]
        .into_iter()
        .map(|op| json!(["owner", op, user()]))
        .chain(["in", "not_in"].map(|op| json!(["owner", op, [user()]])))
        .collect();
    let other = [json!(["kind", "=", "company"]), json!(["owner", "=", 1])];
    let leaves: Vec<(Json, bool)> = user_leaves
        .iter()
        .map(|l| (l.clone(), true))
        .chain(other.iter().map(|l| (l.clone(), false)))
        .collect();
    // (filter, whether it names only the user)
    let mut one: Vec<(Json, bool)> = leaves.clone();
    one.extend(leaves.iter().map(|(l, u)| (json!({ "not": l }), *u)));
    let mut trees = one.clone();
    for (a, ua) in &one {
        for (b, ub) in &one {
            trees.push((json!({ "and": [a, b] }), *ua && *ub));
            trees.push((json!({ "or": [a, b] }), *ua && *ub));
        }
    }
    let negated: Vec<(Json, bool)> = trees
        .iter()
        .map(|(t, u)| (json!({ "not": t }), *u))
        .collect();
    trees.extend(negated);
    trees
}

/// Rows over every owner and kind the leaves tell apart, nulls included.
fn rows_to_try() -> Vec<Row> {
    let mut rows = Vec::new();
    for owner in [None, Some(1), Some(2), Some(3)] {
        for kind in [None, Some("company"), Some("person")] {
            rows.push(Row { owner, kind });
        }
    }
    rows
}

/// Every value bound anywhere in `cond`.
fn bound(cond: &Cond, out: &mut Vec<Value>) {
    match cond {
        Cond::Cmp { value, .. } => out.push(value.clone()),
        Cond::In { values, .. } => out.extend(values.iter().cloned()),
        Cond::And(parts) | Cond::Or(parts) => parts.iter().for_each(|p| bound(p, out)),
        Cond::Not(inner) => bound(inner, out),
        Cond::Exists(e) => bound(&e.filter, out),
        _ => {}
    }
}

/// No placeholder id stands in for the missing user: the trees name no literal 0.
fn binds_no_stand_in(filter: &Json, cond: &Cond) {
    let mut values = Vec::new();
    bound(cond, &mut values);
    assert!(!values.contains(&Value::Int(0)), "{filter} binds 0");
}

#[test]
fn no_user_never_matches_more_than_any_user() {
    let reg = registry();
    let trees = trees();
    let rows = rows_to_try();
    // Not vacuous: no user still matches rows, and users match rows it does not.
    let (mut kept, mut cut) = (0_usize, 0_usize);
    for (filter, only_user) in &trees {
        let none = cond(&reg, CONTACT, filter, None);
        binds_no_stand_in(filter, &none);
        let users: Vec<Cond> = (1..=3)
            .map(|u| cond(&reg, CONTACT, filter, Some(u)))
            .collect();
        for row in &rows {
            if matches(&none, *row) {
                assert!(!only_user, "{filter} matches a row with no user");
                kept += 1;
                for (u, c) in users.iter().enumerate() {
                    assert!(
                        matches(c, *row),
                        "{filter}: no user matches a row user {u} does not"
                    );
                }
            } else if users.iter().any(|c| matches(c, *row)) {
                cut += 1;
            }
        }
    }
    assert!(
        trees.len() > 1000 && kept > 1000 && cut > 1000,
        "{kept} {cut}"
    );
}

/// `immutable_when` on contacts:contact through the deny entry, for `user`.
fn denied(reg: &Registry, filter: &Json, user: Option<i64>) -> Cond {
    let ctx = ctx_for(user);
    Compiler::new(reg, &ctx)
        .denying_filter(handle(reg, CONTACT), &parse(filter), "contacts")
        .unwrap_or_else(|e| panic!("{filter}: {e:?}"))
}

#[test]
fn a_denying_filter_on_the_user_refuses() {
    let reg = registry();
    let leaves = [
        json!(["owner", "=", user()]),
        json!(["owner", "!=", user()]),
        json!(["owner", "in", [user()]]),
        json!(["owner", "not_in", [user()]]),
        json!(["owner", "not_in", [1, user()]]),
        json!(["employer.owner", "=", user()]),
        json!(["tags", "!=", user()]),
    ];
    for leaf in leaves {
        assert_eq!(show(&denied(&reg, &leaf, None)), "TRUE", "{leaf}");
        let not = json!({ "not": leaf });
        assert_eq!(show(&denied(&reg, &not, None)), "TRUE", "{not}");
        let twice = json!({ "not": { "not": leaf } });
        assert_eq!(show(&denied(&reg, &twice, None)), "TRUE", "{twice}");
    }
    let posted = json!({"and": [["kind", "=", "company"], ["owner", "!=", user()]]});
    assert_eq!(
        show(&denied(&reg, &posted, None)),
        "(t0.kind = 'company' AND TRUE)"
    );
    // With a user the deny entry compiles like the allow entry.
    assert_eq!(
        show(&denied(&reg, &posted, Some(7))),
        show(&cond(&reg, CONTACT, &posted, Some(7)))
    );
}

#[test]
fn no_user_is_refused_wherever_any_user_is() {
    let reg = registry();
    let rows = rows_to_try();
    let (mut refused, mut extra) = (0_usize, 0_usize);
    for (filter, only_user) in &trees() {
        let none = denied(&reg, filter, None);
        binds_no_stand_in(filter, &none);
        let users: Vec<Cond> = (1..=3).map(|u| denied(&reg, filter, Some(u))).collect();
        for row in &rows {
            if matches(&none, *row) {
                refused += 1;
                if !users.iter().any(|c| matches(c, *row)) {
                    extra += 1;
                }
            } else {
                assert!(!only_user, "{filter} lets a row through with no user");
                for (u, c) in users.iter().enumerate() {
                    assert!(
                        !matches(c, *row),
                        "{filter}: user {u} is refused a row no user is not"
                    );
                }
            }
        }
    }
    assert!(refused > 1000 && extra > 1000, "{refused} {extra}");
}

#[test]
fn a_role_run_has_no_user_and_every_company() {
    let run = Ctx::role_run(1, today());
    assert_eq!(
        (
            run.user(),
            run.company(),
            run.companies(),
            run.tenant(),
            run.today(),
            run.zone()
        ),
        (None, None, CompanyScope::Every, 1, today(), "UTC")
    );
}

#[test]
fn a_user_works_in_one_of_its_companies() {
    let c = ctx();
    assert_eq!(
        (
            c.user(),
            c.company(),
            c.companies(),
            c.tenant(),
            c.today(),
            c.zone()
        ),
        (
            Some(7),
            Some(3),
            CompanyScope::Listed(&[3, 4]),
            1,
            today(),
            "Europe/Brussels"
        )
    );
    // A current company outside the list, or no company at all: no caller.
    assert_eq!(
        Ctx::for_user(1, 7, 5, vec![3, 4], today(), "Europe/Brussels".to_owned()),
        None
    );
    assert_eq!(
        Ctx::for_user(1, 7, 3, Vec::new(), today(), "Europe/Brussels".to_owned()),
        None
    );
}
