//! Conformance: what logic computes and returns.

use serde_json::json;
use zn_runtime::{
    Batch, Call, Children, Column, ColumnType, Expect, IdRef, LogicCode, LogicEngine,
    LogicInstance, Output, Values, Violation, WriteOp,
};

use crate::support::{column_of, columns, f64s, fails, load, ok, qty_price, source, spec};

/// amount = qty * price over 10,000 rows, checked against Rust.
pub fn batch_sum<E: LogicEngine>(engine: &E) {
    let n = 10_000;
    let qty: Vec<f64> = (0..n).map(|i| f64::from(i % 17) + 0.5).collect();
    let price: Vec<f64> = (0..n).map(|i| f64::from(i % 101) * 1.25).collect();
    let mut logic = load(engine, "batch.js");
    let call = Call::new(
        "amount",
        qty_price(qty.clone(), price.clone()),
        columns(&[spec("amount", ColumnType::F64, false)]),
    );
    let out = column_of(&ok(&mut logic, &call), "amount");
    let expected: Vec<f64> = qty.iter().zip(&price).map(|(q, p)| q * p).collect();
    assert_eq!(out.values(), &Values::F64(expected));
    assert_eq!(out.validity(), None);
    assert_eq!(
        logic.exports(),
        vec!["amount".to_owned(), "noop".to_owned()]
    );
    assert!(logic.memory_used() > 0);
    let noop = ok(&mut logic, &Call::new("noop", Batch::new(0), Expect::Json));
    assert_eq!(noop, Output::Json(serde_json::Value::Null));
}

/// Null inputs give null outputs through the validity bitmap.
pub fn nulls<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "nulls.js");
    let qty = Column::f64_opt((0..10).map(|i| (i % 3 != 0).then_some(f64::from(i))));
    let input = Batch::new(10)
        .with("qty", qty)
        .and_then(|b| b.with("price", f64s(vec![2.0; 10])))
        .expect("batch");
    let call = Call::new(
        "amount",
        input,
        columns(&[spec("amount", ColumnType::F64, true)]),
    );
    let amount = column_of(&ok(&mut logic, &call), "amount");
    for i in 0..10 {
        assert_eq!(amount.is_valid(i), i % 3 != 0, "row {i}");
    }
    let Values::F64(values) = amount.values() else {
        panic!("f64 column")
    };
    assert_eq!(values[4], 8.0);
}

/// Strings cross as arrays with null rows; booleans as 0 and 1 with their own bitmap.
pub fn strings_and_bools<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "nulls.js");
    let names = Column::str_opt([Some("acme".to_owned()), None, Some("ünï".to_owned())]);
    let input = Batch::new(3).with("name", names).expect("batch");
    let call = Call::new(
        "label",
        input,
        columns(&[spec("label", ColumnType::Str, true)]),
    );
    let label = column_of(&ok(&mut logic, &call), "label");
    assert_eq!(
        label.values(),
        &Values::Str(vec!["ACME".into(), String::new(), "ÜNÏ".into()])
    );
    assert!(label.is_valid(0) && !label.is_valid(1) && label.is_valid(2));

    let flags = Column::bool_opt([Some(true), None, Some(false), Some(true)]);
    let input = Batch::new(4).with("flag", flags).expect("batch");
    let out = ok(&mut logic, &Call::new("flagged", input, Expect::Json));
    assert_eq!(out, Output::Json(json!(2)));
}

/// One-to-many through offsets: totals and counts per parent row, including an empty parent.
pub fn one_to_many<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "children.js");
    let lines = qty_price(vec![1.0, 2.0, 3.0, 4.0], vec![10.0, 10.0, 1.0, 0.5]);
    let children = Children::new(vec![0, 2, 2, 4], lines).expect("offsets");
    let input = Batch::new(3)
        .with("lines", Column::new(Values::Children(children)))
        .expect("batch");
    let expect = columns(&[
        spec("total", ColumnType::F64, false),
        spec("line_count", ColumnType::I32, false),
    ]);
    let out = ok(&mut logic, &Call::new("total", input, expect));
    assert_eq!(
        column_of(&out, "total").values(),
        &Values::F64(vec![30.0, 0.0, 5.0])
    );
    assert_eq!(
        column_of(&out, "line_count").values(),
        &Values::I32(vec![2, 0, 2])
    );
}

