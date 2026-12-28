//! The plan of the spec examples (`base`, `contacts`, `sales`).

use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;

use super::*;

fn registry() -> Registry {
    let texts = [
        include_str!("../../../../spec/examples/base/dist/manifest.json"),
        include_str!("../../../../spec/examples/contacts/dist/manifest.json"),
        include_str!("../../../../spec/examples/sales/dist/manifest.json"),
    ];
    let manifests: Vec<Manifest> = texts
        .iter()
        .map(|t| serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

fn handle(reg: &Registry, id: &str) -> ModelRef {
    reg.model(id)
        .map_or_else(|| panic!("no {id}"), Model::handle)
}

fn group(fields: &[&str], depends: &[&str]) -> Group {
    Group {
        module: "m".into(),
        function: fields.join("_"),
        fields: fields.iter().map(|f| (*f).to_owned()).collect(),
        depends: depends.iter().map(|d| (*d).to_owned()).collect(),
    }
}

#[test]
fn computes_and_defaults_are_grouped_per_declaring_module_and_function() {
    let reg = registry();
    let plan = Plan::new(&reg);
    let order = handle(&reg, "sales:order");
    assert_eq!(
        plan.computes(order),
        [Group {
            module: "sales".into(),
            function: "sales$order$compute$total".into(),
            fields: vec!["total".into()],
            depends: vec!["lines.amount".into()],
        }]
    );
    assert_eq!(
        plan.defaults(order),
        [Group {
            module: "sales".into(),
            function: "sales$order$default$quoted_on".into(),
            fields: vec!["quoted_on".into()],
            depends: vec![],
        }]
    );
    let line = handle(&reg, "sales:order_line");
    assert_eq!(
        plan.computes(line)[0].function,
        "sales$order_line$compute$amount"
    );
    assert_eq!(plan.defaults(line), []);
    let company = handle(&reg, "base:company");
    assert!(plan.computes(company).is_empty() && plan.watches(company).is_empty());
}

#[test]
fn every_model_a_path_passes_through_is_watched() {
    let reg = registry();
    let plan = Plan::new(&reg);
    let watched = |id: &str| describe(&reg, &plan, handle(&reg, id));
    assert_eq!(
        watched("sales:order"),
        [
            "sales:order Compute(0) [] on lines",
            "sales:order Constraint(1) [] on customer,total",
        ]
    );
    assert_eq!(
        watched("sales:order_line"),
        [
            "sales:order Compute(0) [lines] on amount,order",
            "sales:order_line Compute(0) [] on price,quantity",
        ]
    );
    assert_eq!(
        watched("contacts:contact"),
        ["sales:order Constraint(1) [customer] on credit_limit"]
    );
    // A path ending in a relation is watched for deletes of what it reaches.
    let order = handle(&reg, "sales:order");
    let ends_in_ref = Plan::default().with_path(&reg, order, "salesperson");
    assert_eq!(
        describe(&reg, &ends_in_ref, handle(&reg, "base:user")),
        ["sales:order Constraint(0) [salesperson] on id"]
    );
}

#[test]
fn groups_run_after_the_groups_they_read() {
    let first = group(&["a"], &["b", "x"]);
    let second = group(&["b"], &["c"]);
    let third = group(&["c"], &["lines.c"]);
    assert_eq!(
        ordered(vec![first.clone(), second.clone(), third.clone()]),
        [third, second, first]
    );
    // A cycle keeps its declaration order rather than looping.
    let left = group(&["p"], &["q"]);
    let right = group(&["q"], &["p"]);
    assert_eq!(ordered(vec![left.clone(), right.clone()]), [left, right]);
}

// ── Formula computes ──

/// The formula fixture of zn-engine (the vector models), its record fields in `order` when given.
fn formula_registry(order: Option<&[&str]>) -> Registry {
    let mut json: serde_json::Value = serde_json::from_str(include_str!(
        "../../../zn-engine/tests/fixtures/formulas.json"
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    if let Some(order) = order {
        let fields = json["models"][0]["fields"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("fields"));
        fields.sort_by_key(|f| {
            order
                .iter()
                .position(|n| f["name"] == *n)
                .unwrap_or(usize::MAX)
        });
    }
    let manifest: Manifest = serde_json::from_value(json).unwrap_or_else(|e| panic!("{e}"));
    Registry::load(&[manifest], &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

fn names(plan: &Plan, model: ModelRef) -> Vec<&str> {
    plan.formulas(model)
        .iter()
        .map(|(n, _)| n.as_str())
        .collect()
}

#[test]
fn stored_formulas_are_compiled_once_with_the_plan() {
    let reg = registry();
    let plan = Plan::new(&reg);
    assert_eq!(plan.formula_errors(), []);
    let line = handle(&reg, "sales:order_line");
    let order = handle(&reg, "sales:order");
    assert_eq!(names(&plan, line), ["amount"]);
    assert_eq!(names(&plan, order), ["total"]);
    let expected = Compiler::for_formulas(&reg).formula(
        line,
        "amount",
        &Ident::new(ROOT_ALIAS).unwrap_or_else(|e| panic!("{e}")),
    );
    assert_eq!(Ok(plan.formulas(line)[0].1.clone()), expected);
    let contact = handle(&reg, "contacts:contact");
    assert_eq!(plan.formulas(contact), []);
}

#[test]
fn a_formula_comes_after_the_same_row_formulas_it_reads() {
    // Declared in reverse: `taxed` reads `amount`; `doubled` reads `half` (not stored, inlined),
    // which reads `amount`; `total`, `scaled`, `costs` and `since` read no formula of the row.
    let reversed = [
        "since", "costs", "scaled", "doubled", "half", "total", "taxed", "amount",
    ];
    let reg = formula_registry(Some(&reversed));
    let plan = Plan::new(&reg);
    assert_eq!(plan.formula_errors(), []);
    let record = handle(&reg, "calc:record");
    let order = names(&plan, record);
    let at = |n: &str| order.iter().position(|o| *o == n);
    assert_eq!(order.len(), 7, "{order:?}: half is not stored");
    assert!(at("amount") < at("taxed"), "{order:?}");
    assert!(at("amount") < at("doubled"), "{order:?}");
    assert_eq!(
        order[..2],
        ["since", "costs"],
        "the rest keeps declaration order"
    );
    // The later one reads the earlier as a column of the row, which the statement inlines.
    let amount = Expr::Col {
        col: zn_sql::query::Col {
            alias: Ident::new(ROOT_ALIAS).unwrap_or_else(|e| panic!("{e}")),
            column: reg
                .get(record)
                .and_then(|m| m.field("amount"))
                .and_then(|f| f.column())
                .cloned()
                .unwrap_or_else(|| panic!("amount column")),
        },
        stored: zn_sql::query::Stored::Fixed {
            precision: 16,
            scale: 2,
        },
    };
    let taxed = &plan.formulas(record)[at("taxed").unwrap_or_default()].1;
    let mut reads = Vec::new();
    root_columns(
        taxed,
        &Ident::new(ROOT_ALIAS).unwrap_or_else(|e| panic!("{e}")),
        &mut reads,
    );
    let Expr::Col { col, .. } = &amount else {
        panic!("a column");
    };
    assert_eq!(reads, std::slice::from_ref(&col.column));
}

#[test]
fn a_formula_cycle_keeps_declaration_order() {
    let reg = formula_registry(None);
    let record = handle(&reg, "calc:record");
    let model = reg.get(record).unwrap_or_else(|| panic!("record"));
    let root = Ident::new(ROOT_ALIAS).unwrap_or_else(|e| panic!("{e}"));
    let column = |n: &str| {
        Expr::col(zn_sql::query::Col {
            alias: root.clone(),
            column: model
                .field(n)
                .and_then(|f| f.column())
                .cloned()
                .unwrap_or_else(|| panic!("{n}")),
        })
    };
    let cycle = vec![
        ("amount".to_owned(), column("taxed")),
        ("taxed".to_owned(), column("amount")),
    ];
    let order: Vec<String> = formula_order(model, &root, cycle)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(order, ["amount", "taxed"]);
}

#[tokio::test]
async fn building_a_plan_with_formulas_sends_nothing() {
    let reg = formula_registry(None);
    let (plan, counts) = zn_sql::meter::measure(async { Plan::new(&reg) }).await;
    assert_eq!(plan.formulas(handle(&reg, "calc:record")).len(), 7);
    assert_eq!(counts, zn_sql::meter::Counts::default());
}

#[test]
fn the_stored_computes_are_listed_by_table() {
    let reg = registry();
    let plan = Plan::new(&reg);
    let id = |n: &str| Ident::new(n).unwrap_or_else(|e| panic!("{e:?}"));
    let stored = plan.stored_columns();
    assert_eq!(
        stored.get(&id("sales_order")),
        Some(&HashSet::from([id("total")]))
    );
    assert_eq!(
        stored.get(&id("sales_order_line")),
        Some(&HashSet::from([id("amount")]))
    );
    // Only tables with a stored compute.
    assert_eq!(stored.len(), 2, "{stored:?}");
    assert!(Plan::default().stored_columns().is_empty());
}

#[test]
fn a_money_currency_and_a_mix_owner_on_the_row_are_columns_it_reads() {
    use zn_sql::query::{Col, CurrencyTable, Mix, Money, Rows, Stored, Sum, TableRef};
    let id = |n: &str| Ident::new(n).unwrap_or_else(|e| panic!("{e:?}"));
    let col = |alias: &str, column: &str| Col {
        alias: id(alias),
        column: id(column),
    };
    let read = |alias: &str, column: &str| Expr::Col {
        col: col(alias, column),
        stored: Stored::Exact,
    };
    let root = id(ROOT_ALIAS);
    let money = |currency: Col, value: Expr| {
        Expr::Money(Box::new(Money {
            currency,
            table: CurrencyTable {
                table: id("currency"),
                decimals: id("decimals"),
            },
            value,
        }))
    };
    let sum = |owner: Option<Col>| {
        Expr::Sum(Box::new(Sum {
            rows: Rows::Children {
                from: TableRef {
                    table: id("line"),
                    alias: id("l"),
                },
                inverse: id("order"),
            },
            of: read("l", "amount"),
            mix: Some(Mix {
                term: id("currency"),
                owner,
            }),
        }))
    };
    let columns = |e: &Expr| {
        let mut out = Vec::new();
        root_columns(e, &root, &mut out);
        out
    };
    // The money's currency and the sum's owner currency are read on the row; the summed rows'
    // columns (`amount`, the term `currency`) are not.
    let e = money(
        col(ROOT_ALIAS, "currency"),
        Expr::Add(
            Box::new(sum(Some(col(ROOT_ALIAS, "bill_currency")))),
            Box::new(read(ROOT_ALIAS, "fee")),
        ),
    );
    assert_eq!(
        columns(&e),
        [id("currency"), id("bill_currency"), id("fee")]
    );
    // On another row, neither counts; a sum into a decimal has no owner.
    let other = money(col("o", "currency"), sum(Some(col("o", "currency"))));
    assert_eq!(columns(&other), Vec::<Ident>::new());
    assert_eq!(columns(&sum(None)), Vec::<Ident>::new());
}
