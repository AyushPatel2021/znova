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
        Some(&HashMap::from([(
            id("total"),
            (handle(&reg, "sales:order"), 0)
        )]))
    );
    assert_eq!(
        stored.get(&id("sales_order_line")),
        Some(&HashMap::from([(
            id("amount"),
            (handle(&reg, "sales:order_line"), 0)
        )]))
    );
    // Only tables with a stored compute.
    assert_eq!(stored.len(), 2, "{stored:?}");
    assert!(Plan::default().stored_columns().is_empty());
}

#[test]
fn every_stored_column_names_the_group_writing_it() {
    for (what, reg) in every_registry() {
        let plan = Plan::new(&reg);
        let mut listed = 0;
        for model in reg.models() {
            for f in model.fields() {
                let (Some(c), Some(column)) = (f.compute.as_ref().filter(|c| c.store), f.column())
                else {
                    continue;
                };
                listed += 1;
                let &(m, g) = plan
                    .stored_columns()
                    .get(&model.table)
                    .and_then(|columns| columns.get(column))
                    .unwrap_or_else(|| panic!("{what}: {}.{} is not listed", model.id, f.name));
                assert_eq!(m, model.handle(), "{what}");
                let group = &plan.computes(m)[g];
                assert!(group.fields.contains(&f.name), "{what}: {}", f.name);
                assert_eq!(group.function, c.function, "{what}");
            }
        }
        let held: usize = plan.stored_columns().values().map(HashMap::len).sum();
        assert_eq!(held, listed, "{what}: nothing else is listed");
    }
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

// ── Who watches a group | #929 ──

#[path = "../../benches/common/scale.rs"]
mod scale;

/// An answer of [`Plan::upstream`] in a comparable form: the groups reached, whether the start
/// feeds itself, and each watch as its model and its index in that model's watches, sorted.
type Reach = (BTreeSet<(ModelRef, usize)>, bool, Vec<(ModelRef, usize)>);

fn comparable(plan: &Plan, up: &Upstream<'_>) -> Reach {
    let mut watches: Vec<(ModelRef, usize)> = up
        .watches
        .iter()
        .map(|(at, w)| {
            let k = plan
                .watches(*at)
                .iter()
                .position(|x| std::ptr::eq(x, *w))
                .unwrap_or_else(|| panic!("a watch of the plan"));
            (*at, k)
        })
        .collect();
    watches.sort_unstable();
    (up.reached.clone(), up.feeds_itself, watches)
}

/// The walk of `Effects::may_recompute` before the reverse index, verbatim: each group reached
/// scans every watch of the registry. The reference [`Plan::upstream`] must answer exactly like.
fn scan_upstream<'p>(
    registry: &Registry,
    plan: &'p Plan,
    model: ModelRef,
    group: usize,
) -> Upstream<'p> {
    let start = (model, group);
    let mut reached = BTreeSet::from([start]);
    let mut feeds_itself = false;
    let mut todo = vec![start];
    let mut watches: Vec<(ModelRef, &Watch)> = Vec::new();
    while let Some((owner, g)) = todo.pop() {
        for watched in registry.models() {
            let at = watched.handle();
            for watch in plan.watches(at) {
                if watch.owner != owner || watch.target != Target::Compute(g) {
                    continue;
                }
                watches.push((at, watch));
                for (i, up) in plan.computes(at).iter().enumerate() {
                    if !up.fields.iter().any(|f| watch.triggers.contains(f)) {
                        continue;
                    }
                    if (at, i) == start {
                        feeds_itself = true;
                    } else if reached.insert((at, i)) {
                        todo.push((at, i));
                    }
                }
            }
        }
    }
    Upstream {
        reached,
        feeds_itself,
        watches,
    }
}

fn load(texts: &[&str]) -> Registry {
    let manifests: Vec<Manifest> = texts
        .iter()
        .map(|t| serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

fn chain_field(name: &str, kind: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "name": name, "stable_id": 0, "label": name, "help": "A field",
        "type": kind, "pii": false })
}

fn chain_compute(
    model: &str,
    name: &str,
    kind: &serde_json::Value,
    depends: &[&str],
) -> serde_json::Value {
    let mut f = chain_field(name, kind);
    f["readonly"] = true.into();
    f["compute"] = serde_json::json!({
        "function": format!("chain${model}$compute${name}"), "depends": depends, "store": true,
    });
    f
}

fn chain_model(id: &str, stable_id: usize, fields: Vec<serde_json::Value>) -> serde_json::Value {
    let fields: Vec<serde_json::Value> = fields
        .into_iter()
        .enumerate()
        .map(|(i, mut f)| {
            f["stable_id"] = (i + 1).into();
            f
        })
        .collect();
    serde_json::json!({ "id": id, "stable_id": stable_id, "label": id, "help": "A model",
        "fields": fields })
}

fn chain_ref(target: &str, cascade: bool) -> serde_json::Value {
    let mut kind = serde_json::json!({ "kind": "ref", "target": target });
    if cascade {
        kind["on_delete"] = "cascade".into();
    }
    kind
}

