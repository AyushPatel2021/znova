//! Formula computes compiled to the query model (`Compiler::formula`, contracts-next 1.5): the spec
//! examples' `amount` and `total`, and every formula of the shared vectors (`spec/vectors/formula.json`)
//! loads cleanly and compiles on the models the vectors describe (`tests/fixtures/formulas.json`).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use zn_engine::compile::Compiler;
use zn_engine::manifest::{Formula, Manifest};
use zn_engine::physical::Catalog;
use zn_engine::registry::{Model, Registry};
use zn_sql::Ident;
use zn_sql::query::{
    Col, CurrencyTable, Expr, Money, Rounding, Rows, Scale, Stored, Sum, TableRef,
};

fn spec() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec")
}

fn read_json(path: &Path) -> Json {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn manifest(json: Json) -> Manifest {
    serde_json::from_value(json).unwrap_or_else(|e| panic!("{e}"))
}

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn model<'a>(reg: &'a Registry, name: &str) -> &'a Model {
    reg.model(name).unwrap_or_else(|| panic!("no model {name}"))
}

fn col(reg: &Registry, m: &str, alias: &str, field: &str) -> Col {
    let column = model(reg, m)
        .field(field)
        .and_then(|f| f.column())
        .unwrap_or_else(|| panic!("{m}.{field} has no column"))
        .clone();
    Col {
        alias: id(alias),
        column,
    }
}

fn compile(reg: &Registry, m: &str, field: &str) -> Expr {
    Compiler::for_formulas(reg)
        .formula(model(reg, m).handle(), field, &id("t0"))
        .unwrap_or_else(|e| panic!("{m}.{field}: {e:?}"))
}

#[test]
fn the_spec_examples_amount_and_total_compile() {
    let examples = spec().join("examples");
    let manifests: Vec<Manifest> = ["base", "contacts", "sales"]
        .iter()
        .map(|name| manifest(read_json(&examples.join(name).join("dist/manifest.json"))))
        .collect();
    let reg = Registry::load(&manifests, &Catalog::default()).unwrap_or_else(|f| panic!("{f:#?}"));
    let line = "sales:order_line";
    assert_eq!(
        compile(&reg, line, "amount"),
        Expr::Round {
            arg: Box::new(Expr::Mul(
                Box::new(Expr::Col {
                    col: col(&reg, line, "t0", "quantity"),
                    stored: stored(&reg, line, "quantity"),
                }),
                Box::new(Expr::Col {
                    col: col(&reg, line, "t0", "price"),
                    stored: stored(&reg, line, "price"),
                }),
            )),
            scale: Scale::Digits(2),
            mode: Rounding::HalfUp,
        }
    );
    let inverse = col(&reg, line, "f1", "order").column;
    assert_eq!(
        compile(&reg, "sales:order", "total"),
        Expr::Money(Box::new(Money {
            currency: col(&reg, "sales:order", "t0", "currency"),
            table: CurrencyTable {
                table: model(&reg, "base:currency").table.clone(),
                decimals: col(&reg, "base:currency", "x", "decimals").column,
            },
            value: Expr::Round {
                arg: Box::new(Expr::Sum(Box::new(Sum {
                    rows: Rows::Children {
                        from: TableRef {
                            table: model(&reg, line).table.clone(),
                            alias: id("f1"),
                        },
                        inverse,
                    },
                    of: Expr::Col {
                        col: col(&reg, line, "f1", "amount"),
                        stored: Stored::Fixed {
                            precision: 16,
                            scale: 2
                        },
                    },
                    mix: None,
                }))),
                scale: Scale::Currency,
                mode: Rounding::HalfUp,
            },
        }))
    );
}

/// The declared type of a decimal field, as its column stores it.
fn stored(reg: &Registry, m: &str, field: &str) -> Stored {
    match model(reg, m).field(field).map(|f| &f.kind) {
        Some(zn_engine::manifest::FieldKind::Decimal { precision, scale }) => Stored::Fixed {
            precision: *precision,
            scale: *scale,
        },
        _ => Stored::Exact,
    }
}

