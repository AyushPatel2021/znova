#![allow(clippy::unwrap_used)]

use zn_sql::query::Rounding as R;

use super::*;
use crate::manifest::Manifest;
use crate::physical::Catalog;

fn registry() -> Registry {
    with_half(None)
}

/// The fixture registry, with `formula` as the formula of `calc:record.half` when given.
fn with_half(formula: Option<serde_json::Value>) -> Registry {
    let mut json: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/formulas.json")).unwrap();
    if let Some(f) = formula {
        let fields = json["models"][0]["fields"].as_array_mut().unwrap();
        let half = fields.iter_mut().find(|f| f["name"] == "half").unwrap();
        half["compute"]["formula"] = f;
    }
    let manifest: Manifest = serde_json::from_value(json).unwrap();
    // Unchecked: the refusals below are states `zn check` reports.
    crate::check::run(&[manifest], &Catalog::default()).0
}

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

fn model<'a>(reg: &'a Registry, name: &str) -> &'a Model {
    reg.model(name).unwrap()
}

fn column(reg: &Registry, m: &str, alias: &str, field: &str) -> Col {
    Col {
        alias: id(alias),
        column: model(reg, m)
            .field(field)
            .unwrap()
            .column()
            .unwrap()
            .clone(),
    }
}

fn table(reg: &Registry, m: &str, alias: &str) -> TableRef {
    TableRef {
        table: model(reg, m).table.clone(),
        alias: id(alias),
    }
}

fn fixed(col: Col, precision: u8, scale: u8) -> Expr {
    Expr::Col {
        col,
        stored: Stored::Fixed { precision, scale },
    }
}

fn compile(reg: &Registry, m: &str, field: &str) -> Result<Expr, Vec<CompileError>> {
    Compiler::for_formulas(reg).formula(model(reg, m).handle(), field, &id("t0"))
}

fn codes(r: Result<Expr, Vec<CompileError>>) -> Vec<&'static str> {
    r.err()
        .unwrap_or_default()
        .into_iter()
        .map(|e| e.code)
        .collect()
}

#[test]
fn a_same_row_product_reads_each_column_as_stored() {
    let reg = registry();
    let r = "calc:record";
    assert_eq!(
        compile(&reg, r, "amount").unwrap(),
        Expr::Round {
            arg: Box::new(Expr::Mul(
                Box::new(Expr::col(column(&reg, r, "t0", "quantity"))),
                Box::new(fixed(column(&reg, r, "t0", "price"), 12, 2)),
            )),
            scale: zn_sql::query::Scale::Digits(2),
            mode: R::HalfUp,
        }
    );
    // A stored formula read by another is a column: the statement computing both inlines it.
    assert_eq!(
        compile(&reg, r, "taxed").unwrap(),
        Expr::Round {
            arg: Box::new(Expr::Mul(
                Box::new(fixed(column(&reg, r, "t0", "amount"), 16, 2)),
                Box::new(Expr::Lit("1.2".to_owned())),
            )),
            scale: zn_sql::query::Scale::Digits(2),
            mode: R::HalfUp,
        }
    );
    // Integer system columns are int8, stored as written.
    assert_eq!(
        compile(&reg, r, "since").unwrap(),
        Expr::Sub(
            Box::new(Expr::col(Col {
                alias: id("t0"),
                column: id("id")
            })),
            Box::new(Expr::col(Col {
                alias: id("t0"),
                column: id("version")
            })),
        )
    );
}

#[test]
fn stored_follows_the_field_kind() {
    assert_eq!(
        stored(&FieldKind::Decimal {
            precision: 12,
            scale: 2
        }),
        Some(Stored::Fixed {
            precision: 12,
            scale: 2
        })
    );
    assert_eq!(stored(&FieldKind::Int), Some(Stored::Exact));
    assert_eq!(
        stored(&FieldKind::Money {
            currency: "currency".to_owned()
        }),
        Some(Stored::Exact)
    );
    assert_eq!(stored(&FieldKind::Text), None);
    // Each kind as compiled: a money input reads as written.
    let reg = with_half(Some(serde_json::json!({"field": "fee"})));
    assert_eq!(
        compile(&reg, "calc:record", "half").unwrap(),
        Expr::col(column(&reg, "calc:record", "t0", "fee"))
    );
}

#[test]
fn a_formula_without_a_column_is_inlined() {
    let reg = registry();
    let r = "calc:record";
    let half = Expr::Div {
        num: Box::new(fixed(column(&reg, r, "t0", "amount"), 16, 2)),
        den: Box::new(Expr::Lit("2".to_owned())),
        scale: zn_sql::query::Scale::Digits(3),
        mode: R::HalfEven,
    };
    assert_eq!(
        compile(&reg, r, "doubled").unwrap(),
        Expr::Add(Box::new(half.clone()), Box::new(half))
    );
}