fn chain_children(target: &str, inverse: &str) -> serde_json::Value {
    serde_json::json!({ "kind": "children", "target": target, "inverse": inverse })
}

/// A synthetic chain: an account's `balance` over its orders' `total`, over the lines' `amount`
/// (three levels); a line's `seen` over `order.lines.echo`, where `echo` reads `order.terms`; a
/// logic constraint on the order; and a node whose `total` reads its children's `total`.
fn chain_registry() -> Registry {
    let number = serde_json::json!({ "kind": "decimal", "precision": 12, "scale": 2 });
    let text = serde_json::json!({ "kind": "string" });
    let mut order = chain_model(
        "chain:order",
        2,
        vec![
            chain_field("customer", &chain_ref("chain:account", false)),
            chain_field("terms", &text),
            chain_field("lines", &chain_children("chain:line", "order")),
            chain_compute("order", "total", &number, &["lines.amount"]),
        ],
    );
    order["constraints"] = serde_json::json!([{
        "kind": "logic", "name": "within_limit", "function": "chain$order$check$within_limit",
        "depends": ["total", "customer.limit"], "message": "The total stays within the limit",
    }]);
    let models = vec![
        chain_model(
            "chain:account",
            1,
            vec![
                chain_field("limit", &number),
                chain_field("orders", &chain_children("chain:order", "customer")),
                chain_compute("account", "balance", &number, &["orders.total"]),
            ],
        ),
        order,
        chain_model(
            "chain:line",
            3,
            vec![
                chain_field("order", &chain_ref("chain:order", true)),
                chain_field("quantity", &number),
                chain_field("price", &number),
                chain_field("description", &text),
                chain_compute("line", "amount", &number, &["quantity", "price"]),
                chain_compute("line", "echo", &text, &["order.terms", "description"]),
                chain_compute("line", "seen", &text, &["order.terms", "order.lines.echo"]),
            ],
        ),
        chain_model(
            "chain:node",
            4,
            vec![
                chain_field("f0", &number),
                chain_field("parent", &chain_ref("chain:node", false)),
                chain_field("kids", &chain_children("chain:node", "parent")),
                chain_compute("node", "total", &number, &["kids.total", "f0"]),
            ],
        ),
    ];
    chain_module(
        &models,
        &[
            "chain$account$compute$balance",
            "chain$line$compute$amount",
            "chain$line$compute$echo",
            "chain$line$compute$seen",
            "chain$node$compute$total",
            "chain$order$check$within_limit",
            "chain$order$compute$total",
        ],
    )
}

