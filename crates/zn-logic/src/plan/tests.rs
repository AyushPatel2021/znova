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
            "sales:order Constraint(2) [] on customer,total",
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
        ["sales:order Constraint(2) [customer] on credit_limit"]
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