/// A constraint reports the failing rows as data, not as an exception.
pub fn constraint_violations<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "constraints.js");
    let input = Batch::new(4)
        .with("qty", f64s(vec![1.0, 0.0, 5.0, -2.0]))
        .expect("batch");
    let out = ok(
        &mut logic,
        &Call::new("qty_positive", input, Expect::Violations),
    );
    let violation = |row| Violation {
        row,
        field: Some("qty".into()),
        message: "Quantity must be positive".into(),
    };
    assert_eq!(out, Output::Violations(vec![violation(1), violation(3)]));
    let clean = Batch::new(1).with("qty", f64s(vec![1.0])).expect("batch");
    let out = ok(
        &mut logic,
        &Call::new("qty_positive", clean, Expect::Violations),
    );
    assert_eq!(out, Output::Violations(vec![]));
}

/// Actions return a write set; params carry `now`; `host.read` is a stub for now.
pub fn action_write_set<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "actions.js");
    let ids = Batch::new(2)
        .with("id", Column::new(Values::I64(vec![7, 9_007_199_254])))
        .expect("batch");
    let call = Call::new("mark_checked", ids, Expect::WriteSet)
        .params(json!({ "now": 1_700_000_000_000_i64 }));
    let Output::WriteSet(ws) = ok(&mut logic, &call) else {
        panic!("write set")
    };
    assert_eq!(ws.messages, vec!["2 orders checked".to_owned()]);
    let ids: Vec<i64> = ws
        .ops
        .iter()
        .map(|op| match op {
            WriteOp::Update { model, id, values } => {
                assert_eq!(model, "sales:order");
                assert_eq!(
                    values.get("checked_at"),
                    Some(&json!(1_700_000_000_000_i64))
                );
                match id {
                    IdRef::Id(id) => *id,
                    IdRef::Tmp(label) => panic!("stored id expected: {label}"),
                }
            }
            other => panic!("update expected: {other:?}"),
        })
        .collect();
    assert_eq!(ids, vec![7, 9_007_199_254]);

    let call = Call::new("order_with_lines", Batch::new(0), Expect::WriteSet)
        .params(json!({ "note": "n" }));
    let Output::WriteSet(ws) = ok(&mut logic, &call) else {
        panic!("write set")
    };
    let labels = ws.labels();
    assert_eq!(ws.ops.len(), 4);
    for (i, op) in ws.ops.iter().enumerate().skip(1).take(2) {
        let WriteOp::Create { values, .. } = op else {
            panic!("create expected: {op:?}")
        };
        let order = values.get("order").expect("order value");
        assert_eq!(
            labels.id(i, order, "sales:order"),
            Ok(IdRef::Tmp("order".into()))
        );
    }
    assert!(
        matches!(&ws.ops[3], WriteOp::Delete { id: IdRef::Tmp(t), .. } if t == "line1"),
        "{:?}",
        ws.ops[3]
    );
    let forward = fails(
        &mut logic,
        &Call::new("forward_label", Batch::new(0), Expect::WriteSet),
        LogicCode::Contract,
    );
    assert!(forward.message.contains("op order"), "{}", forward.message);

    let read = fails(
        &mut logic,
        &Call::new("try_read", Batch::new(0), Expect::WriteSet),
        LogicCode::Error,
    );
    assert!(
        read.message.contains("not available yet"),
        "{}",
        read.message
    );
    let bad = fails(
        &mut logic,
        &Call::new("bad_op", Batch::new(0), Expect::WriteSet),
        LogicCode::Contract,
    );
    assert!(
        bad.message.contains("create, update, delete or send_mail"),
        "{}",
        bad.message
    );
}