/// The module `chain` of `models`, whose logic is `exports`: the caller names them in sorted order, as a
/// manifest lists them.
fn chain_module(models: &[serde_json::Value], exports: &[&str]) -> Registry {
    let manifest = serde_json::json!({
        "format": 1,
        "module": { "name": "chain", "version": "0.1.0", "framework": "^0.1", "label": "Chain",
            "summary": "Computes over computes" },
        "models": models,
        "logic": { "file": "dist/logic.js",
            "sha256": "5f2b8c0e6a1d4f3b9e7c2a8d0b6f4e1c3a5d7b9f2e4c6a8b0d1f3e5a7c9b2d4f",
            "exports": exports, "files": [{ "path": "logic/chain.ts", "line": 1 }] },
    });
    let manifest: Manifest = serde_json::from_value(manifest).unwrap_or_else(|e| panic!("{e}"));
    Registry::load(&[manifest], &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

/// Every registry the equality tests run over: the spec examples, the engine fixtures, the formula
/// fixture, the synthetic chain and a small scale registry. Not `modules/`: a crate's source never
/// compiles a module in (the upgrade gate's inputs), and the base module's one stored compute reads
/// only its own row and a reference, a shape the examples hold.
fn every_registry() -> Vec<(&'static str, Registry)> {
    vec![
        (
            "examples",
            load(&[
                include_str!("../../../../spec/examples/base/dist/manifest.json"),
                include_str!("../../../../spec/examples/contacts/dist/manifest.json"),
                include_str!("../../../../spec/examples/sales/dist/manifest.json"),
                include_str!("../../../../spec/examples/invoicing/dist/manifest.json"),
                include_str!("../../../../spec/examples/sales_invoicing/dist/manifest.json"),
            ]),
        ),
        (
            "engine fixtures",
            load(&[
                include_str!("../../../zn-engine/tests/fixtures/contacts.json"),
                include_str!("../../../zn-engine/tests/fixtures/sales.json"),
                include_str!("../../../zn-engine/tests/fixtures/invoicing.json"),
                include_str!("../../../zn-engine/tests/fixtures/sales_invoicing.json"),
            ]),
        ),
        ("formulas", formula_registry(None)),
        ("chain", chain_registry()),
        (
            "scale",
            scale::registry(20).unwrap_or_else(|e| panic!("{e}")),
        ),
    ]
}

#[test]
fn upstream_matches_the_scan_on_every_example_and_module() {
    let (mut groups, mut feeds_itself, mut deep) = (0, 0, 0);
    for (name, reg) in every_registry() {
        let plan = Plan::new(&reg);
        for model in reg.models() {
            let m = model.handle();
            for g in 0..plan.computes(m).len() {
                let up = plan.upstream(m, g);
                assert_eq!(
                    comparable(&plan, &up),
                    comparable(&plan, &scan_upstream(&reg, &plan, m, g)),
                    "{name}: {} group {g}",
                    model.id
                );
                groups += 1;
                feeds_itself += usize::from(up.feeds_itself);
                deep += usize::from(up.reached.len() >= 3);
            }
        }
    }
    // Not only trivial shapes: a group its own write reaches again, and chains of three levels.
    assert!(
        groups > 20 && feeds_itself > 0 && deep > 0,
        "{groups} {feeds_itself} {deep}"
    );
}

#[test]
fn every_watch_is_indexed_once_under_its_owner() {
    for (name, reg) in every_registry() {
        let plan = Plan::new(&reg);
        let mut indexed: HashMap<(ModelRef, usize), usize> = HashMap::new();
        for (&(owner, target), list) in &plan.watchers {
            for w in list {
                *indexed.entry((w.at, w.watch)).or_default() += 1;
                let watch = &plan.watches(w.at)[w.watch];
                assert_eq!((watch.owner, watch.target), (owner, target), "{name}");
                let feeders: Vec<usize> = plan
                    .computes(w.at)
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| g.fields.iter().any(|f| watch.triggers.contains(f)))
                    .map(|(i, _)| i)
                    .collect();
                assert_eq!(w.feeders, feeders, "{name}: {watch:?}");
            }
        }
        let every: usize = reg
            .models()
            .iter()
            .map(|m| plan.watches(m.handle()).len())
            .sum();
        assert_eq!(indexed.len(), every, "{name}: every watch is indexed");
        assert!(indexed.values().all(|&n| n == 1), "{name}: each once");
    }
}

#[test]
fn with_path_indexes_the_added_watch() {
    let reg = registry();
    let order = handle(&reg, "sales:order");
    let user = handle(&reg, "base:user");
    let plan = Plan::default().with_path(&reg, order, "salesperson");
    assert_eq!(
        plan.watchers(order, Target::Constraint(0))
            .iter()
            .map(|w| w.at)
            .collect::<Vec<_>>(),
        [user, order],
        "registry model order"
    );
    // Added to a built plan, a path merges into the watches the same owner just added: the watch
    // on the order itself gains the second path's trigger, and the index holds the merged watch.
    let more = Plan::new(&reg)
        .with_path(&reg, order, "salesperson")
        .with_path(&reg, order, "customer");
    let own: Vec<&Watch> = more
        .watches(order)
        .iter()
        .filter(|w| w.target == Target::Constraint(0) && w.hops.is_empty())
        .collect();
    assert_eq!(own.len(), 1, "{own:?}");
    assert_eq!(
        own[0].triggers,
        BTreeSet::from(["customer".to_owned(), "salesperson".to_owned()])
    );
    let contact = handle(&reg, "contacts:contact");
    assert_eq!(
        more.watchers(order, Target::Constraint(0))
            .iter()
            .map(|w| w.at)
            .collect::<Vec<_>>(),
        [user, contact, order],
        "registry model order"
    );
}

/// The tail search of the watch build is exact only owner by owner: a watch of an earlier owner
/// after a later owner's on the same model is refused (in debug builds, where tests run).
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "owner by owner")]
fn a_watch_added_out_of_owner_order_is_refused() {
    let reg = registry();
    let contact = handle(&reg, "contacts:contact");
    // The order's credit check already watches the contact; the contact comes before the order.
    let _ = Plan::new(&reg).with_path(&reg, contact, "credit_limit");
}

#[test]
fn two_plans_of_one_registry_compare_equal() {
    for (name, reg) in every_registry() {
        assert_eq!(Plan::new(&reg), Plan::new(&reg), "{name}");
    }
}

#[test]
fn the_watch_build_merges_every_trigger_of_one_watch() {
    // The build merges a trigger only among its owner's watches at the end of the list: each
    // (owner, target, hops) is still one watch on every model, as a search of the whole list made
    // it.
    for (name, reg) in every_registry() {
        let plan = Plan::new(&reg);
        for model in reg.models() {
            let mut seen = HashSet::new();
            for w in plan.watches(model.handle()) {
                assert!(
                    seen.insert((w.owner, w.target, w.hops.clone())),
                    "{name}: {} {w:?}",
                    model.id
                );
            }
        }
    }
}

