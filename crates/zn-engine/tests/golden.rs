//! Golden `Cond` trees: what each filter compiles to on the fixture registry.

mod common;

use common::{compile, ctx, errors, registry};
use serde_json::json;
use zn_engine::check::code;
use zn_engine::compile::Compiler;
use zn_engine::registry::{Operation, Registry};

#[test]
fn leaves_per_kind() {
    let reg = registry();
    let cases = [
        (json!(["name", "=", "Ann"]), "t0.name = 'Ann'"),
        (json!(["name", "!=", "Ann"]), "t0.name != 'Ann'"),
        (json!(["email", "=", null]), "t0.email IS NULL"),
        (json!(["email", "!=", null]), "t0.email IS NOT NULL"),
        (
            json!(["name", "icontains", r"50%_off\"]),
            r"t0.name ILIKE '%50\%\_off\\%'",
        ),
        (json!(["name", "contains", "nn"]), "t0.name LIKE '%nn%'"),
        (json!(["name", "starts_with", "A_"]), r"t0.name LIKE 'A\_%'"),
        (json!(["name", "<", "B"]), "t0.name < 'B'"),
        (
            json!(["kind", "in", ["person", "company"]]),
            "t0.kind IN ['person', 'company']",
        ),
        (json!(["kind", "=", "person"]), "t0.kind = 'person'"),
        (json!(["is_company", "=", true]), "t0.is_company = true"),
        (
            json!(["owner", "not_in", [1, 2]]),
            "(t0.owner NOT IN [1, 2] OR t0.owner IS NULL)",
        ),
        (json!(["owner", ">", 3]), "t0.owner > 3"),
        (
            json!(["credit_limit", ">=", "100.50"]),
            "t0.credit_limit >= dec 100.50",
        ),
        (
            json!(["credit_limit", "<", 100]),
            "t0.credit_limit < dec 100",
        ),
        (
            json!(["credit_limit", "in", [1.5, "2"]]),
            "t0.credit_limit IN [dec 1.5, dec 2]",
        ),
        (
            json!(["birthday", "=", "1990-05-01"]),
            "t0.birthday = date 1990-05-01",
        ),
        (
            json!(["birthday", ">=", {"$date": "today-1m"}]),
            "t0.birthday >= date 2023-12-31",
        ),
        (
            json!(["birthday", "<", {"$date": "today+1y"}]),
            "t0.birthday < date 2025-01-31",
        ),
        (
            json!(["last_contacted", "<", {"$date": "today"}]),
            "t0.last_contacted < ts 2024-01-31T00:00:00+01:00",
        ),
        (
            json!(["last_contacted", ">=", "2024-01-01T10:00:00Z"]),
            "t0.last_contacted >= ts 2024-01-01T10:00:00Z",
        ),
        (
            json!(["last_contacted", ">=", "2024-01-01"]),
            "t0.last_contacted >= ts 2024-01-01T00:00:00+01:00",
        ),
        (json!(["owner", "=", {"$ctx": "user"}]), "t0.owner = 7"),
        (
            json!(["company", "=", {"$ctx": "company"}]),
            "t0.company = 3",
        ),
        (
            json!(["company", "in", {"$ctx": "companies"}]),
            "t0.company IN [3, 4]",
        ),
        (json!(["owner", "=", {"$ctx": "tenant"}]), "t0.owner = 1"),
        (json!(["data", "!=", null]), "t0.data IS NOT NULL"),
        (json!(["id", "in", [1, 2]]), "t0.id IN [1, 2]"),
        (
            json!(["created_at", ">=", "2024-01-01"]),
            "t0.created_at >= ts 2024-01-01T00:00:00+01:00",
        ),
        (
            json!(["created_by", "not_in", [1]]),
            "(t0.created_by NOT IN [1] OR t0.created_by IS NULL)",
        ),
        (json!(["version", ">", 1]), "t0.version > 1"),
    ];
    for (filter, want) in cases {
        assert_eq!(
            compile(&reg, "contacts:contact", &filter, "sales"),
            want,
            "{filter}"
        );
    }
}

#[test]
fn groups() {
    let reg = registry();
    let cases = [
        (json!({"and": []}), "TRUE"),
        (json!({"or": []}), "FALSE"),
        (json!({"and": [["owner", "=", 1]]}), "t0.owner = 1"),
        (
            json!({"not": ["is_company", "=", true]}),
            "NOT t0.is_company = true",
        ),
        (
            json!({"or": [["owner", "=", 1], {"and": [["kind", "=", "company"], ["email", "=", null]]}]}),
            "(t0.owner = 1 OR (t0.kind = 'company' AND t0.email IS NULL))",
        ),
    ];
    for (filter, want) in cases {
        assert_eq!(
            compile(&reg, "contacts:contact", &filter, "sales"),
            want,
            "{filter}"
        );
    }
}

#[test]
fn paths_through_relations() {
    let reg = registry();
    let contact = [
        (
            json!(["employer.name", "=", "Acme"]),
            "EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE t1.name = 'Acme')",
        ),
        (json!(["employer.id", "=", 5]), "t0.employer = 5"),
        (json!(["employer", "in", [5, 6]]), "t0.employer IN [5, 6]"),
        (json!(["employer", "=", null]), "t0.employer IS NULL"),
        (
            json!(["employer.employer.name", "=", "X"]),
            "EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE EXISTS(contacts_contact t2 ON t2.id = t1.employer WHERE t2.name = 'X'))",
        ),
        (
            json!(["tags.name", "=", "vip"]),
            "EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE EXISTS(contacts_tag t2 ON t2.id = t1.target WHERE t2.name = 'vip'))",
        ),
        (
            json!(["tags", "in", [1, 2]]),
            "EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE t1.target IN [1, 2])",
        ),
        (
            json!(["tags", "=", 4]),
            "EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE t1.target = 4)",
        ),
        (
            json!(["tags", "=", null]),
            "NOT EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE TRUE)",
        ),
        (
            json!(["tags", "!=", null]),
            "EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE TRUE)",
        ),
        (
            json!(["tags", "!=", 3]),
            "NOT EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE t1.target = 3)",
        ),
        (
            json!(["tags", "not_in", [3]]),
            "NOT EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE t1.target IN [3])",
        ),
        (
            json!(["tags.id", "in", [1]]),
            "EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE t1.target IN [1])",
        ),
        (
            json!(["employees.email", "icontains", "@acme"]),
            "EXISTS(contacts_contact t1 ON t1.employer = t0.id WHERE t1.email ILIKE '%@acme%')",
        ),
        (
            json!(["employees", "=", null]),
            "NOT EXISTS(contacts_contact t1 ON t1.employer = t0.id WHERE TRUE)",
        ),
        (
            json!(["employees", "in", [9]]),
            "EXISTS(contacts_contact t1 ON t1.employer = t0.id WHERE t1.id IN [9])",
        ),
        (
            json!(["orders.state", "=", "done"]),
            "EXISTS(sales_order t1 ON t1.customer = t0.id WHERE t1.state = 'done')",
        ),
    ];
    for (filter, want) in contact {
        let got = compile(&reg, "contacts:contact", &filter, "sales");
        assert_eq!(got, want, "{filter}");
    }
    let order = [
        (
            json!(["lines.product", "=", "x"]),
            "EXISTS(sales_order_line t1 ON t1.order = t0.id WHERE t1.product = 'x')",
        ),
        (
            json!(["customer.tags.name", "=", "vip"]),
            "EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE EXISTS(contacts_contact__tags t2 ON t2.source = t1.id WHERE EXISTS(contacts_tag t3 ON t3.id = t2.target WHERE t3.name = 'vip')))",
        ),
        (json!(["state", "in", ["draft"]]), "t0.state IN ['draft']"),
    ];
    for (filter, want) in order {
        assert_eq!(
            compile(&reg, "sales:order", &filter, "sales"),
            want,
            "{filter}"
        );
    }
    assert_eq!(
        compile(
            &reg,
            "sales:order",
            &json!(["invoices.amount", ">", 10]),
            "sales_invoicing"
        ),
        "EXISTS(sales_order__invoices t1 ON t1.source = t0.id WHERE EXISTS(invoicing_invoice t2 ON t2.id = t1.target WHERE t2.amount > dec 10))"
    );
}

#[test]
fn negation_lists_and_days() {
    let reg = registry();
    let cases = [
        // `not` stays a `Not`; the renderer makes it two-valued (`IS NOT TRUE`), so a contact without
        // an email matches `not (email = 'x')`.
        (json!({"not": ["email", "=", "x"]}), "NOT t0.email = 'x'"),
        (json!(["owner", "in", []]), "FALSE"),
        (json!(["owner", "not_in", []]), "TRUE"),
        (
            json!(["company", "not_in", [1]]),
            "(t0.company NOT IN [1] OR t0.company IS NULL)",
        ),
        (
            json!(["last_contacted", "=", "2024-01-10"]),
            "(t0.last_contacted >= ts 2024-01-10T00:00:00+01:00 AND t0.last_contacted < ts 2024-01-11T00:00:00+01:00)",
        ),
        (
            json!(["last_contacted", "!=", {"$date": "today"}]),
            "NOT (t0.last_contacted >= ts 2024-01-31T00:00:00+01:00 AND t0.last_contacted < ts 2024-02-01T00:00:00+01:00)",
        ),
        (
            json!(["last_contacted", "<=", "2024-01-10"]),
            "t0.last_contacted < ts 2024-01-11T00:00:00+01:00",
        ),
        (
            json!(["last_contacted", ">", "2024-01-10"]),
            "t0.last_contacted >= ts 2024-01-11T00:00:00+01:00",
        ),
        (
            json!(["last_contacted", "in", ["2024-01-10", "2024-01-12"]]),
            "((t0.last_contacted >= ts 2024-01-10T00:00:00+01:00 AND t0.last_contacted < ts 2024-01-11T00:00:00+01:00) OR (t0.last_contacted >= ts 2024-01-12T00:00:00+01:00 AND t0.last_contacted < ts 2024-01-13T00:00:00+01:00))",
        ),
        (
            json!(["last_contacted", "=", "2024-01-10T08:00:00Z"]),
            "t0.last_contacted = ts 2024-01-10T08:00:00Z",
        ),
    ];
    for (filter, want) in cases {
        assert_eq!(
            compile(&reg, "contacts:contact", &filter, "contacts"),
            want,
            "{filter}"
        );
    }
    for bad in [
        json!(["birthday", "=", "2024-02-30"]),
        json!(["last_contacted", "<", "2024-01-10T25:00:00Z"]),
    ] {
        assert_eq!(
            errors(&reg, "contacts:contact", &bad, "contacts"),
            [(code::VALUE_TYPE, "/2".to_owned())],
            "{bad}"
        );
    }
}

#[test]
fn declared_filters_see_only_their_dependencies() {
    let reg = registry();
    let hidden = json!(["sale_warning", "=", "x"]);
    assert_eq!(
        errors(&reg, "contacts:contact", &hidden, "contacts"),
        [(code::FIELD_NOT_VISIBLE, "/0".to_owned())]
    );
    assert_eq!(
        compile(&reg, "contacts:contact", &hidden, "sales"),
        "t0.sale_warning = 'x'"
    );
    let through = json!(["invoices.amount", ">", 1]);
    assert_eq!(
        errors(&reg, "sales:order", &through, "sales"),
        [(code::FIELD_NOT_VISIBLE, "/0".to_owned())]
    );
}

#[test]
fn foreign_handles() {
    let reg = registry();
    let ctx = ctx();
    let handle = reg.model("sales:order_line").expect("model").handle();
    let empty = Registry::default();
    let err = Compiler::new(&empty, &ctx)
        .filter(handle, &zn_engine::filter::Filter::And(vec![]), "sales")
        .expect_err("foreign");
    assert_eq!(err[0].code, code::INTERNAL);
    let set = reg.role_set(["sales:user"]);
    let err = Compiler::new(&empty, &ctx)
        .access(handle, &set, Operation::Read)
        .expect_err("foreign");
    assert_eq!(err[0].code, code::INTERNAL);
    let shown = err[0].to_string();
    assert!(shown.starts_with("ZN-F299 at /: "), "{shown}");
}
