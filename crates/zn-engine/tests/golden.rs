//! Golden `Cond` trees: what each filter compiles to on the fixture registry.

mod common;

use common::{compile, ctx, errors, registry};
use serde_json::{Value as Json, json};
use zn_engine::check::code;
use zn_engine::compile::Compiler;
use zn_engine::filter::Filter;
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
            "t0.last_contacted < local 2024-01-31 Europe/Brussels",
        ),
        (
            json!(["last_contacted", ">=", "2024-01-01T10:00:00Z"]),
            "t0.last_contacted >= ts 2024-01-01T10:00:00Z",
        ),
        (
            json!(["last_contacted", ">=", "2024-01-01"]),
            "t0.last_contacted >= local 2024-01-01 Europe/Brussels",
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
            "t0.created_at >= local 2024-01-01 Europe/Brussels",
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
            "(t0.last_contacted >= local 2024-01-10 Europe/Brussels AND t0.last_contacted < local 2024-01-11 Europe/Brussels)",
        ),
        (
            json!(["last_contacted", "!=", {"$date": "today"}]),
            "NOT (t0.last_contacted >= local 2024-01-31 Europe/Brussels AND t0.last_contacted < local 2024-02-01 Europe/Brussels)",
        ),
        (
            json!(["last_contacted", "<=", "2024-01-10"]),
            "t0.last_contacted < local 2024-01-11 Europe/Brussels",
        ),
        (
            json!(["last_contacted", ">", "2024-01-10"]),
            "t0.last_contacted >= local 2024-01-11 Europe/Brussels",
        ),
        (
            json!(["last_contacted", "in", ["2024-01-10", "2024-01-12"]]),
            "((t0.last_contacted >= local 2024-01-10 Europe/Brussels AND t0.last_contacted < local 2024-01-11 Europe/Brussels) OR (t0.last_contacted >= local 2024-01-12 Europe/Brussels AND t0.last_contacted < local 2024-01-13 Europe/Brussels))",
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

// ── a date's midnight in its own offset (#810) ──

#[test]
fn a_day_for_a_datetime_is_local_midnights_in_the_callers_zone() {
    let reg = registry();
    let cases = [
        // A summer day for a user whose offset today (31 January) is +01:00: the same zone, never
        // today's offset, so Postgres resolves it at +02:00.
        (
            json!(["last_contacted", "=", "2024-07-01"]),
            "(t0.last_contacted >= local 2024-07-01 Europe/Brussels AND t0.last_contacted < local 2024-07-02 Europe/Brussels)",
        ),
        (
            json!(["last_contacted", "<", "2024-07-01"]),
            "t0.last_contacted < local 2024-07-01 Europe/Brussels",
        ),
        (
            json!(["last_contacted", ">=", "2024-07-01"]),
            "t0.last_contacted >= local 2024-07-01 Europe/Brussels",
        ),
        // Days and instants in one list: a day is its range, an instant itself.
        (
            json!([
                "last_contacted",
                "in",
                ["2024-07-01", "2024-01-10T08:00:00Z"]
            ]),
            "((t0.last_contacted >= local 2024-07-01 Europe/Brussels AND t0.last_contacted < local 2024-07-02 Europe/Brussels) OR t0.last_contacted = ts 2024-01-10T08:00:00Z)",
        ),
        (
            json!(["last_contacted", "not_in", ["2024-01-10T08:00:00Z", {"$date": "today"}]]),
            "NOT (t0.last_contacted = ts 2024-01-10T08:00:00Z OR (t0.last_contacted >= local 2024-01-31 Europe/Brussels AND t0.last_contacted < local 2024-02-01 Europe/Brussels))",
        ),
        // Instants alone keep the plain list.
        (
            json!(["last_contacted", "in", ["2024-01-10T08:00:00Z"]]),
            "t0.last_contacted IN [ts 2024-01-10T08:00:00Z]",
        ),
    ];
    for (filter, want) in cases {
        assert_eq!(
            compile(&reg, "contacts:contact", &filter, "contacts"),
            want,
            "{filter}"
        );
    }
}

#[test]
fn a_day_beside_a_refused_value_adds_no_finding_of_its_own() {
    let reg = registry();
    // The day reaches `scalar` only beside a value it refuses: that value alone is reported.
    for (bad, at) in [
        (json!(["last_contacted", "in", ["2024-07-01", 5]]), "/2/1"),
        (
            json!(["last_contacted", "in", [{"$date": "today"}, "2024-07-01T25:00:00Z"]]),
            "/2/1",
        ),
    ] {
        assert_eq!(
            errors(&reg, "contacts:contact", &bad, "contacts"),
            [(code::VALUE_TYPE, at.to_owned())],
            "{bad}"
        );
    }
    let null = json!(["last_contacted", "in", ["2024-07-01", null]]);
    assert_eq!(
        errors(&reg, "contacts:contact", &null, "contacts"),
        [(code::NULL_IN_LIST, "/2/1".to_owned())]
    );
    let expr = json!(["last_contacted", "in", ["2024-07-01", {"$date": "today+x"}]]);
    assert_eq!(
        errors(&reg, "contacts:contact", &expr, "contacts"),
        [(code::DATE_EXPR, "/2/1".to_owned())]
    );
}

#[test]
fn a_role_runs_days_are_in_utc() {
    let reg = registry();
    let ctx = common::role_ctx();
    let filter = Filter::from_json(&json!(["last_contacted", "=", "2024-07-01"]))
        .unwrap_or_else(|e| panic!("{e}"));
    let cond = Compiler::new(&reg, &ctx)
        .filter(
            common::handle(&reg, "contacts:contact"),
            &filter,
            "contacts",
        )
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        common::show(&cond),
        "(t0.last_contacted >= local 2024-07-01 UTC AND t0.last_contacted < local 2024-07-02 UTC)"
    );
}