#[test]
fn upstream_does_not_grow_with_the_registry() {
    // Per probe: groups reached, feeds itself, watches on the way, and the walk's visits.
    let walk = |n: usize| -> Vec<(usize, bool, usize, usize)> {
        let reg = scale::registry(n).unwrap_or_else(|e| panic!("{e}"));
        let plan = Plan::new(&reg);
        let probes = scale::probes(&reg, n);
        assert_eq!(probes.len(), 3);
        // The probes and every group of 64 models spread evenly answer as the scan did.
        let step = (reg.models().len() / 64).max(1);
        let sampled = reg
            .models()
            .iter()
            .step_by(step)
            .flat_map(|m| (0..plan.computes(m.handle()).len()).map(move |g| (m.handle(), g)));
        for (m, g) in probes.iter().copied().chain(sampled) {
            assert_eq!(
                comparable(&plan, &plan.upstream(m, g)),
                comparable(&plan, &scan_upstream(&reg, &plan, m, g)),
                "{n}: {m:?} {g}"
            );
        }
        probes
            .iter()
            .map(|&(m, g)| {
                let mut visits = 0;
                let up = plan.walk_upstream(m, g, &mut visits);
                (up.reached.len(), up.feeds_itself, up.watches.len(), visits)
            })
            .collect()
    };
    let small = walk(20);
    assert_eq!(small, walk(2_000));
    // The last model's `c` reaches `b` and `a` of the model before it over five watches;
    // `node.total` feeds itself.
    assert_eq!((small[0].0, small[0].2), (3, 5), "{small:?}");
    assert!(small[2].1, "{small:?}");
}

#[test]
fn referring_lists_every_reference_and_link_to_a_model() {
    let reg = registry();
    let plan = Plan::new(&reg);
    for target in reg.models() {
        let mut expected = Vec::new();
        for m in reg.models() {
            for (i, f) in m.fields().iter().enumerate() {
                let pointer = matches!(f.kind, FieldKind::Ref { .. } | FieldKind::RefMany { .. });
                if pointer && f.target == Some(target.handle()) {
                    expected.push((m.handle(), i));
                }
            }
        }
        assert_eq!(plan.referring(target.handle()), expected, "{}", target.id);
    }
    let contact = handle(&reg, "contacts:contact");
    assert_ne!(plan.referring(contact).len(), 0);
}

#[test]
fn the_bench_probes_walk_without_growing_a_list() {
    // A list that grows calls `realloc`, which extends in place or moves by what lies next to it on
    // the heap, so the `watch_reach` bench counted 2,085 to 2,171 instructions a walk on one binary
    // (#965). The work list never holds more than the groups reached (each is pushed once, when
    // first reached), so a reach and a list of watches within the room up front never grow.
    // A walk is as large in a registry of 20 models as in one of 2,000
    // (`upstream_does_not_grow_with_the_registry`).
    let reg = scale::registry(20).unwrap_or_else(|e| panic!("{e}"));
    let plan = Plan::new(&reg);
    for (m, g) in scale::probes(&reg, 20) {
        let up = plan.upstream(m, g);
        assert!(
            up.reached.len() <= WALK_ROOM,
            "{m:?} {g}: {}",
            up.reached.len()
        );
        assert!(
            up.watches.len() <= WALK_ROOM,
            "{m:?} {g}: {}",
            up.watches.len()
        );
    }
}

/// The examples with a line `currency` computed from its order's stored `billed`, itself computed
/// from the order's currency, and `fee`, a line formula in it whose depends name only the price,
/// declared before that currency. The line currency's own depends are `depends`.
fn with_a_computed_currency(depends: &[&str]) -> Registry {
    let read = |t: &str| -> serde_json::Value {
        serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}"))
    };
    let mut sales = read(include_str!(
        "../../../../spec/examples/sales/dist/manifest.json"
    ));
    let mut add = |model: &str, field: serde_json::Value| {
        sales["models"]
            .as_array_mut()
            .and_then(|m| m.iter_mut().find(|m| m["id"] == model))
            .and_then(|m| m["fields"].as_array_mut())
            .unwrap_or_else(|| panic!("no {model}"))
            .insert(0, field);
    };
    let currency = |name: &str, id: u32, depends: &[&str]| {
        serde_json::json!({
            "name": name, "stable_id": id, "label": name, "help": name, "readonly": true,
            "required": true,
            "type": { "kind": "ref", "target": "base:currency" },
            "compute": { "function": name, "depends": depends, "store": true },
        })
    };
    add("sales:order", currency("billed", 90, &["currency"]));
    add("sales:order_line", currency("currency", 91, depends));
    add(
        "sales:order_line",
        serde_json::json!({
            "name": "fee", "stable_id": 92, "label": "Fee", "help": "Fee", "readonly": true,
            "type": { "kind": "money", "currency": "currency" },
            "compute": {
                "function": "fee", "depends": ["price"], "store": true,
                "formula": { "op": "round", "args": [{ "field": "price" }], "scale": 2 },
            },
        }),
    );
    if let Some(exports) = sales["logic"]["exports"].as_array_mut() {
        exports.extend(["billed", "currency", "fee"].map(serde_json::Value::from));
        exports.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    }
    let manifests: Vec<Manifest> = [
        read(include_str!(
            "../../../../spec/examples/base/dist/manifest.json"
        )),
        read(include_str!(
            "../../../../spec/examples/contacts/dist/manifest.json"
        )),
        sales,
    ]
    .into_iter()
    .map(|m| serde_json::from_value(m).unwrap_or_else(|e| panic!("{e}")))
    .collect();
    Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