#[test]
fn every_vector_formula_loads_and_compiles_on_its_models() {
    let vectors = read_json(&spec().join("vectors/formula.json"));
    let cases = vectors["formulas"]
        .as_array()
        .unwrap_or_else(|| panic!("formulas"));
    assert!(cases.len() >= 300);
    let fixture: Json = serde_json::from_str(include_str!("fixtures/formulas.json"))
        .unwrap_or_else(|e| panic!("{e}"));
    for (i, case) in cases.iter().enumerate() {
        let formula: Formula = serde_json::from_value(case["formula"].clone())
            .unwrap_or_else(|e| panic!("formulas[{i}]: {e}"));
        // In a decimal wide enough for every vector formula's scale, and one that reads money in the
        // money field, cut to its currency (a fixed number of decimals there is ZN-E471).
        let mut m = fixture.clone();
        let fields = m["models"][0]["fields"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("fields"));
        let total = fields
            .iter_mut()
            .find(|f| f["name"] == "total")
            .unwrap_or_else(|| panic!("total"));
        let mut paths = formula.paths();
        let charges = paths.iter().any(|p| p == "lines.charge");
        total["compute"]["formula"] = if charges || paths.iter().any(|p| p == "fee") {
            // As the build derives them: a sum of the lines' money compares their currency with the
            // record's, and the cut reads the decimals last.
            if charges {
                paths.extend(["lines.currency".to_owned(), "currency".to_owned()]);
            }
            paths.push("currency.decimals".to_owned());
            json!({"op": "round", "args": [case["formula"]], "scale": "currency"})
        } else {
            total["type"] = json!({"kind": "decimal", "precision": 30, "scale": 7});
            case["formula"].clone()
        };
        total["compute"]["depends"] = json!(paths);
        let reg = Registry::load(&[manifest(m)], &Catalog::default())
            .unwrap_or_else(|f| panic!("formulas[{i}] {}: {f:#?}", case["formula"]));
        let compiled = Compiler::for_formulas(&reg).formula(
            model(&reg, "calc:record").handle(),
            "total",
            &id("t0"),
        );
        assert!(compiled.is_ok(), "formulas[{i}]: {compiled:?}");
    }
}

/// The static result scale of every `currency` vector case (docs/decisions.md 7.20 part 5): into money
/// the currency's or 0, into a decimal a known scale within the target's. The inputs are the case's
/// own: the record's money is in the target's currency, a child's money in its own (unknown).
#[test]
fn every_currency_vector_has_the_result_scale_its_target_takes() {
    use zn_engine::manifest::ResultScale;

    let vectors = read_json(&spec().join("vectors/formula.json"));
    let cases = vectors["currency"]
        .as_array()
        .unwrap_or_else(|| panic!("currency"));
    assert!(cases.len() >= 450);
    let (mut money, mut decimal) = (0, 0);
    for (i, case) in cases.iter().enumerate() {
        let formula: Formula = serde_json::from_value(case["formula"].clone())
            .unwrap_or_else(|e| panic!("currency[{i}]: {e}"));
        let inputs = &case["inputs"];
        let scale = formula.scale(&mut |path: &str| {
            let kind = &inputs[path];
            match kind["kind"].as_str() {
                Some("money") if !path.contains('.') => ResultScale::Currency,
                Some("int") => ResultScale::Known(0),
                Some("decimal") => kind["scale"]
                    .as_u64()
                    .and_then(|s| u8::try_from(s).ok())
                    .map_or(ResultScale::Unknown, ResultScale::Known),
                _ => ResultScale::Unknown,
            }
        });
        let field = &case["field"];
        if field["kind"] == "money" {
            money += 1;
            assert!(
                matches!(scale, ResultScale::Currency | ResultScale::Known(0)),
                "currency[{i}] {}: {scale:?}",
                case["formula"]
            );
        } else {
            decimal += 1;
            let target = field["scale"].as_u64().unwrap_or_else(|| panic!("scale"));
            assert!(
                matches!(scale, ResultScale::Known(k) if u64::from(k) <= target),
                "currency[{i}] {}: {scale:?}",
                case["formula"]
            );
        }
    }
    assert!(
        money > 0 && decimal > 0,
        "{money} into money, {decimal} into a decimal"
    );
}