/// Every shape breach is `logic.contract`, and the runtime stays usable afterwards.
pub fn contract_breaches<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "contract.js");
    let input = || qty_price(vec![1.0, 2.0], vec![3.0, 4.0]);
    let amount = columns(&[spec("amount", ColumnType::F64, false)]);
    let cases = [
        ("wrong_type", amount.clone(), "Float64Array"),
        ("wrong_length", amount.clone(), "Float64Array of 2"),
        ("missing", amount.clone(), "missing column"),
        ("extra", amount.clone(), "unexpected column"),
        ("plain_array", amount.clone(), "Float64Array"),
        ("not_object", amount.clone(), "{ cols, valid? }"),
        (
            "bad_bool",
            columns(&[spec("flag", ColumnType::Bool, false)]),
            "0 or 1",
        ),
        ("bad_valid", amount.clone(), "takes no validity bitmap"),
        (
            "bad_string",
            columns(&[spec("label", ColumnType::Str, false)]),
            "not a string",
        ),
        ("stray_key", amount.clone(), "found key"),
        ("not_json", Expect::Json, "not JSON"),
        ("nothing", Expect::Json, "no JSON value"),
        ("detached", amount.clone(), "Float64Array"),
    ];
    for (function, expect, needle) in cases {
        let err = fails(
            &mut logic,
            &Call::new(function, input(), expect),
            LogicCode::Contract,
        );
        assert!(err.message.contains(needle), "{function}: {}", err.message);
    }
    let nullable = columns(&[spec("amount", ColumnType::F64, true)]);
    let err = fails(
        &mut logic,
        &Call::new("bad_valid", input(), nullable),
        LogicCode::Contract,
    );
    assert!(err.message.contains("validity bitmap"), "{}", err.message);
    let missing = fails(
        &mut logic,
        &Call::new("absent", input(), Expect::Json),
        LogicCode::NotFound,
    );
    assert!(missing.message.contains("absent"));
}

/// Output columns are copied: views keep their offset, and later changes to the array (even detaching
/// its buffer) cannot reach what the host received.
pub fn columns_are_copies<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "contract.js");
    let input = || qty_price(vec![1.0; 4], vec![1.0; 4]);
    let amount = columns(&[spec("amount", ColumnType::F64, false)]);
    let view = ok(&mut logic, &Call::new("view", input(), amount.clone()));
    assert_eq!(
        column_of(&view, "amount").values(),
        &Values::F64(vec![1.0, 7.0, 7.0, 7.0])
    );
    let kept = column_of(
        &ok(&mut logic, &Call::new("keep", input(), amount)),
        "amount",
    );
    let moved = ok(
        &mut logic,
        &Call::new("mutate_kept", Batch::new(0), Expect::Json),
    );
    assert_eq!(
        moved,
        Output::Json(json!(32)),
        "the buffer moved away from the array"
    );
    assert_eq!(kept.values(), &Values::F64(vec![3.0; 4]));
}

/// The input budget and bytecode from another engine are refused before any logic runs.
pub fn host_side_checks<E: LogicEngine>(engine: &E) {
    let limits = zn_runtime::Limits {
        input_bytes: 64,
        ..crate::support::limits()
    };
    let mut logic = engine.load(&source("batch.js"), &limits).expect("load");
    let big = qty_price(vec![1.0; 100], vec![1.0; 100]);
    let call = Call::new(
        "amount",
        big,
        columns(&[spec("amount", ColumnType::F64, false)]),
    );
    let err = fails(&mut logic, &call, LogicCode::InputBudget);
    assert!(err.message.contains("budget"), "{}", err.message);
}

/// The sales example's bundle runs as built: its inlined decimal library computes exactly.
pub fn spec_example_bundle<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "sales.js");
    let text = |values: [Option<&str>; 3]| Column::str_opt(values.map(|v| v.map(str::to_owned)));
    let input = Batch::new(3)
        .with("quantity", text([Some("2.5000"), Some("3"), None]))
        .and_then(|b| b.with("price", text([Some("19.9900"), Some("0.1"), Some("1")])))
        .expect("batch");
    let call = Call::new(
        "sales$order_line$compute$amount",
        input,
        columns(&[spec("amount", ColumnType::Str, true)]),
    );
    let amount = column_of(&ok(&mut logic, &call), "amount");
    assert_eq!(
        amount.values(),
        &Values::Str(vec!["49.98".into(), "0.30".into(), String::new()])
    );
    assert!(!amount.is_valid(2));
}
