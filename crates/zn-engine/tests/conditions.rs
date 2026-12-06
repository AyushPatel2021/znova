//! The SDK and the engine agree on every condition method: `fixtures/conditions.json` is the filter AST
//! the SDK records for each method and combinator (`packages/sdk/test/recording.test.ts` asserts the
//! file is exactly its table), and each one compiles here on the fixture `sales:order`, declared by
//! `sales`, to the condition below (user 7, companies 3 and 4, today 2024-01-31).

mod common;

use common::{compile, json, registry};

const CONDITIONS: &str = include_str!("fixtures/conditions.json");

/// Each SDK case and what the engine compiles it to.
const COMPILED: [(&str, &str); 20] = [
    ("is", "t0.state = 'draft'"),
    ("isNot", "t0.state != 'done'"),
    ("in", "t0.state IN ['draft', 'confirmed']"),
    ("notIn", "(t0.state NOT IN ['done'] OR t0.state IS NULL)"),
    ("gt", "t0.total > dec 100"),
    ("gte", "t0.total >= dec 5"),
    ("lt", "t0.ordered_on < date 2024-01-31"),
    ("lte", "t0.ordered_on <= date 2024-01-01"),
    ("contains", "t0.number LIKE '%Q%'"),
    ("icontains", "t0.number ILIKE '%q%'"),
    ("startsWith", "t0.number LIKE 'SO%'"),
    ("isSet", "t0.ordered_on IS NOT NULL"),
    ("isEmpty", "t0.ordered_on IS NULL"),
    (
        "ref is me.user",
        "EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE t1.owner = 7)",
    ),
    (
        "ref in me.companies",
        "EXISTS(contacts_contact t1 ON t1.id = t0.customer WHERE t1.company IN [3, 4])",
    ),
    (
        "any",
        "EXISTS(sales_order_line t1 ON t1.order = t0.id WHERE t1.product = 'service')",
    ),
    (
        "any with or",
        "(EXISTS(sales_order_line t1 ON t1.order = t0.id WHERE t1.product = 'a') \
         OR EXISTS(sales_order_line t2 ON t2.order = t0.id WHERE t2.quantity > dec 2))",
    ),
    ("and", "(t0.state = 'draft' AND t0.total > dec 0)"),
    ("or", "(t0.state = 'draft' OR t0.state = 'confirmed')"),
    ("not", "NOT t0.state = 'done'"),
];

#[test]
fn every_condition_the_sdk_records_compiles_to_what_it_means() {
    let reg = registry();
    let cases = json(CONDITIONS);
    let compiled: Vec<(String, String)> = cases
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|c| {
            let name = c["name"].as_str().unwrap_or_default().to_owned();
            let cond = compile(&reg, "sales:order", &c["filter"], "sales");
            (name, cond)
        })
        .collect();
    let expected: Vec<(String, String)> = COMPILED
        .iter()
        .map(|(n, c)| ((*n).to_owned(), (*c).to_owned()))
        .collect();
    assert_eq!(compiled, expected);
}