/// A delete job term (#833) prints every column of the row it reads, so a golden hides none of it.
#[test]
fn a_delete_job_term_shows_every_column_it_reads() {
    use zn_sql::Ident;
    use zn_sql::query::{CascadeTerm, Col, Cond, Jobs, Without};
    let id = |n: &str| Ident::new(n).unwrap_or_else(|e| panic!("{e:?}"));
    let col = |c: &str| Col {
        alias: id("t0"),
        column: id(c),
    };
    let term = Cond::Cascade(Box::new(CascadeTerm::Without(Without {
        jobs: Jobs::Hiding,
        row: Some((id("contacts_contact"), col("id"))),
        refs: vec![(col("parent"), id("contacts_contact"))],
    })));
    assert_eq!(common::show(&term), "CASCADE(t0.id, t0.parent)");
}

// ── an empty reference on the path, and the id of a related record | #989 ──

/// What `filter` on the contact compiles to, each beside the text it must have.
fn on_contact(cases: &[(Json, &str)]) {
    let reg = registry();
    for (filter, want) in cases {
        let got = compile(&reg, "contacts:contact", filter, "sales");
        assert_eq!(got, *want, "{filter}");
    }
}

#[test]
fn through_references_an_operator_that_keeps_empty_values_is_not_of_its_opposite() {
    on_contact(&[
        (
            json!(["employer.name", "!=", "Acme"]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE t1.name = 'Acme')",
        ),
        (
            json!(["employer.owner", "not_in", [1, 2]]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE t1.owner IN [1, 2])",
        ),
        // True: the renderer folds it.
        (
            json!(["employer.owner", "not_in", []]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE FALSE)",
        ),
        (
            json!(["employer.name", "=", null]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE t1.name IS NOT NULL)",
        ),
        (
            json!(["employer.name", "!=", null]),
            "EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE t1.name IS NOT NULL)",
        ),
        (
            json!(["employer.last_contacted", "!=", "2024-01-10"]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE (t1.last_contacted >= local 2024-01-10 Europe/Brussels AND t1.last_contacted < local 2024-01-11 Europe/Brussels))",
        ),
        // Once, at the first reference: deeper hops stay positive.
        (
            json!(["employer.employer.name", "!=", "X"]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE EXISTS(contacts_contact t2 ON t2.id = t1.employer WHERE t2.name = 'X'))",
        ),
        (
            json!(["employer.employer", "!=", 5]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE t1.employer = 5)",
        ),
        (
            json!(["employer.employer.id", "=", null]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE t1.employer IS NOT NULL)",
        ),
        // The reference's own column is no hop.
        (json!(["employer", "!=", 5]), "t0.employer != 5"),
        (json!(["employer.id", "!=", 5]), "t0.employer != 5"),
        (json!(["employer.id", "=", null]), "t0.employer IS NULL"),
        (
            json!({"not": ["employer.name", "!=", "Acme"]}),
            "NOT NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE t1.name = 'Acme')",
        ),
    ]);
}

