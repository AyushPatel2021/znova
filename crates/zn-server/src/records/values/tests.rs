//! Values between JSON and the query model: every field kind of the demo fixture's `demo:item`, and
//! money on `demo:price`.

use serde_json::{Value as Json, json};

use super::*;
use crate::records::demo;

fn field_value(name: &str, json: &Json) -> Result<Option<Value>, (&'static str, Option<String>)> {
    let reg = demo();
    let Some(field) = reg.model("demo:item").and_then(|m| m.field(name)) else {
        panic!("no field {name}");
    };
    from_json(field, json, &format!("/values/{name}")).map_err(|e| (e.code, e.pointer))
}

fn ok(name: &str, json: &Json, expected: Value) {
    assert_eq!(field_value(name, json), Ok(Some(expected)), "{name} {json}");
}

fn refused(name: &str, json: &Json) {
    let got = field_value(name, json);
    assert_eq!(
        got,
        Err(("ZN-H409", Some(format!("/values/{name}")))),
        "{name} {json}"
    );
}

#[test]
fn every_kind_accepts_its_form() {
    ok("title", &json!("Short"), Value::Text("Short".into()));
    ok(
        "title",
        &json!("ééééééééééééééééééé€"),
        Value::Text("ééééééééééééééééééé€".into()),
    );
    ok("body", &json!("long text"), Value::Text("long text".into()));
    ok(
        "email",
        &json!("a@b.example"),
        Value::Text("a@b.example".into()),
    );
    ok("enabled", &json!(false), Value::Bool(false));
    ok("weight", &json!(-4), Value::Int(-4));
    ok("ratio", &json!("-123.45"), Value::Decimal("-123.45".into()));
    ok("ratio", &json!("0.5"), Value::Decimal("0.5".into()));
    ok("unit", &json!(3), Value::Int(3));
    ok(
        "amount",
        &json!("123456789012.3456"),
        Value::Decimal("123456789012.3456".into()),
    );
    ok(
        "due",
        &json!("2024-02-29"),
        Value::Date("2024-02-29".into()),
    );
    ok(
        "seen_at",
        &json!("2026-01-31T09:30:00Z"),
        Value::Timestamp("2026-01-31T09:30:00Z".into()),
    );
    ok(
        "seen_at",
        &json!("2026-01-31T09:30:00.123+05:30"),
        Value::Timestamp("2026-01-31T09:30:00.123+05:30".into()),
    );
    // The widest offsets Postgres takes, one minute inside the refused 16:00 (#844).
    for edge in ["2026-01-31T09:30:00+15:59", "2026-01-31T09:30:00-15:59"] {
        ok("seen_at", &json!(edge), Value::Timestamp(edge.into()));
    }
    ok("state", &json!("ready"), Value::Text("ready".into()));
    ok(
        "data",
        &json!({"a": [1, null]}),
        Value::Json(json!({"a": [1, null]})),
    );
    ok("group", &json!(1), Value::Int(1));
    assert_eq!(field_value("weight", &Json::Null), Ok(None));
}

#[test]
fn every_kind_refuses_other_forms() {
    refused("title", &json!("twenty-one characters"));
    refused("title", &json!(5));
    refused("title", &json!("nul\u{0}"));
    refused("enabled", &json!("true"));
    refused("weight", &json!(1.5));
    refused("weight", &json!("1"));
    refused("ratio", &json!("1234.5"));
    refused("ratio", &json!("1.234"));
    refused("ratio", &json!(1.5));
    refused("ratio", &json!("1e3"));
    refused("amount", &json!("abc"));
    refused("unit", &json!(0));
    refused("unit", &json!(-2));
    refused("unit", &json!("3"));
    refused("due", &json!("2023-02-29"));
    refused("due", &json!("31/01/2024"));
    refused("seen_at", &json!("2026-01-31 09:30:00Z"));
    refused("seen_at", &json!("2026-01-31T24:00:00Z"));
    refused("seen_at", &json!("2026-01-31T09:30:00"));
    // An offset past 15:59, which only the database refused before (#844).
    refused("seen_at", &json!("2026-01-31T09:30:00+16:00"));
    // An instant outside the UTC years 1 to 9999, which no stored instant reads back as.
    refused("seen_at", &json!("0001-01-01T00:00:00+15:59"));
    refused("seen_at", &json!("9999-12-31T23:59:59-15:59"));
    refused("state", &json!("gone"));
    refused("data", &json!({"k": "\u{0}"}));
    refused("data", &json!({"k\u{0}": 1}));
    refused("data", &json!([1, {"deep": ["x\u{0}y"]}]));
    let reg = demo();
    let Some(tags) = reg.model("demo:item").and_then(|m| m.field("tags")) else {
        panic!("no tags");
    };
    assert_eq!(
        from_json(tags, &json!([1]), "/x").err().map(|e| e.code),
        Some("ZN-H499")
    );
}

