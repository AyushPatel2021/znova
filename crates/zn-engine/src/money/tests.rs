#![allow(clippy::unwrap_used)]

use super::*;
use crate::manifest::Manifest;
use crate::physical::Catalog;

/// The formula fixture: `calc:record` has `fee` (money) and the computed `total` (money), both in
/// its `currency`; `calc:currency` holds currencies. `total` is a whole number here, the one money
/// formula whose depends miss its currency.
fn registry(capability: bool) -> Registry {
    let mut json: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/formulas.json")).unwrap();
    let total = json["models"][0]["fields"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["name"] == "total")
        .unwrap();
    total["compute"]["formula"]["scale"] = serde_json::json!(0);
    total["compute"]["depends"] = serde_json::json!(["lines.amount"]);
    if !capability {
        for m in json["models"].as_array_mut().unwrap() {
            if let Some(caps) = m.get_mut("capabilities").and_then(|c| c.as_object_mut()) {
                caps.remove("currency");
            }
        }
    }
    let manifest: Manifest = serde_json::from_value(json).unwrap();
    crate::check::run(&[manifest], &Catalog::default()).0
}

fn columns(model: &Model, names: &[&str]) -> Vec<Ident> {
    names
        .iter()
        .map(|n| model.field(n).unwrap().column().unwrap().clone())
        .collect()
}

/// `(column, currency column, field at)` of each fit.
fn shape(model: &Model, fits: &[Fit]) -> Vec<(String, String, String)> {
    fits.iter()
        .map(|f| {
            (
                f.column.as_str().to_owned(),
                f.currency.as_str().to_owned(),
                fitted(model, f.at).unwrap().name.clone(),
            )
        })
        .collect()
}

fn fee() -> (String, String, String) {
    ("fee".to_owned(), "currency".to_owned(), "fee".to_owned())
}

fn total() -> (String, String, String) {
    (
        "total".to_owned(),
        "currency".to_owned(),
        "total".to_owned(),
    )
}

#[test]
fn an_insert_fits_the_money_it_writes() {
    let reg = registry(true);
    let record = reg.model("calc:record").unwrap();
    let written = columns(record, &["quantity", "currency", "fee"]);
    let found = fits(&reg, record, &written).unwrap();
    assert_eq!(shape(record, &found), [fee()]);
    let currency = reg.model("calc:currency").unwrap();
    assert_eq!(
        found[0].table,
        CurrencyTable {
            table: currency.table.clone(),
            decimals: columns(currency, &["decimals"])[0].clone(),
        }
    );
    // Writing the currency alone fits nothing on an insert: the money left out is null.
    let written = columns(record, &["currency", "quantity"]);
    assert_eq!(fits(&reg, record, &written), Ok(Vec::new()));
}

#[test]
fn an_update_fits_what_it_writes_and_refits_what_a_currency_switch_keeps() {
    let reg = registry(true);
    let record = reg.model("calc:record").unwrap();
    let update = |names: &[&str]| {
        let (found, later) = update_fits(&reg, record, &columns(record, names));
        assert_eq!(
            later,
            [],
            "nothing may recompute, nothing follows the currency"
        );
        shape(record, &found)
    };
    assert_eq!(update(&["fee"]), [fee()]);
    // `total` is `sum(lines.amount)` rounded to a whole number: its depends never reach the
    // currency, so no recompute follows a switch and it is re-fitted like `fee`, never kept mixed.
    assert_eq!(update(&["currency"]), [fee(), total()]);
    assert_eq!(update(&["quantity", "price"]), []);
    // A computed money value written (the recompute's own write) is fitted.
    assert_eq!(update(&["total"]), [total()]);
}

#[test]
fn a_switch_defers_a_cut_formula_to_after_its_recompute() {
    let reg = cut_total();
    let record = reg.model("calc:record").unwrap();
    let update = |names: &[&str]| {
        let (now, later) = update_fits(&reg, record, &columns(record, names));
        (shape(record, &now), shape(record, &later))
    };
    // The cut reads `currency.decimals`, so the switch recomputes `total`: re-fitting its stale
    // value in the statement would refuse a switch the recompute makes right, and leaving it out
    // would keep an unchanged value unfit (#937). Its re-fit waits for the recompute.
    assert_eq!(update(&["currency"]), (vec![fee()], vec![total()]));
    assert_eq!(update(&["total"]), (vec![total()], vec![]));
    assert_eq!(
        update(&["total", "currency"]),
        (vec![fee(), total()], vec![])
    );
}

#[test]
fn a_compute_follows_its_currency_through_the_field_or_a_path_through_it() {
    let depends = |d: &[&str]| d.iter().map(|&p| p.to_owned()).collect::<Vec<_>>();
    assert!(follows_currency(&depends(&["currency"]), "currency"));
    assert!(follows_currency(
        &depends(&["lines.amount", "currency.decimals"]),
        "currency"
    ));
    assert!(!follows_currency(&depends(&["lines.amount"]), "currency"));
    // A field whose name only starts with the currency's is another field.
    assert!(!follows_currency(&depends(&["currency_note"]), "currency"));
    assert!(!follows_currency(&[], "currency"));
}

