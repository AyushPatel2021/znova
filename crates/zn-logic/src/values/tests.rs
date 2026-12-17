use serde_json::json;
use zn_engine::manifest::EnumValue;

use super::*;

fn ok<T, E: std::fmt::Debug>(r: Result<T, E>) -> T {
    r.unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn stored_values_cross_in_their_encoding() {
    let text = ok(column(
        Encoding::Decimal,
        &[Some(Value::Decimal("1.50".into())), None],
    ));
    assert_eq!(
        text.values(),
        &Values::Str(vec!["1.50".into(), String::new()])
    );
    assert!(text.is_valid(0) && !text.is_valid(1));
    let json = ok(column(
        Encoding::JsonText,
        &[Some(Value::Json(json!({"a": 1})))],
    ));
    assert_eq!(json.values(), &Values::Str(vec!["{\"a\":1}".into()]));
    let flags = ok(column(Encoding::Bool, &[Some(Value::Bool(true))]));
    assert_eq!(flags.values(), &Values::Bool(vec![true]));
    let ints = ok(column(Encoding::Int64, &[Some(Value::Int(7))]));
    assert_eq!(ints.values(), &Values::I64(vec![7]));
    let days = ok(column(
        Encoding::Days,
        &[Some(Value::Date("1970-01-02".into()))],
    ));
    assert_eq!(days.values(), &Values::I32(vec![1]));
    let ms = ok(column(
        Encoding::EpochMillis,
        &[Some(Value::Timestamp("1970-01-01T00:00:01.5Z".into()))],
    ));
    assert_eq!(ms.values(), &Values::F64(vec![1500.0]));
    let text = ok(column(Encoding::Text, &[Some(Value::Text("a".into()))]));
    assert_eq!(text.values(), &Values::Str(vec!["a".into()]));
}

#[test]
fn values_of_the_wrong_kind_or_form_do_not_cross() {
    for (encoding, value) in [
        (Encoding::Text, Value::Int(1)),
        (Encoding::JsonText, Value::Int(1)),
        (Encoding::Bool, Value::Int(1)),
        (Encoding::Int64, Value::Bool(true)),
        (Encoding::Days, Value::Date("someday".into())),
        (Encoding::Days, Value::Int(1)),
        (Encoding::EpochMillis, Value::Timestamp("later".into())),
        (Encoding::EpochMillis, Value::Int(1)),
    ] {
        assert!(
            column(encoding, &[Some(value.clone())]).is_err(),
            "{encoding:?} {value:?}"
        );
    }
    assert!(column(Encoding::Nested, &[]).is_err());
    assert!(column(Encoding::Unavailable, &[]).is_err());
    assert_eq!(encoding_of(None, "id"), Encoding::Int64);
    assert_eq!(encoding_of(None, "tenant_id"), Encoding::Unavailable);
    assert_eq!(encoding_of(Some(&FieldKind::Date), "x"), Encoding::Days);
}

#[test]
fn specs_follow_the_kind() {
    let money = spec(
        "total",
        &FieldKind::Money {
            currency: "c".into(),
        },
        false,
    );
    assert_eq!(
        money.map(|s| (s.ty, s.nullable)),
        Some((ColumnType::Str, true))
    );
    assert_eq!(
        spec("d", &FieldKind::Date, true).map(|s| s.ty),
        Some(ColumnType::I32)
    );
    assert_eq!(
        spec("t", &FieldKind::Datetime, true).map(|s| s.ty),
        Some(ColumnType::F64)
    );
    assert_eq!(
        spec("b", &FieldKind::Bool, true).map(|s| s.ty),
        Some(ColumnType::Bool)
    );
    assert_eq!(
        spec("i", &FieldKind::Int, true).map(|s| s.ty),
        Some(ColumnType::I64)
    );
    let many = FieldKind::RefMany {
        target: "a:b".into(),
    };
    assert_eq!(spec("m", &many, false), None);
}

#[test]
fn returned_values_are_checked_like_an_api_write() {
    let dec = FieldKind::Decimal {
        precision: 5,
        scale: 2,
    };
    let col = Column::str_opt([
        Some("123.45".to_owned()),
        Some("1.234".to_owned()),
        Some("1234.5".to_owned()),
        Some("1e3".to_owned()),
        None,
        Some("0.5".to_owned()),
    ]);
    assert_eq!(
        read(&dec, &col, 0),
        Ok(Some(Value::Decimal("123.45".into())))
    );
    assert!(read(&dec, &col, 1).is_err(), "scale");
    assert!(read(&dec, &col, 2).is_err(), "precision");
    assert!(read(&dec, &col, 3).is_err(), "form");
    assert_eq!(read(&dec, &col, 4), Ok(None));
    assert_eq!(read(&dec, &col, 5), Ok(Some(Value::Decimal("0.5".into()))));
    let money = FieldKind::Money {
        currency: "c".into(),
    };
    assert_eq!(
        read(&money, &col, 2),
        Ok(Some(Value::Decimal("1234.5".into())))
    );

    let short = FieldKind::String { max: Some(3) };
    let words = Column::str_opt([
        Some("abc".to_owned()),
        Some("abcd".to_owned()),
        Some("a\0".to_owned()),
    ]);
    assert_eq!(read(&short, &words, 0), Ok(Some(Value::Text("abc".into()))));
    assert!(read(&short, &words, 1).is_err());
    assert!(read(&short, &words, 2).is_err());
    assert!(read(&FieldKind::Text, &words, 2).is_err());
    assert_eq!(
        read(&FieldKind::Email, &words, 1),
        Ok(Some(Value::Text("abcd".into())))
    );
    let state = FieldKind::Enum {
        values: vec![EnumValue {
            key: "abc".into(),
            label: "A".into(),
        }],
    };
    assert!(read(&state, &words, 0).is_ok());
    assert!(read(&state, &words, 1).is_err());
    let json_col = Column::str_opt([Some("{\"a\":1}".to_owned()), Some("{".to_owned())]);
    assert_eq!(
        read(&FieldKind::Json, &json_col, 0),
        Ok(Some(Value::Json(json!({"a": 1}))))
    );
    assert!(read(&FieldKind::Json, &json_col, 1).is_err());
    assert!(read(&FieldKind::Bool, &json_col, 0).is_err());

    let days = Column::i32_opt([Some(1), Some(i32::MAX)]);
    assert_eq!(
        read(&FieldKind::Date, &days, 0),
        Ok(Some(Value::Date("1970-01-02".into())))
    );
    assert!(read(&FieldKind::Date, &days, 1).is_err());
    let ms = Column::f64_opt([Some(1500.0), Some(f64::NAN)]);
    assert_eq!(
        read(&FieldKind::Datetime, &ms, 0),
        Ok(Some(Value::Timestamp("1970-01-01T00:00:01.5Z".into())))
    );
    assert!(read(&FieldKind::Datetime, &ms, 1).is_err());
    let flags = Column::bool_opt([Some(true)]);
    assert_eq!(
        read(&FieldKind::Bool, &flags, 0),
        Ok(Some(Value::Bool(true)))
    );
    let ints = Column::i64_opt([Some(4), Some(0)]);
    assert_eq!(read(&FieldKind::Int, &ints, 0), Ok(Some(Value::Int(4))));
    let reference = FieldKind::Ref {
        target: "a:b".into(),
        on_delete: zn_engine::manifest::OnDelete::default(),
    };
    assert_eq!(read(&reference, &ints, 0), Ok(Some(Value::Int(4))));
    assert!(read(&reference, &ints, 1).is_err(), "0 is no record id");
    let nul = Column::str_opt([
        Some("{\"a\":[\"\\u0000\"]}".to_owned()),
        Some("{\"\\u0000\":1}".to_owned()),
        Some("\"\\\\u0000\"".to_owned()),
    ]);
    assert!(read(&FieldKind::Json, &nul, 0).is_err());
    assert!(read(&FieldKind::Json, &nul, 1).is_err(), "in a key too");
    assert_eq!(
        read(&FieldKind::Json, &nul, 2),
        Ok(Some(Value::Json(json!("\\u0000")))),
        "a backslash before u0000 is no NUL"
    );
    assert!(
        read(&FieldKind::Date, &ints, 0).is_err(),
        "wrong column type"
    );
}

#[test]
fn decimals_compare_by_value() {
    let d = |s: &str| Some(Value::Decimal(s.into()));
    assert!(same(d("1.50").as_ref(), d("1.5").as_ref()));
    assert!(same(d("2.00").as_ref(), d("2").as_ref()));
    assert!(same(d("-0.0").as_ref(), d("0").as_ref()));
    assert!(!same(d("1.5").as_ref(), d("1.05").as_ref()));
    assert!(!same(d("-1").as_ref(), d("1").as_ref()));
    assert!(same(None, None));
    assert!(!same(d("1").as_ref(), None));
    assert!(same(Some(&Value::Int(1)), Some(&Value::Int(1))));
}

#[test]
fn batch_bytes_are_what_the_engine_measures_of_each_value() {
    let cases: Vec<(Encoding, Vec<Option<Value>>)> = vec![
        (
            Encoding::Text,
            vec![
                Some(Value::Text("héllo".into())),
                None,
                Some(Value::Text(String::new())),
            ],
        ),
        (
            Encoding::Decimal,
            vec![Some(Value::Decimal("-12.50".into())), None],
        ),
        (
            Encoding::JsonText,
            vec![Some(Value::Json(json!({"a": [1, "x\n"], "b": null}))), None],
        ),
        (Encoding::Bool, vec![Some(Value::Bool(true)), None]),
        (Encoding::Int64, vec![Some(Value::Int(-7)), None]),
        (
            Encoding::Days,
            vec![Some(Value::Date("2026-12-17".into())), None],
        ),
        (
            Encoding::EpochMillis,
            vec![Some(Value::Timestamp("2026-12-17T10:00:00Z".into())), None],
        ),
    ];
    for (encoding, values) in cases {
        let built = ok(column(encoding, &values));
        let mut batch = zn_runtime::Batch::new(values.len());
        ok(batch.push("c", built));
        let counted: u64 = values
            .iter()
            .map(|v| batch_bytes(encoding, v.as_ref()))
            .sum();
        // The name and the validity bitmap are counted only once the batch is built.
        let extra = 1 + zn_runtime::bitmap_len(values.len()) as u64;
        assert_eq!(
            counted + extra,
            batch.byte_size() as u64,
            "{encoding:?}: every value counted as the engine measures it"
        );
    }
    assert_eq!(batch_bytes(Encoding::Nested, None), 0);
    assert_eq!(batch_bytes(Encoding::Unavailable, Some(&Value::Int(1))), 0);
    assert_eq!(
        batch_bytes(Encoding::Text, Some(&Value::Int(1))),
        16,
        "a value that does not cross counts as a null (refused when the column is built)"
    );
}