/// The group computing `field` of `model`, as (model, index).
fn group_at(plan: &Plan, reg: &Registry, model: &str, field: &str) -> (ModelRef, usize) {
    let m = handle(reg, model);
    let g = plan
        .computes(m)
        .iter()
        .position(|g| g.fields.iter().any(|f| f == field));
    (m, g.unwrap_or_else(|| panic!("no group of {field}")))
}

#[test]
fn an_amount_ranks_after_its_computed_currency_and_what_feeds_it() {
    let reg = with_a_computed_currency(&["order.billed"]);
    let plan = Plan::new(&reg);
    let at = |model: &str, field: &str| group_at(&plan, &reg, model, field);
    let rank = |(m, g)| plan.rank(m, g);
    let (fee, currency) = (
        at("sales:order_line", "fee"),
        at("sales:order_line", "currency"),
    );
    let billed = at("sales:order", "billed");
    assert!(fee.1 < currency.1, "the declaration order alone is wrong");
    // Its own depends miss the currency; its rank and what settles it do not.
    assert_eq!(plan.upstream(fee.0, fee.1).reached, BTreeSet::from([fee]));
    assert_eq!([billed, currency, fee].map(rank), [0, 1, 2]);
    assert_eq!(
        plan.settling([fee]),
        BTreeSet::from([fee, currency, billed])
    );
    // Settling a group that writes no amount in a computed currency is its upstream.
    let (amount, total) = (at("sales:order_line", "amount"), at("sales:order", "total"));
    assert_eq!([amount, total].map(rank), [0, 1]);
    for (m, g) in [currency, billed, total] {
        assert_eq!(plan.settling([(m, g)]), plan.upstream(m, g).reached);
    }
    assert_eq!(
        plan.settling([total, fee]),
        &plan.settling([total]) | &plan.settling([fee])
    );
    assert!(plan.settling([]).is_empty());
}

/// A currency computed from the amount in it is one loop with it: they share a rank, after what
/// feeds either, and run in their dependency order.
#[test]
fn an_amount_and_a_currency_it_feeds_share_a_rank() {
    let reg = with_a_computed_currency(&["order.billed", "fee"]);
    let plan = Plan::new(&reg);
    let at = |model: &str, field: &str| group_at(&plan, &reg, model, field);
    let rank = |(m, g)| plan.rank(m, g);
    let (fee, currency) = (
        at("sales:order_line", "fee"),
        at("sales:order_line", "currency"),
    );
    let billed = at("sales:order", "billed");
    assert_eq!([billed, fee, currency].map(rank), [0, 1, 1]);
    assert!(fee.1 < currency.1, "the depends order them");
    assert_eq!(
        plan.settling([fee]),
        BTreeSet::from([fee, currency, billed])
    );
}

/// Whatever can change what a group stores ranks before it, or shares its rank when they feed each
/// other, on every registry of these tests.
#[test]
fn every_group_ranks_after_what_comes_before_it() {
    let with_currencies = [
        (
            "a computed currency",
            with_a_computed_currency(&["order.billed"]),
        ),
        (
            "a loop through a currency",
            with_a_computed_currency(&["order.billed", "fee"]),
        ),
    ];
    for (what, reg) in every_registry().into_iter().chain(with_currencies) {
        let plan = Plan::new(&reg);
        for model in reg.models() {
            let m = model.handle();
            for g in 0..plan.computes(m).len() {
                let (mut after_all, mut in_loop) = (0, false);
                for (bm, bg) in plan.before(m, g) {
                    let loops = plan.settling([(bm, bg)]).contains(&(m, g));
                    let (before, own) = (plan.rank(bm, bg), plan.rank(m, g));
                    in_loop |= loops;
                    if loops {
                        assert_eq!(before, own, "{what}: {} {g}", model.id);
                    } else {
                        assert!(before < own, "{what}: {} {g}", model.id);
                        after_all = after_all.max(before + 1);
                    }
                }
                if !in_loop {
                    assert_eq!(plan.rank(m, g), after_all, "{what}: the longest way");
                }
            }
        }
        // One past a model's groups is no group of the next model: no rank.
        for model in reg.models() {
            let m = model.handle();
            assert_eq!(
                plan.rank(m, plan.computes(m).len()),
                0,
                "{what}: {}",
                model.id
            );
        }
    }
}

/// [`levels`] of a graph given as what comes before each node.
fn levelled(before: &[&[usize]]) -> Vec<usize> {
    let ends: Vec<usize> = before
        .iter()
        .scan(0, |end, b| {
            *end += b.len();
            Some(*end)
        })
        .collect();
    levels(&ends, &before.concat())
}