#[test]
fn instants_are_checked_strictly() {
    for good in [
        "2026-01-31T09:30:00Z",
        "2026-12-31T23:59:59.999999999-12:00",
        "2000-02-29T00:00:00+00:00",
    ] {
        assert!(is_rfc3339(good), "{good}");
    }
    for bad in [
        "2026-01-31T09:30:00",
        "2026-01-31T09:30:00.Z",
        "2026-01-31T09:30:00.1234567890Z",
        "2026-01-31T09:60:00Z",
        "2026-01-31T09:30:61Z",
        "2026-01-31T09:30:00+0530",
        "2026-01-31T09:30:00+05:30x",
        "2026-01-31T09:30:00z",
        "2026-13-01T00:00:00Z",
        "2026-01-31T09:30:00+16:00",
        "2026-01-31T09:30:00-16:00",
        "",
    ] {
        assert!(!is_rfc3339(bad), "{bad}");
    }
}

#[test]
fn stored_values_become_json() {
    assert_eq!(to_json(None), Json::Null);
    assert_eq!(to_json(Some(Value::Int(4))), json!(4));
    assert_eq!(to_json(Some(Value::Bool(true))), json!(true));
    assert_eq!(to_json(Some(Value::Float(1.5))), json!(1.5));
    assert_eq!(to_json(Some(Value::Float(f64::NAN))), Json::Null);
    assert_eq!(to_json(Some(Value::Decimal("1.50".into()))), json!("1.50"));
    assert_eq!(
        to_json(Some(Value::Date("2024-01-01".into()))),
        json!("2024-01-01")
    );
    assert_eq!(
        to_json(Some(Value::Timestamp("2024-01-01T00:00:00Z".into()))),
        json!("2024-01-01T00:00:00Z")
    );
    assert_eq!(to_json(Some(Value::Text("x".into()))), json!("x"));
    assert_eq!(to_json(Some(Value::Json(json!([1])))), json!([1]));
}

#[test]
fn id_lists_drop_repeats_and_respect_the_cap() {
    assert_eq!(ids(&json!([3, 1, 3]), "/ids", 5).ok(), Some(vec![3, 1]));
    assert_eq!(ids(&json!([]), "/ids", 5).ok(), Some(vec![]));
    let pair = |r: Result<Vec<i64>, ApiError>| r.err().map(|e| (e.code, e.pointer));
    assert_eq!(
        pair(ids(&json!([1, 2, 3]), "/ids", 2)),
        Some(("ZN-H412", Some("/ids".into())))
    );
    assert_eq!(
        pair(ids(&json!([1, "2"]), "/ids", 5)),
        Some(("ZN-H409", Some("/ids/1".into())))
    );
    assert_eq!(
        pair(ids(&json!([0]), "/ids", 5)),
        Some(("ZN-H409", Some("/ids/0".into())))
    );
    assert_eq!(
        pair(ids(&json!(4), "/ids", 5)),
        Some(("ZN-H409", Some("/ids".into())))
    );
}

#[test]
fn json_holding_the_text_of_an_escape_is_kept() {
    // A backslash followed by `u0000` is six ordinary characters, not a NUL.
    let text = json!({"k\\u0000": "\\u0000", "n": [null, true, 1.5]});
    ok("data", &text, Value::Json(text.clone()));
}

// ── A file field takes a file id | filestore step 3b ──

#[test]
fn a_file_field_takes_a_positive_file_id() {
    let reg = demo();
    let Some(file) = reg.model("demo:item").and_then(|m| m.field("attachment")) else {
        panic!("no attachment");
    };
    assert_eq!(
        from_json(file, &json!(7), "/x").ok(),
        Some(Some(Value::Int(7)))
    );
    for bad in [
        json!(0),
        json!(-3),
        json!("7"),
        json!({"id": 7}),
        json!(1.5),
    ] {
        assert_eq!(
            from_json(file, &bad, "/x")
                .err()
                .map(|e| (e.code, e.pointer)),
            Some(("ZN-H409", Some("/x".to_owned()))),
            "{bad}"
        );
    }
}

// ── Money keeps every digit it is given ──

#[test]
fn money_takes_a_decimal_string_of_any_scale() {
    let reg = demo();
    let Some(amount) = reg.model("demo:price").and_then(|m| m.field("amount")) else {
        panic!("no demo:price amount");
    };
    let long = "1.123456789012345678901234567890";
    assert_eq!(
        from_json(amount, &json!(long), "/values/amount").ok(),
        Some(Some(Value::Decimal(long.into())))
    );
    assert_eq!(
        from_json(amount, &json!("-0.5"), "/values/amount").ok(),
        Some(Some(Value::Decimal("-0.5".into())))
    );
    for bad in [json!("abc"), json!("1e3"), json!(1.5), json!(true)] {
        assert_eq!(
            from_json(amount, &bad, "/values/amount")
                .err()
                .map(|e| (e.code, e.pointer)),
            Some(("ZN-H409", Some("/values/amount".into()))),
            "{bad}"
        );
    }
}
