use serde_json::json;
use zn_engine::manifest::EnumValue;

use super::*;

fn ok(kind: &FieldKind, json: &Json) -> Option<Value> {
    column(kind, json).unwrap_or_else(|e| panic!("{json}: {e}"))
}

fn bad(kind: &FieldKind, json: &Json) -> String {
    match column(kind, json) {
        Ok(v) => panic!("{json} passed as {v:?}"),
        Err(e) => e,
    }
}

#[test]
fn snake_case_names() {
    for good in ["a", "eur", "unit_2", "x_"] {
        assert!(snake(good), "{good}");
    }
    for wrong in ["", "Eur", "2x", "_a", "a-b", "a.b", "é"] {
        assert!(!snake(wrong), "{wrong}");
    }
}

#[test]
fn key_refs_name_a_module_and_a_key() {
    assert_eq!(
        key_ref(&json!({"$key": "base.eur"})),
        Ok(KeyRef {
            module: "base".into(),
            key: "eur".into()
        })
    );
    for wrong in [
        json!("base.eur"),
        json!({"$key": "eur"}),
        json!({"$key": "base.eur.x"}),
        json!({"$key": "Base.eur"}),
        json!({"$key": 1}),
        json!({"$key": "base.eur", "x": 1}),
        json!({}),
    ] {
        assert!(key_ref(&wrong).is_err(), "{wrong}");
    }
}

#[test]
fn references_must_name_this_module_or_a_dependency() {
    let one = FieldKind::Ref {
        target: "base:currency".into(),
        on_delete: zn_engine::manifest::OnDelete::Restrict,
    };
    let many = FieldKind::RefMany {
        target: "base:currency".into(),
    };
    let r = |m: &str, k: &str| KeyRef {
        module: m.into(),
        key: k.into(),
    };
    let seen = ["shop", "base"];
    assert_eq!(
        shipped(&one, &json!({"$key": "base.eur"}), &seen),
        Ok(Shipped::Ref(Some(r("base", "eur"))))
    );
    assert_eq!(shipped(&one, &Json::Null, &seen), Ok(Shipped::Ref(None)));
    assert!(
        shipped(&one, &json!({"$key": "other.eur"}), &seen)
            .is_err_and(|e| e.contains("names neither"))
    );
    assert_eq!(
        shipped(
            &many,
            &json!([{"$key": "base.eur"}, {"$key": "shop.x"}]),
            &seen
        ),
        Ok(Shipped::Links(vec![r("base", "eur"), r("shop", "x")]))
    );
    assert_eq!(
        shipped(&many, &Json::Null, &seen),
        Ok(Shipped::Links(vec![]))
    );
    assert!(shipped(&many, &json!({"$key": "base.eur"}), &seen).is_err());
    assert!(shipped(&many, &json!([{"$key": "zzz.eur"}]), &seen).is_err());
    assert_eq!(
        shipped(&FieldKind::Bool, &json!(true), &seen),
        Ok(Shipped::Column(Some(Value::Bool(true))))
    );
}

#[test]
fn text_kinds_check_length_and_nul() {
    let s = FieldKind::String { max: Some(3) };
    assert_eq!(ok(&s, &json!("été")), Some(Value::Text("été".into())));
    assert!(bad(&s, &json!("four")).contains("longer than 3"));
    assert!(bad(&s, &json!("a\u{0}")).contains("NUL"));
    assert!(bad(&FieldKind::Text, &json!(1)).contains("string"));
    assert_eq!(
        ok(&FieldKind::Email, &json!("a@b")),
        Some(Value::Text("a@b".into()))
    );
    assert_eq!(ok(&s, &Json::Null), None);
    let e = FieldKind::Enum {
        values: vec![EnumValue {
            key: "ltr".into(),
            label: "Left to right".into(),
        }],
    };
    assert_eq!(ok(&e, &json!("ltr")), Some(Value::Text("ltr".into())));
    assert!(bad(&e, &json!("rtl")).contains("one of ltr"));
}

