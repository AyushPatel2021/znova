#![allow(clippy::unwrap_used)]

use super::*;

fn dec(s: &str) -> Dec {
    s.parse().unwrap()
}

#[test]
fn a_value_pads_drops_trailing_zeros_or_is_refused() {
    let fitted = |v: &str, d: i64| fit(&dec(v), d).map(|x| x.to_string());
    assert_eq!(fitted("1.5", 3), Ok("1.500".to_owned()));
    assert_eq!(fitted("1.500", 2), Ok("1.50".to_owned()));
    assert_eq!(fitted("-7", 0), Ok("-7".to_owned()));
    assert_eq!(fitted("1.5425", 3), Err(Unfit::Digits));
    assert_eq!(fitted("0.5", 0), Err(Unfit::Digits));
    // The decimals' domain is 0 to 18, at both edges.
    assert_eq!(fitted("1", 18), Ok(format!("1.{}", "0".repeat(18))));
    assert_eq!(fitted("1", 19), Err(Unfit::Decimals));
    assert_eq!(fitted("1", -1), Err(Unfit::Decimals));
}

/// Every `fit` case of the shared vectors (`spec/vectors/formula.json`), as SQL's `zn_money_fit`
/// and the bundle's evaluator answer them.
#[test]
fn every_fit_vector_gives_the_same_digits() {
    let v: serde_json::Value =
        serde_json::from_str(include_str!("../../../../spec/vectors/formula.json")).unwrap();
    let cases = v["fit"].as_array().unwrap();
    assert!(cases.len() >= 80, "the vector file holds the fit cases");
    let mut wrong = Vec::new();
    for case in cases {
        let value = dec(case["value"].as_str().unwrap());
        let d = case["decimals"].as_i64().unwrap();
        let got = fit(&value, d).map_or_else(
            |_| serde_json::json!("refused"),
            |v| serde_json::json!(v.to_string()),
        );
        if got != case["expect"] {
            wrong.push(format!("{case}: got {got}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
