#![allow(clippy::unwrap_used)]

use super::*;
use crate::manifest::Manifest;
use crate::physical::Catalog;

/// The formula fixture: `calc:record` has `fee` (money) and the computed `total` (money), both in
/// its `currency`; `calc:currency` holds currencies.
fn registry(capability: bool) -> Registry {
    let mut json: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/formulas.json")).unwrap();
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

#[test]
fn an_insert_fits_the_money_it_writes() {
    let reg = registry(true);
    let record = reg.model("calc:record").unwrap();
    let written = columns(record, &["quantity", "currency", "fee"]);
    let found = fits(&reg, record, &written, Write::Insert).unwrap();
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
    assert_eq!(fits(&reg, record, &written, Write::Insert), Ok(Vec::new()));
}

#[test]
fn an_update_fits_what_it_writes_and_refits_what_a_currency_switch_keeps() {
    let reg = registry(true);
    let record = reg.model("calc:record").unwrap();
    let update = |names: &[&str]| {
        let found = fits(&reg, record, &columns(record, names), Write::Update).unwrap();
        shape(record, &found)
    };
    assert_eq!(update(&["fee"]), [fee()]);
    // The switch re-fits `fee`, never the computed `total`, which its recompute writes (O5).
    assert_eq!(update(&["currency"]), [fee()]);
    assert_eq!(update(&["quantity", "price"]), []);
    // A computed money value written (the recompute's own write) is fitted.
    assert_eq!(
        update(&["total"]),
        [(
            "total".to_owned(),
            "currency".to_owned(),
            "total".to_owned()
        )]
    );
}

#[test]
fn naming_a_currency_decimals_is_refused_on_an_update_only() {
    let reg = registry(true);
    let currency = reg.model("calc:currency").unwrap();
    let both = columns(currency, &["code", "decimals"]);
    let refused = fits(&reg, currency, &both, Write::Update);
    assert_eq!(
        refused,
        Err(Refusal::Decimals {
            field: "decimals".to_owned()
        })
    );
    assert_eq!(refused.unwrap_err().code(), "ZN-H873");
    assert_eq!(
        fits(&reg, currency, &columns(currency, &["code"]), Write::Update),
        Ok(Vec::new())
    );
    assert_eq!(fits(&reg, currency, &both, Write::Insert), Ok(Vec::new()));
}

#[test]
fn a_model_without_money_or_without_the_capability() {
    let reg = registry(true);
    let customer = reg.model("calc:customer").unwrap();
    let all = columns(customer, &["name", "credit", "region"]);
    assert_eq!(fits(&reg, customer, &all, Write::Update), Ok(Vec::new()));
    // Without a model holding currencies, money to fit is internal (`zn check` refuses it first);
    // a write fitting nothing still passes.
    let reg = registry(false);
    let record = reg.model("calc:record").unwrap();
    let fee = columns(record, &["fee"]);
    let refused = fits(&reg, record, &fee, Write::Insert).unwrap_err();
    assert_eq!(refused.code(), "ZN-F299");
    assert_eq!(
        fits(&reg, record, &columns(record, &["price"]), Write::Update),
        Ok(Vec::new())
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