#[test]
fn a_level_is_the_longest_way_counted_in_loops() {
    assert_eq!(levelled(&[]), [0_usize; 0]);
    assert_eq!(levelled(&[&[], &[], &[0]]), [0, 0, 1], "alone or after one");
    // The longest way, not the shortest: 3 follows 0 and 2.
    assert_eq!(levelled(&[&[], &[0], &[1], &[0, 2]]), [0, 1, 2, 3]);
    // Listed last first.
    assert_eq!(levelled(&[&[1], &[2], &[]]), [2, 1, 0]);
    // A node before itself is a loop of one; the same edge twice counts once.
    assert_eq!(levelled(&[&[0], &[0, 0, 1]]), [0, 1]);
    // The loop 1, 2, 3 between 0 and 4, entered at 2 and left at 3.
    let around: [&[usize]; 5] = [&[], &[3], &[1, 0], &[2], &[3]];
    assert_eq!(levelled(&around), [0, 1, 1, 1, 2]);
    // Two loops sharing a node are one; the loop of 4 and 5 comes after it, 6 beside it.
    let two: [&[usize]; 7] = [&[1, 2], &[0], &[0], &[], &[2, 5], &[4], &[3]];
    assert_eq!(levelled(&two), [0, 0, 0, 0, 1, 1, 1]);
    // Two loops that do not touch share a level.
    assert_eq!(levelled(&[&[1], &[0], &[3], &[2]]), [0, 0, 0, 0]);
}

/// A chain far longer than a call stack holds.
#[test]
fn a_long_chain_is_ranked_without_recursion() {
    let count = 200_000;
    let ends: Vec<usize> = (0..count).collect();
    let before: Vec<usize> = (0..count - 1).collect();
    let level = levels(&ends, &before);
    assert_eq!((level[0], level[count - 1]), (0, count - 1));
    // The other way round, the first node met is the last of the chain.
    let ends: Vec<usize> = (1..count).chain([count - 1]).collect();
    let before: Vec<usize> = (1..count).collect();
    let level = levels(&ends, &before);
    assert_eq!((level[0], level[count - 1]), (count - 1, 0));
}

/// Owners above rows whose `owner` is computed from what they `pick`: an owner's `total` sums its rows, a
/// lead's `sum` the rows of its owners, and a row's `twice` is another group of the same model.
fn moving_registry() -> Registry {
    let number = serde_json::json!({ "kind": "decimal", "precision": 12, "scale": 2 });
    chain_module(
        &[
            chain_model(
                "chain:lead",
                1,
                vec![
                    chain_field("owners", &chain_children("chain:owner", "lead")),
                    chain_compute("lead", "sum", &number, &["owners.rows.amount"]),
                ],
            ),
            chain_model(
                "chain:owner",
                2,
                vec![
                    chain_field("lead", &chain_ref("chain:lead", false)),
                    chain_field("rows", &chain_children("chain:row", "owner")),
                    chain_compute("owner", "total", &number, &["rows.amount"]),
                ],
            ),
            chain_model(
                "chain:row",
                3,
                vec![
                    chain_field("amount", &number),
                    chain_field("pick", &chain_ref("chain:owner", false)),
                    chain_compute("row", "owner", &chain_ref("chain:owner", false), &["pick"]),
                    chain_compute("row", "twice", &number, &["amount"]),
                ],
            ),
        ],
        &[
            "chain$lead$compute$sum",
            "chain$owner$compute$total",
            "chain$row$compute$owner",
            "chain$row$compute$twice",
        ],
    )
}

/// Only the group that computes the inverse of a `children` field moves rows between owners, and it
/// names every watch that steps through that field last.
#[test]
fn a_group_names_the_watches_whose_owners_its_rows_leave() {
    let reg = moving_registry();
    let plan = Plan::new(&reg);
    let (row, moves) = group_at(&plan, &reg, "chain:row", "owner");
    let left: Vec<(ModelRef, usize)> = plan
        .reparents(row, moves)
        .iter()
        .map(|&k| &plan.watches(row)[k])
        .map(|w| (w.owner, w.hops.len()))
        .collect();
    let (lead, owner) = (handle(&reg, "chain:lead"), handle(&reg, "chain:owner"));
    assert_eq!(left, [(lead, 2), (owner, 1)]);
    for (model, field) in [
        ("chain:row", "twice"),
        ("chain:owner", "total"),
        ("chain:lead", "sum"),
    ] {
        let (m, g) = group_at(&plan, &reg, model, field);
        assert_eq!(plan.reparents(m, g), [0_usize; 0], "{model}.{field}");
    }
    assert_eq!(plan.reparents(row, 99), [0_usize; 0], "no such group");
    // Indexed again, each is listed once.
    let again = plan.clone().with_path(&reg, row, "amount");
    assert_eq!(again.reparents(row, moves), plan.reparents(row, moves));
}

/// The inverse of a `children` field is usually written by people, not computed: no write of a group
/// there moves a row, and a settle pays nothing for it.
#[test]
fn no_usual_plan_moves_rows_between_owners() {
    for (name, reg) in every_registry() {
        assert!(Plan::new(&reg).reparents.is_empty(), "{name}");
    }
}

// ── Values read through references | docs/decisions.md 2.2 "Values read through references", #998 ──