#[test]
fn naming_a_currency_decimals_is_refused_on_an_update_only() {
    let reg = registry(true);
    let currency = reg.model("calc:currency").unwrap();
    let both = columns(currency, &["code", "decimals"]);
    let refused = fits_deferring(&reg, currency, &both, Write::Update, |_| false);
    assert_eq!(
        refused,
        Err(Refusal::Decimals {
            field: "decimals".to_owned()
        })
    );
    assert_eq!(refused.unwrap_err().code(), "ZN-H873");
    assert_eq!(
        update_fits(&reg, currency, &columns(currency, &["code"])),
        (vec![], vec![])
    );
    assert_eq!(fits(&reg, currency, &both), Ok(Vec::new()));
}

#[test]
fn a_model_without_money_or_without_the_capability() {
    let reg = registry(true);
    let customer = reg.model("calc:customer").unwrap();
    let all = columns(customer, &["name", "credit", "region"]);
    assert_eq!(update_fits(&reg, customer, &all), (vec![], vec![]));
    // Without a model holding currencies, money to fit is internal (`zn check` refuses it first);
    // a write fitting nothing still passes.
    let reg = registry(false);
    let record = reg.model("calc:record").unwrap();
    let fee = columns(record, &["fee"]);
    let refused = fits(&reg, record, &fee).unwrap_err();
    assert_eq!(refused.code(), "ZN-F299");
    assert_eq!(
        update_fits(&reg, record, &columns(record, &["price"])),
        (vec![], vec![])
    );
    assert!(fitted(record, u16::MAX).is_none());
}

#[test]
fn decimals_outside_0_to_18_are_found_on_the_currency_model_only() {
    use zn_sql::query::Value;
    let reg = registry(true);
    let currency = reg.model("calc:currency").unwrap();
    let both = columns(currency, &["code", "decimals"]);
    let row = |d: Option<i64>| vec![Some(Value::Text("KWD".to_owned())), d.map(Value::Int)];
    let outside = |d| decimals_outside(&reg, currency, &both, &row(d)).map(|f| f.name.clone());
    assert_eq!(outside(Some(0)), None);
    assert_eq!(outside(Some(18)), None);
    assert_eq!(outside(Some(19)), Some("decimals".to_owned()));
    assert_eq!(outside(Some(-1)), Some("decimals".to_owned()));
    assert_eq!(outside(None), None, "a null is the required check's");
    // Not written, or another model's int field: nothing to check.
    let code = columns(currency, &["code"]);
    assert_eq!(
        decimals_outside(&reg, currency, &code, &[Some(Value::Int(99))]),
        None
    );
    let record = reg.model("calc:record").unwrap();
    let quantity = columns(record, &["quantity"]);
    assert_eq!(
        decimals_outside(&reg, record, &quantity, &[Some(Value::Int(99))]),
        None
    );
}

/// The formula fixture with `total` cutting the sum of its lines' charges to the currency, its
/// depends as the build derives them (the sum compares the lines' currency with the record's, and
/// the cut reads `currency.decimals` last); `zn check` clean.
fn cut_total() -> Registry {
    let mut json: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/formulas.json")).unwrap();
    let total = json["models"][0]["fields"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["name"] == "total")
        .unwrap();
    let sum = serde_json::json!({"op": "sum", "path": "lines", "of": {"field": "charge"}});
    total["compute"]["formula"] =
        serde_json::json!({"op": "round", "args": [sum], "scale": "currency"});
    total["compute"]["depends"] = serde_json::json!([
        "lines.charge",
        "lines.currency",
        "currency",
        "currency.decimals"
    ]);
    let manifest: Manifest = serde_json::from_value(json).unwrap();
    let (reg, findings) = crate::check::run(&[manifest], &Catalog::default());
    let errors: Vec<_> = findings
        .iter()
        .filter(|f| f.severity == crate::check::Severity::Error)
        .map(|f| (f.code, f.pointer.clone()))
        .collect();
    assert_eq!(errors, [], "the cut fixture is clean");
    reg
}