#[test]
fn numbers_and_booleans() {
    assert_eq!(
        ok(&FieldKind::Bool, &json!(false)),
        Some(Value::Bool(false))
    );
    assert!(bad(&FieldKind::Bool, &json!("true")).contains("true or false"));
    assert_eq!(ok(&FieldKind::Int, &json!(-3)), Some(Value::Int(-3)));
    assert_eq!(
        ok(&FieldKind::Int, &json!(9_007_199_254_740_991_i64)),
        Some(Value::Int(9_007_199_254_740_991))
    );
    for wrong in [json!(9_007_199_254_740_992_i64), json!(1.5), json!("1")] {
        assert!(
            bad(&FieldKind::Int, &wrong).contains("whole number"),
            "{wrong}"
        );
    }
}

#[test]
fn decimals_fit_their_digits() {
    let d = FieldKind::Decimal {
        precision: 6,
        scale: 2,
    };
    for good in ["0", "-0.5", "1234.56", "1", "0.10"] {
        assert_eq!(
            ok(&d, &json!(good)),
            Some(Value::Decimal(good.into())),
            "{good}"
        );
    }
    for wrong in ["12345", "1.234", "01", "1.", ".5", "1e3", "+1", "", "-"] {
        assert!(column(&d, &json!(wrong)).is_err(), "{wrong}");
    }
    assert!(bad(&d, &json!(1.5)).contains("decimal string"));
    let tight = FieldKind::Decimal {
        precision: 4,
        scale: 4,
    };
    assert!(
        column(&tight, &json!("0.5")).is_ok(),
        "a lone 0 counts no digit"
    );
    let money = FieldKind::Money {
        currency: "currency".into(),
    };
    assert!(column(&money, &json!("123456789.123")).is_ok());
    assert!(column(&money, &json!("1,5")).is_err());
}

#[test]
fn dates_and_instants() {
    assert_eq!(
        ok(&FieldKind::Date, &json!("2024-02-29")),
        Some(Value::Date("2024-02-29".into()))
    );
    for wrong in ["2023-02-29", "2024-2-01", "20240201", "2024-02-01T00:00Z"] {
        assert!(column(&FieldKind::Date, &json!(wrong)).is_err(), "{wrong}");
    }
    let at = |s: &str| ok(&FieldKind::Datetime, &json!(s));
    let utc = Some(Value::Timestamp("2026-01-31T09:30:00Z".into()));
    assert_eq!(at("2026-01-31T09:30:00Z"), utc);
    assert_eq!(at("2026-01-31T09:30Z"), utc);
    assert_eq!(at("2026-01-31T10:30:00+01:00"), utc);
    assert_eq!(at("2026-01-31T05:00:00-04:30"), utc);
    assert_eq!(
        at("2026-01-31T09:30:00.250Z"),
        Some(Value::Timestamp("2026-01-31T09:30:00.25Z".into()))
    );
    for wrong in [
        "2026-01-31",
        "2026-01-31T09:30:00",
        "2026-01-31T09:30:00+1:00",
        "2026-01-31T09:30:00+24:00",
        "2026-01-31T25:30:00Z",
        "2026-01-31 09:30:00Z",
        "x",
    ] {
        assert!(
            column(&FieldKind::Datetime, &json!(wrong)).is_err(),
            "{wrong}"
        );
    }
}

#[test]
fn json_and_non_column_kinds() {
    let value = json!({"a": [1, "b"]});
    assert_eq!(
        ok(&FieldKind::Json, &value),
        Some(Value::Json(value.clone()))
    );
    assert!(bad(&FieldKind::Json, &json!({"k\u{0}": 1})).contains("NUL"));
    assert!(bad(&FieldKind::Json, &json!(["\u{0}"])).contains("NUL"));
    let children = FieldKind::Children {
        target: "a:b".into(),
        inverse: "c".into(),
    };
    assert!(bad(&children, &json!([])).contains("not written by data files"));
    let file = FieldKind::File {
        max_bytes: None,
        mime: vec![],
        encodings: zn_engine::manifest::Unbuilt::default(),
    };
    assert!(bad(&file, &json!({})).contains("not written by data files"));
    let one = FieldKind::Ref {
        target: "a:b".into(),
        on_delete: zn_engine::manifest::OnDelete::Restrict,
    };
    assert!(bad(&one, &json!(1)).contains("not a column value"));
}