/// A stored compute of a shape: its model, its field and what it reads.
type Valued<'a> = (&'a str, &'a str, &'a [&'a str]);

/// Lines, orders, customers, people, products and categories, each value read in one way, with the
/// computes `more`.
fn valued_registry(more: &[Valued<'_>]) -> Registry {
    let number = serde_json::json!({ "kind": "decimal", "precision": 12, "scale": 2 });
    let links = |target: &str| serde_json::json!({ "kind": "ref_many", "target": target });
    let kept: [Valued<'_>; 8] = [
        ("customer", "volume", &["orders.total"]),
        ("line", "amount", &["quantity"]),
        ("line", "cost", &["quantity", "product.price"]),
        ("line", "duty", &["product.category.rate"]),
        ("line", "marked", &["marks"]),
        ("line", "weight", &["tags.weight"]),
        ("order", "crew", &["customer.people.name"]),
        ("order", "total", &["lines.amount"]),
    ];
    let computes: Vec<Valued<'_>> = kept.iter().chain(more).copied().collect();
    let fields_of = |model: &str| match model {
        "category" => vec![chain_field("rate", &number)],
        "customer" => vec![
            chain_field("limit", &number),
            chain_field("people", &chain_children("chain:person", "customer")),
            chain_field("orders", &chain_children("chain:order", "customer")),
        ],
        "invoice" => vec![chain_field("order", &chain_ref("chain:order", false))],
        "line" => vec![
            chain_field("order", &chain_ref("chain:order", true)),
            chain_field("quantity", &number),
            chain_field("product", &chain_ref("chain:product", false)),
            chain_field("tags", &links("chain:tag")),
            chain_field("marks", &links("chain:mark")),
        ],
        "order" => vec![
            chain_field("customer", &chain_ref("chain:customer", false)),
            chain_field("lines", &chain_children("chain:line", "order")),
        ],
        "person" => vec![
            chain_field("name", &number),
            chain_field("customer", &chain_ref("chain:customer", false)),
        ],
        "product" => vec![
            chain_field("price", &number),
            chain_field("most", &number),
            chain_field("note", &number),
            chain_field("category", &chain_ref("chain:category", false)),
        ],
        _ => vec![chain_field("weight", &number)],
    };
    let models: Vec<serde_json::Value> = [
        "category", "customer", "invoice", "line", "mark", "order", "person", "product", "tag",
    ]
    .iter()
    .enumerate()
    .map(|(i, name)| {
        let mut fields = fields_of(name);
        let own = computes.iter().filter(|(model, _, _)| model == name);
        fields.extend(own.map(|(_, field, depends)| chain_compute(name, field, &number, depends)));
        let mut model = chain_model(&format!("chain:{name}"), i + 1, fields);
        if *name == "line" {
            model["constraints"] = serde_json::json!([{
                "kind": "logic", "name": "allowed", "function": "chain$line$check$allowed",
                "depends": ["quantity", "product.most"], "message": "No more than the product allows",
            }]);
        }
        model
    })
    .collect();
    let mut exports: Vec<String> = computes
        .iter()
        .map(|(model, field, _)| format!("chain${model}$compute${field}"))
        .collect();
    exports.push("chain$line$check$allowed".to_owned());
    exports.sort();
    let exports: Vec<&str> = exports.iter().map(String::as_str).collect();
    chain_module(&models, &exports)
}

/// A field is read through a reference when the last step to it names the row: a compute, a logic check
/// or a link over one or two references, never a `children` field at the end.
#[test]
fn a_field_is_read_through_a_reference_when_the_last_step_names_its_row() {
    let reg = valued_registry(&[]);
    let plan = Plan::new(&reg);
    for (model, field, read) in [
        ("product", "price", true),
        ("product", "most", true),
        ("product", "category", true),
        ("product", "note", false),
        ("category", "rate", true),
        ("tag", "weight", true),
        ("mark", "weight", false),
        ("order", "total", false),
        ("order", "customer", false),
        ("customer", "limit", false),
        ("customer", "volume", false),
        ("person", "name", false),
        ("person", "customer", false),
        ("line", "amount", false),
        ("line", "quantity", false),
    ] {
        let of = |fields: &[&str]| {
            plan.read_through(
                handle(&reg, &format!("chain:{model}")),
                fields.iter().copied(),
            )
        };
        assert_eq!(of(&[field]), read, "{model}.{field}");
        assert_eq!(
            of(&["version", field]),
            read,
            "{model}.{field} among others"
        );
        assert!(!of(&[]), "{model}: nothing written");
    }
    // Which marks a line has is read, and no write of a mark changes that.
    for (model, any) in [
        ("product", true),
        ("category", true),
        ("tag", true),
        ("mark", false),
        ("order", false),
        ("person", false),
        ("line", false),
    ] {
        let m = handle(&reg, &format!("chain:{model}"));
        assert_eq!(plan.read_by_name(m), any, "{model}");
    }
}

/// The groups that write a value others read through a reference, in the shapes that have one.
#[test]
fn a_group_writes_what_is_read_through_a_reference() {
    let writes = |more: &[Valued<'_>], model: &str, field: &str| {
        let reg = valued_registry(more);
        let plan = Plan::new(&reg);
        let (m, g) = group_at(&plan, &reg, &format!("chain:{model}"), field);
        assert!(!plan.writes_read_through(m, 99), "no such group");
        plan.writes_read_through(m, g)
    };
    assert!(!writes(&[], "order", "total"));
    assert!(!writes(&[], "line", "amount"));
    assert!(writes(
        &[("line", "share", &["order.total"])],
        "order",
        "total"
    ));
    let credit: &[Valued<'_>] = &[
        ("customer", "balance", &["orders.total"]),
        ("order", "credit", &["customer.balance"]),
    ];
    assert!(writes(credit, "customer", "balance"));
    assert!(!writes(credit, "customer", "volume"));
    assert!(!writes(credit, "order", "credit"));
}

/// The records a create takes alone from the start: those it names whose rows its settle takes
/// `FOR UPDATE`, to write a value read through a reference or to step back over them by name.
#[test]
fn a_create_takes_alone_the_records_it_names_that_its_settle_will() {
    /// The models that take records alone, with those records' models.
    type Taken = Vec<(&'static str, Vec<&'static str>)>;
    // A new person is counted by the orders of their customer: the walk back steps over the customer.
    let crew = ("person", vec!["customer"]);
    let shapes: [(&str, &[Valued<'_>], Taken); 6] = [
        ("plain", &[], vec![crew.clone()]),
        (
            "a line reads the total of its order",
            &[("line", "share", &["amount", "order.total"])],
            vec![crew.clone(), ("line", vec!["order"])],
        ),
        (
            // A new line changes the balance too, but names no customer.
            "an order reads the balance of its customer",
            &[
                ("customer", "balance", &["orders.total"]),
                ("order", "credit", &["customer.balance"]),
            ],
            vec![crew.clone(), ("order", vec!["customer"])],
        ),
        (
            // The line reads nothing of its order; an invoice another request has open may.
            "an invoice reads the total of its order",
            &[("invoice", "open", &["order.total"])],
            vec![crew.clone(), ("line", vec!["order"])],
        ),
        (
            // The line names the order only: its customer, whose balance changes too, is not locked first.
            "a line reads what it names and what its order names",
            &[
                ("customer", "balance", &["orders.total"]),
                ("line", "left", &["order.total", "order.customer.balance"]),
            ],
            vec![
                crew.clone(),
                ("line", vec!["order"]),
                ("order", vec!["customer"]),
            ],
        ),
        (
            // Three steps of settle away, and the first two write nothing a line reads: a new line changes its
            // order's total, that its customer's balance, and that the credit of the order the line names.
            "a line reads what its settle writes at its last step",
            &[
                ("customer", "balance", &["orders.total"]),
                ("order", "credit", &["customer.balance"]),
                ("line", "left", &["order.credit"]),
            ],
            vec![crew, ("line", vec!["order"]), ("order", vec!["customer"])],
        ),
    ];
    for (shape, more, expected) in shapes {
        let reg = valued_registry(more);
        let plan = Plan::new(&reg);
        for model in reg.models() {
            let name = model.id.trim_start_matches("chain:");
            let alone: Vec<ModelRef> = expected
                .iter()
                .filter(|(m, _)| *m == name)
                .flat_map(|(_, targets)| targets)
                .map(|t| handle(&reg, &format!("chain:{t}")))
                .collect();
            assert_eq!(plan.taken_alone(model.handle()), alone, "{shape}: {name}");
        }
    }
}

/// No example creates a record under one it must take alone: their creates send what they always sent.
/// In the chain a new line is read by the other lines of its order, over the order.
#[test]
fn no_usual_create_takes_a_record_alone() {
    for (name, reg) in every_registry() {
        let plan = Plan::new(&reg);
        let found: Vec<(&str, Vec<&str>)> = reg
            .models()
            .iter()
            .map(|m| {
                let targets = plan.taken_alone(m.handle()).iter();
                let ids = targets.filter_map(|t| reg.get(*t)).map(|t| t.id.as_str());
                (m.id.as_str(), ids.collect())
            })
            .filter(|(_, targets): &(&str, Vec<&str>)| !targets.is_empty())
            .collect();
        let expected = if name == "chain" {
            vec![("chain:line", vec!["chain:order"])]
        } else {
            vec![]
        };
        assert_eq!(found, expected, "{name}");
    }
}

/// What reads a field two steps or more away locks the rows between, whatever the last step is; one step
/// away there is none between.
#[test]
fn a_field_read_two_steps_away_is_found_over_other_rows() {
    let reg = valued_registry(&[("customer", "sold", &["orders.lines.quantity"])]);
    let plan = Plan::new(&reg);
    for (model, field, over) in [
        ("category", "rate", true),
        ("person", "name", true),
        ("person", "customer", true),
        ("line", "quantity", true),
        ("line", "order", true),
        ("line", "amount", false),
        ("order", "customer", false),
        ("order", "total", false),
        ("product", "price", false),
        ("product", "category", false),
        ("customer", "limit", false),
    ] {
        let of = |fields: &[&str]| {
            plan.steps_over(
                handle(&reg, &format!("chain:{model}")),
                fields.iter().copied(),
            )
        };
        assert_eq!(of(&[field]), over, "{model}.{field}");
        assert_eq!(
            of(&["version", field]),
            over,
            "{model}.{field} among others"
        );
        assert!(!of(&[]), "{model}: nothing written");
    }
}