#[test]
fn a_reference_before_a_relation_flips_only_when_the_relation_ends_the_path() {
    on_contact(&[
        (
            json!(["employer.tags", "!=", 5]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE EXISTS(contacts_contact__tags t2 ON t2.source = t1.id WHERE t2.target = 5))",
        ),
        (
            json!(["employer.tags", "not_in", [5]]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE EXISTS(contacts_contact__tags t2 ON t2.source = t1.id WHERE t2.target IN [5]))",
        ),
        (
            json!(["employer.tags", "=", null]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE EXISTS(contacts_contact__tags t2 ON t2.source = t1.id WHERE TRUE))",
        ),
        (
            json!(["employer.employees", "=", null]),
            "NOT EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE EXISTS(contacts_contact t2 ON t2.employer = t1.id WHERE TRUE))",
        ),
        // Some related record: an empty reference has none.
        (
            json!(["employer.tags.name", "!=", "x"]),
            "EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE EXISTS(contacts_contact__tags t2 ON t2.source = t1.id WHERE EXISTS(contacts_tag t3 ON t3.id = t2.target WHERE t3.name != 'x')))",
        ),
        (
            json!(["employer.tags.id", "!=", 5]),
            "EXISTS(contacts_contact t1 ON t1.id = t0.employer WHERE EXISTS(contacts_contact__tags t2 ON t2.source = t1.id WHERE t2.target != 5))",
        ),
        // Inside the related record.
        (
            json!(["orders.customer.name", "!=", "X"]),
            "EXISTS(sales_order t1 ON t1.customer = t0.id WHERE NOT EXISTS(contacts_contact t2 ON t2.id = t1.customer WHERE t2.name = 'X'))",
        ),
    ]);
}

#[test]
fn the_id_of_a_related_record_is_compared_as_written() {
    on_contact(&[
        (
            json!(["tags.id", "!=", 5]),
            "EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE t1.target != 5)",
        ),
        (
            json!(["tags.id", "not_in", [5]]),
            "EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE (t1.target NOT IN [5] OR t1.target IS NULL))",
        ),
        (json!(["tags.id", "=", null]), "FALSE"),
        (
            json!(["tags.id", "!=", null]),
            "EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE TRUE)",
        ),
        (
            json!(["employees.id", "!=", 5]),
            "EXISTS(contacts_contact t1 ON t1.employer = t0.id WHERE t1.id != 5)",
        ),
        (
            json!(["employees.id", "not_in", [5]]),
            "EXISTS(contacts_contact t1 ON t1.employer = t0.id WHERE (t1.id NOT IN [5] OR t1.id IS NULL))",
        ),
        (json!(["employees.id", "=", null]), "FALSE"),
        // The bare relation is the whole set.
        (
            json!(["employees", "!=", 5]),
            "NOT EXISTS(contacts_contact t1 ON t1.employer = t0.id WHERE t1.id = 5)",
        ),
    ]);
}

/// The operator a message names is the one the author wrote, never the opposite it compiles with.
#[test]
fn a_refused_operator_is_named_as_it_was_written() {
    let reg = registry();
    let ctx = ctx();
    let filter = Filter::from_json(&json!(["employer.is_company", "not_in", [true]]))
        .unwrap_or_else(|e| panic!("{e}"));
    let refused = Compiler::new(&reg, &ctx)
        .filter(common::handle(&reg, "contacts:contact"), &filter, "sales")
        .err()
        .unwrap_or_default();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].code, code::OPERATOR);
    assert!(
        refused[0].message.contains("\"not_in\""),
        "{}",
        refused[0].message
    );
}

/// A filter whose match refuses follows the same meaning: an order with no customer is locked by a
/// condition that is not met through the customer.
#[test]
fn a_denying_filter_locks_a_record_with_an_empty_reference() {
    let reg = registry();
    let ctx = ctx();
    let filter = Filter::from_json(&json!(["customer.is_company", "!=", true]))
        .unwrap_or_else(|e| panic!("{e}"));
    let locked = Compiler::new(&reg, &ctx)
        .denying_filter(common::handle(&reg, "sales:order"), &filter, "sales")
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        common::show(&locked),
        "NOT EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE t1.is_company = true)"
    );
}

/// The decimal text of a whole number binds the number (#990); any other text is refused.
#[test]
fn a_whole_number_may_be_written_as_its_decimal_text() {
    on_contact(&[
        (json!(["owner", "=", "7"]), "t0.owner = 7"),
        (
            json!(["owner", ">", "-9223372036854775808"]),
            "t0.owner > -9223372036854775808",
        ),
        (
            json!(["owner", "in", ["9007199254740993", 2]]),
            "t0.owner IN [9007199254740993, 2]",
        ),
        (json!(["employer", "=", "5"]), "t0.employer = 5"),
        (json!(["id", "!=", "0"]), "t0.id != 0"),
        (
            json!(["tags", "in", ["4"]]),
            "EXISTS(contacts_contact__tags t1 ON t1.source = t0.id WHERE t1.target IN [4])",
        ),
    ]);
    let reg = registry();
    for bad in [
        "01",
        "+1",
        " 1",
        "1.0",
        "1e3",
        "-0",
        "",
        "9223372036854775808",
    ] {
        for (filter, at) in [
            (json!(["owner", "=", bad]), "/2"),
            (json!(["employer", "=", bad]), "/2"),
            (json!(["owner", "not_in", ["1", bad]]), "/2/1"),
        ] {
            assert_eq!(
                errors(&reg, "contacts:contact", &filter, "sales"),
                [(code::VALUE_TYPE, at.to_owned())],
                "{filter}"
            );
        }
    }
}
