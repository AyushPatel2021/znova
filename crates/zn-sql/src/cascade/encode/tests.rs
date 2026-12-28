use serde_json::json;

use super::*;

fn ident(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

#[test]
fn each_kind_encodes_as_the_overlay_read_casts_it_back() {
    let cases = [
        (None, json!(null)),
        (Some(Value::Bool(true)), json!(true)),
        (Some(Value::Bool(false)), json!(false)),
        (
            Some(Value::Int(9_007_199_254_740_993)),
            json!("9007199254740993"),
        ),
        (Some(Value::Int(i64::MIN)), json!("-9223372036854775808")),
        (Some(Value::Float(0.1)), json!(0.1)),
        (Some(Value::Float(-2.5)), json!(-2.5)),
        (Some(Value::Float(0.0)), json!(0.0)),
        (Some(Value::Float(-0.0)), json!("-0")),
        (Some(Value::Float(f64::NAN)), json!("NaN")),
        (Some(Value::Float(f64::INFINITY)), json!("Infinity")),
        (Some(Value::Float(f64::NEG_INFINITY)), json!("-Infinity")),
        (
            Some(Value::Decimal("-12.3400".to_owned())),
            json!("-12.3400"),
        ),
        (
            Some(Value::Date("2026-12-28".to_owned())),
            json!("2026-12-28"),
        ),
        (
            Some(Value::Timestamp(
                "2026-12-28T10:11:12.123456+05:30".to_owned(),
            )),
            json!("2026-12-28T10:11:12.123456+05:30"),
        ),
        (
            Some(Value::Text("a \"q\" 'b'".to_owned())),
            json!("a \"q\" 'b'"),
        ),
        (
            Some(Value::Json(json!({"a": [1, {"b": null}]}))),
            json!([{"a": [1, {"b": null}]}]),
        ),
        (Some(Value::Json(json!(null))), json!([null])),
    ];
    for (value, want) in cases {
        assert_eq!(encode(value.as_ref()), want, "{value:?}");
    }
}

#[test]
fn a_row_is_one_object_by_column_and_a_repeated_name_keeps_its_last_value() {
    let (a, b) = (ident("total"), ident("note"));
    let one = Value::Int(1);
    let two = Value::Int(2);
    let got = vals([(&a, Some(&one)), (&b, None), (&a, Some(&two))]);
    assert_eq!(got, json!({"total": "2", "note": null}));
    assert_eq!(vals([]), json!({}));
}