#[test]
fn a_deferred_refit_leaves_the_statement_for_the_settle() {
    let reg = registry(true);
    let record = reg.model("calc:record").unwrap();
    let asked = std::cell::RefCell::new(Vec::new());
    let update = |names: &[&str], defer: bool| {
        let (now, later) =
            fits_deferring(&reg, record, &columns(record, names), Write::Update, |f| {
                asked.borrow_mut().push(f.name.clone());
                defer
            })
            .unwrap();
        (shape(record, &now), shape(record, &later))
    };
    // A switch the write may still recompute `total` for leaves its re-fit to the settle (#912);
    // the stored `fee` is re-fitted in the statement whatever comes, and `defer` is asked only for
    // the computed field.
    assert_eq!(update(&["currency"], true), (vec![fee()], vec![total()]));
    assert_eq!(*asked.borrow(), ["total"]);
    assert_eq!(update(&["currency"], false), (vec![fee(), total()], vec![]));
    // A written value is fitted in the statement, never deferred, and an insert defers nothing.
    asked.borrow_mut().clear();
    assert_eq!(
        update(&["total", "currency"], true),
        (vec![fee(), total()], vec![])
    );
    assert_eq!(update(&["fee"], true), (vec![fee()], vec![]));
    let written = columns(record, &["currency", "fee"]);
    let (now, later) = fits_deferring(&reg, record, &written, Write::Insert, |_| true).unwrap();
    assert_eq!((shape(record, &now), later), (vec![fee()], vec![]));
    assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
}

#[test]
fn a_cut_formula_is_deferred_whatever_defer_says() {
    let reg = cut_total();
    let record = reg.model("calc:record").unwrap();
    let written = columns(record, &["currency"]);
    for answer in [true, false] {
        let asked = std::cell::RefCell::new(Vec::new());
        let (now, later) = fits_deferring(&reg, record, &written, Write::Update, |f| {
            asked.borrow_mut().push(f.name.clone());
            answer
        })
        .unwrap();
        // Its depends reach the currency, so the switch always sets its recompute off: the re-fit
        // waits for the value that recompute leaves, written or not (#937), and `defer` is never
        // asked.
        assert_eq!(
            (shape(record, &now), shape(record, &later)),
            (vec![fee()], vec![total()])
        );
        assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
    }
    // An insert defers nothing: the money it leaves out is null.
    assert_eq!(fits(&reg, record, &written), Ok(Vec::new()));
}

#[test]
fn a_settle_before_the_last_op_defers_plain_and_computed_refits_alike() {
    for reg in [registry(true), cut_total()] {
        let record = reg.model("calc:record").unwrap();
        let every = |names: &[&str]| {
            let (now, later) = fits_deferring_every(&reg, record, &columns(record, names)).unwrap();
            (shape(record, &now), shape(record, &later))
        };
        // The plain `fee` waits too: a later op may still write one that fits.
        assert_eq!(every(&["currency"]), (vec![], vec![fee(), total()]));
        // What the update writes itself is fitted in its statement.
        assert_eq!(every(&["currency", "total"]), (vec![total()], vec![fee()]));
        assert_eq!(every(&["fee"]), (vec![fee()], vec![]));
        assert_eq!(every(&[]), (vec![], vec![]));
    }
    // Decimals never change through an update, whatever waits.
    let reg = registry(true);
    let currency = reg.get(reg.currency().unwrap().model).unwrap();
    let decimals = columns(currency, &["decimals"]);
    assert_eq!(
        fits_deferring_every(&reg, currency, &decimals)
            .unwrap_err()
            .code(),
        "ZN-H873"
    );
}

/// The fits of an update for which nothing may recompute (`defer` always false): the statement's,
/// then the deferred ones.
fn update_fits(reg: &Registry, model: &Model, written: &[Ident]) -> (Vec<Fit>, Vec<Fit>) {
    fits_deferring(reg, model, written, Write::Update, |_| false).unwrap()
}

#[test]
fn a_sum_of_money_compares_its_rows_currency_with_the_target_s() {
    let reg = cut_total();
    let record = reg.model("calc:record").unwrap();
    let formula = |of: &str| -> crate::manifest::Formula {
        let sum = |path: &str, field: &str| serde_json::json!({"op": "sum", "path": path, "of": {"field": field}});
        let both = [sum("tags", "points"), sum("lines", of), sum("lines", of)];
        let add = |a: &serde_json::Value, b: &serde_json::Value| serde_json::json!({"op": "add", "args": [a, b]});
        serde_json::from_value(add(&add(&both[0], &both[1]), &both[2])).unwrap()
    };
    let (total, taxed) = (
        record.field("total").unwrap(),
        record.field("taxed").unwrap(),
    );
    let charges = formula("charge");
    // Each relation once, whatever sums read it; one without money is left out.
    let rows = vec![("lines", "currency")];
    let into_money = compared(&reg, record, total, &charges);
    assert_eq!(
        (into_money.own, &into_money.rows),
        (Some("currency"), &rows)
    );
    let into_decimal = compared(&reg, record, taxed, &charges);
    assert_eq!((into_decimal.own, into_decimal.rows), (None, rows));
    let amounts = formula("amount");
    let none: Vec<(&str, &str)> = Vec::new();
    assert_eq!(compared(&reg, record, total, &amounts).rows, none);
    // A field that holds neither money nor a decimal compares nothing.
    let quantity = record.field("lines").unwrap();
    assert_eq!(
        compared(&reg, record, quantity, &charges),
        Compared::default()
    );
}
