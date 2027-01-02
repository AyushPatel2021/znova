//! Sensitive fields in a caller's query (docs/decisions.md 7.11 part 2, "Query model"): only null
//! tests, plus `=` and `in` on a lookup field; every other operator, a sort, a group or a measure
//! answers `ZN-H687`, naming the field and the operator, never a value. The compiler refuses them for
//! callers, so every channel inherits it; a declared filter is `zn check`'s (`ZN-E262`).

mod common;

use common::{all_json, declared_result, handle, manifest, scoped, show_order};
use serde_json::{Value as Json, json};
use zn_engine::compile::{Access, CompileError, Compiler, sensitive_unusable};
use zn_engine::manifest::OrderTerm;
use zn_engine::physical::Catalog;
use zn_engine::registry::{Operation, Registry};

const CONTACTS: usize = 0;
const MANAGER: &[&str] = &["contacts:manager"];
const SALES: &[&str] = &["sales:manager"];

/// Sets `flags` on the field `name` of `contacts:contact` in the fixture JSON.
fn flag(m: &mut [Json], name: &str, flags: &Json) {
    let fields = m[CONTACTS]
        .pointer_mut("/models/1/fields")
        .and_then(Json::as_array_mut)
        .unwrap_or_else(|| panic!("the contacts fixture has its fields"));
    let field = fields
        .iter_mut()
        .find(|f| f["name"] == name)
        .and_then(Json::as_object_mut)
        .unwrap_or_else(|| panic!("no field {name}"));
    for (k, v) in flags.as_object().into_iter().flatten() {
        field.insert(k.clone(), v.clone());
    }
}

/// The fixtures with `email` sensitive with a lookup, `birthday` and `notes` sensitive without one.
fn registry() -> Registry {
    let mut m = all_json();
    // A sealed value is never indexed (`ZN-E262`) nor seen by AI paths (`ZN-E268`).
    let lookup = json!({"pii": true, "sensitive": true, "lookup": true, "index": false});
    let sealed = json!({"pii": true, "sensitive": true, "ai": false});
    flag(&mut m, "email", &lookup);
    flag(&mut m, "birthday", &sealed);
    flag(&mut m, "notes", &sealed);
    // Search and embeddings would hold the values in plain (`ZN-E269`).
    if let Some(capabilities) = m[CONTACTS].pointer_mut("/models/1/capabilities") {
        *capabilities = json!({"history": true});
    }
    let manifests: Vec<_> = m.into_iter().map(manifest).collect();
    match Registry::load(&manifests, &Catalog::default()) {
        Ok(r) => r,
        Err(findings) => panic!("fixtures must load: {findings:#?}"),
    }
}

/// A caller's filter on `contacts:contact` (or `model`) as the manager.
fn filter(
    reg: &Registry,
    roles: &[&str],
    model: &str,
    f: &Json,
) -> Result<String, Vec<(&'static str, String)>> {
    scoped(reg, roles, model, Operation::Read, Some(f))
}

/// The full errors of a caller's filter on `contacts:contact`.
fn refusals(reg: &Registry, f: &Json) -> Vec<CompileError> {
    let ctx = common::ctx();
    let set = reg.role_set(MANAGER.iter().copied());
    Compiler::new(reg, &ctx)
        .scope_json(
            handle(reg, "contacts:contact"),
            &set,
            Operation::Read,
            Some(f),
        )
        .err()
        .unwrap_or_default()
}

#[test]
fn null_tests_pass_on_every_sensitive_field() {
    let reg = registry();
    for name in ["email", "birthday", "notes"] {
        for f in [
            json!([name, "=", null]),
            json!([name, "!=", null]),
            json!({"not": [name, "=", null]}),
        ] {
            let compiled = filter(&reg, MANAGER, "contacts:contact", &f);
            assert!(compiled.is_ok(), "{f}: {compiled:?}");
        }
    }
}

#[test]
fn a_lookup_field_also_takes_equality_and_in() {
    let reg = registry();
    for f in [
        json!(["email", "=", "ada@example.org"]),
        json!(["email", "in", ["ada@example.org", "grace@example.org"]]),
        json!({"not": ["email", "=", "ada@example.org"]}),
    ] {
        let compiled = filter(&reg, MANAGER, "contacts:contact", &f);
        assert!(compiled.is_ok(), "{f}: {compiled:?}");
    }
    // Through a relation too: the leaf decides.
    let through = filter(
        &reg,
        SALES,
        "sales:order",
        &json!(["customer.email", "=", "ada@example.org"]),
    );
    assert!(through.is_ok(), "{through:?}");
}