#[test]
fn sums_go_over_children_and_links_and_refs_become_hops() {
    let reg = registry();
    let r = "calc:record";
    let inverse = column(&reg, "calc:line", "f1", "record").column;
    assert_eq!(
        compile(&reg, r, "total").unwrap(),
        Expr::Round {
            arg: Box::new(Expr::Sum(Box::new(Sum {
                rows: Rows::Children {
                    from: table(&reg, "calc:line", "f1"),
                    inverse: inverse.clone(),
                },
                of: fixed(column(&reg, "calc:line", "f1", "amount"), 12, 2),
                mix: None,
            }))),
            scale: zn_sql::query::Scale::Digits(2),
            mode: R::HalfUp,
        }
    );
    assert_eq!(
        compile(&reg, r, "costs").unwrap(),
        Expr::Sum(Box::new(Sum {
            rows: Rows::Children {
                from: table(&reg, "calc:line", "f1"),
                inverse,
            },
            of: Expr::Mul(
                Box::new(Expr::col(column(&reg, "calc:line", "f1", "count"))),
                Box::new(Expr::Related(Box::new(Related {
                    column: column(&reg, "calc:line", "f1", "product"),
                    from: table(&reg, "calc:product", "f2"),
                    value: fixed(column(&reg, "calc:product", "f2", "cost"), 12, 2),
                }))),
            ),
            mix: None,
        }))
    );
    let Storage::Link(link) = &model(&reg, r).field("tags").unwrap().storage else {
        panic!("tags is a link table");
    };
    assert_eq!(
        compile(&reg, r, "scaled").unwrap(),
        Expr::Round {
            arg: Box::new(Expr::Mul(
                Box::new(Expr::Related(Box::new(Related {
                    column: column(&reg, r, "t0", "customer"),
                    from: table(&reg, "calc:customer", "f1"),
                    value: Expr::Related(Box::new(Related {
                        column: column(&reg, "calc:customer", "f1", "region"),
                        from: table(&reg, "calc:region", "f2"),
                        value: fixed(column(&reg, "calc:region", "f2", "factor"), 6, 4),
                    })),
                }))),
                Box::new(Expr::Sum(Box::new(Sum {
                    rows: Rows::Links {
                        link: TableRef {
                            table: link.clone(),
                            alias: id("f3"),
                        },
                        source: id(LINK_SOURCE),
                        target: id(LINK_TARGET),
                        from: table(&reg, "calc:tag", "f4"),
                    },
                    of: fixed(column(&reg, "calc:tag", "f4", "points"), 8, 1),
                    mix: None,
                }))),
            )),
            scale: zn_sql::query::Scale::Digits(4),
            mode: R::Floor,
        }
    );
}

/// Compiles `calc:record.half` with `formula`.
fn half(formula: serde_json::Value) -> Result<Expr, Vec<CompileError>> {
    compile(&with_half(Some(formula)), "calc:record", "half")
}

#[test]
fn what_zn_check_refuses_is_an_internal_error() {
    let reg = registry();
    assert_eq!(
        codes(compile(&reg, "calc:record", "price")),
        [code::INTERNAL]
    );
    assert_eq!(
        codes(compile(&reg, "calc:record", "nope")),
        [code::INTERNAL]
    );
    let other = Registry::default();
    let foreign = model(&reg, "calc:record").handle();
    let found = Compiler::for_formulas(&other).formula(foreign, "amount", &id("t0"));
    assert_eq!(codes(found), [code::INTERNAL]);
    let q = serde_json::json!({"field": "quantity"});
    for bad in [
        serde_json::json!({"field": "nope"}),
        serde_json::json!({"field": "created_at"}),
        serde_json::json!({"field": "customer"}),
        serde_json::json!({"field": "quantity.x"}),
        serde_json::json!({"op": "round", "args": [q.clone()], "scale": 256}),
        serde_json::json!({"op": "round", "args": [q.clone()]}),
        serde_json::json!({"op": "add", "args": [q.clone()]}),
        serde_json::json!({"op": "add", "args": [q.clone(), q.clone()], "scale": 1}),
        serde_json::json!({"op": "sum", "path": "customer", "of": q.clone()}),
        serde_json::json!({"op": "sum", "path": "lines", "of": {"field": "nope"}}),
    ] {
        assert_eq!(codes(half(bad.clone())), [code::INTERNAL], "{bad}");
    }
    // Reading itself (refused by zn check, ZN-E275) stops at the nesting bound: too large.
    assert_eq!(
        codes(half(serde_json::json!({"field": "half"}))),
        [code::FORMULA_SIZE]
    );
}

#[test]
fn compiling_stops_at_the_node_limit() {
    // A tree of 128 fields is 255 nodes, a round (half_up) makes 256: compiles. One field more: not.
    fn tree(n: usize) -> serde_json::Value {
        if n == 1 {
            return serde_json::json!({"field": "quantity"});
        }
        serde_json::json!({"op": "add", "args": [tree(n / 2), tree(n - n / 2)]})
    }
    let round = |n: usize| serde_json::json!({"op": "round", "args": [tree(n)], "scale": 0});
    assert!(half(round(128)).is_ok());
    assert_eq!(codes(half(round(129))), [code::FORMULA_SIZE]);
    // A ref hop counts two (the hop and its column), a scaled mul two (the product and its cut).
    let factor = serde_json::json!({"field": "customer.region.factor"});
    let factors = |n: usize| {
        (1..n).fold(
            factor.clone(),
            |acc, _| serde_json::json!({"op": "add", "args": [acc, factor.clone()]}),
        )
    };
    // 51 x 5 + 50 = 305 nodes: past the limit.
    assert_eq!(codes(half(factors(51))), [code::FORMULA_SIZE]);
    // 42 x 5 + 41 + 2 = 253: fine.
    let scaled =
        serde_json::json!({"op": "mul", "args": [factors(42), {"value": "1"}], "scale": 2});
    assert!(half(scaled).is_ok());
}