#[test]
fn every_other_operator_is_refused_naming_the_field_and_operator_never_the_value() {
    let reg = registry();
    let canary = "canary-7d1f";
    let refused = [
        ("birthday", "<"),
        ("birthday", "<="),
        ("birthday", ">"),
        ("birthday", ">="),
        ("birthday", "="),
        ("birthday", "!="),
        ("notes", "contains"),
        ("notes", "icontains"),
        ("notes", "starts_with"),
        ("notes", "="),
        ("email", "!="),
        ("email", "contains"),
        ("email", "icontains"),
        ("email", "starts_with"),
        ("email", "<"),
        ("email", ">="),
    ];
    for (name, op) in refused {
        let f = json!([name, op, canary]);
        let errors = refusals(&reg, &f);
        assert_eq!(errors.len(), 1, "{f}: {errors:?}");
        let e = &errors[0];
        assert_eq!((e.code, e.pointer.as_str()), ("ZN-H687", "/0"), "{f}");
        assert!(e.message.contains(&format!("{name:?}")), "{}", e.message);
        assert!(e.message.contains(&format!("{op:?}")), "{}", e.message);
        let shown = format!("{e} {e:?}");
        assert!(!shown.contains(canary), "{shown}");
    }
    for (name, op) in [
        ("birthday", "in"),
        ("birthday", "not_in"),
        ("notes", "in"),
        ("email", "not_in"),
    ] {
        let f = json!([name, op, [canary]]);
        assert_eq!(
            filter(&reg, MANAGER, "contacts:contact", &f),
            Err(vec![("ZN-H687", "/0".to_owned())]),
            "{f}"
        );
    }
    // Inside a group, and at the end of a path through a relation.
    assert_eq!(
        filter(
            &reg,
            MANAGER,
            "contacts:contact",
            &json!({"and": [["name", "=", "x"], ["birthday", ">", "2024-01-01"]]})
        ),
        Err(vec![("ZN-H687", "/and/1/0".to_owned())])
    );
    assert_eq!(
        filter(
            &reg,
            SALES,
            "sales:order",
            &json!(["customer.birthday", "<", "2024-01-01"])
        ),
        Err(vec![("ZN-H687", "/0".to_owned())])
    );
}

#[test]
fn a_declared_filter_is_left_to_zn_check() {
    // `zn check` refuses it (`ZN-E262`); the compiler compiles a module's own filters as written.
    let reg = registry();
    let compiled = declared_result(
        &reg,
        "contacts:contact",
        &json!(["birthday", "<", "2024-01-01"]),
        "contacts",
    );
    assert!(compiled.is_ok(), "{compiled:?}");
}

#[test]
fn a_sort_on_a_sensitive_field_is_refused() {
    let reg = registry();
    let ctx = common::ctx();
    let set = reg.role_set(MANAGER.iter().copied());
    let mut c = Compiler::new(&reg, &ctx);
    let Ok(Access::Allow(scope)) = c.scope(
        handle(&reg, "contacts:contact"),
        &set,
        Operation::Read,
        None,
    ) else {
        panic!("the manager reads contacts");
    };
    let terms = |names: &[&str]| -> Vec<OrderTerm> {
        names
            .iter()
            .map(|n| OrderTerm {
                field: (*n).to_owned(),
                desc: false,
            })
            .collect()
    };
    for name in ["birthday", "email", "notes"] {
        let refused = c
            .order(&scope, &terms(&["name", name]))
            .err()
            .map(common::pairs);
        assert_eq!(
            refused,
            Some(vec![("ZN-H687", "/1/field".to_owned())]),
            "{name}"
        );
    }
    assert_eq!(
        c.order(&scope, &terms(&["name"]))
            .map(|o| show_order(&o))
            .map_err(common::pairs),
        Ok("t0.name ASC NULLS LAST, t0.id ASC NULLS LAST".to_owned())
    );
}

#[test]
fn grouping_or_measuring_a_sensitive_field_is_refused() {
    let reg = registry();
    let Some(contact) = reg.model("contacts:contact") else {
        panic!("fixtures");
    };
    for name in ["birthday", "email", "notes"] {
        let Some(f) = contact.field(name) else {
            panic!("no field {name}");
        };
        for verb in ["group by", "measure", "sort on"] {
            let Err(e) = sensitive_unusable(f, verb, "/group_by/0") else {
                panic!("{verb} {name} passed");
            };
            assert_eq!((e.code, e.pointer.as_str()), ("ZN-H687", "/group_by/0"));
            assert_eq!(
                e.message,
                format!("{name:?} is sensitive, so nothing may {verb} it")
            );
        }
    }
    for name in ["name", "credit_limit", "last_contacted"] {
        let Some(f) = contact.field(name) else {
            panic!("no field {name}");
        };
        assert!(
            sensitive_unusable(f, "group by", "/group_by/0").is_ok(),
            "{name}"
        );
    }
}

/// Through a reference too, where `!=` and `not_in` compile as `not` of `=` and `in`: the operator
/// refused and named is the one the caller wrote (#989).
#[test]
fn a_negation_through_a_reference_is_refused_as_it_was_written() {
    let reg = registry();
    let ctx = common::ctx();
    let set = reg.role_set(SALES.iter().copied());
    for (op, value) in [("!=", json!("x")), ("not_in", json!(["x"]))] {
        let f = json!(["customer.email", op, value]);
        let refused = Compiler::new(&reg, &ctx)
            .scope_json(handle(&reg, "sales:order"), &set, Operation::Read, Some(&f))
            .err()
            .unwrap_or_default();
        assert_eq!(refused.len(), 1, "{f}: {refused:?}");
        let e = &refused[0];
        assert_eq!((e.code, e.pointer.as_str()), ("ZN-H687", "/0"), "{f}");
        assert!(e.message.contains(&format!("{op:?}")), "{}", e.message);
    }
    for op in ["=", "!="] {
        let empty = filter(
            &reg,
            SALES,
            "sales:order",
            &json!(["customer.email", op, null]),
        );
        assert!(empty.is_ok(), "{op}: {empty:?}");
    }
}
