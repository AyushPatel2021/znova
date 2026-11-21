//! Adapter branches the engine-neutral conformance suite does not reach.

use serde_json::json;

use super::QuickJs;
use crate::batch::{Batch, Column, ColumnType, Values};
use crate::call::{Call, ColumnSpec, Expect, Limits, Output};
use crate::engine::{Bytecode, LogicEngine, LogicInstance, Source};
use crate::error::LogicCode;

fn load(text: &str) -> super::Instance {
    QuickJs
        .load(&Source::new("logic/t.ts", text), &Limits::default())
        .expect("loads")
}

fn json_call(function: &str) -> Call {
    Call::new(function, Batch::new(0), Expect::Json)
}

#[test]
fn small_calls_that_keep_memory_retire_the_runtime_before_it_runs_out() {
    let code = QuickJs
        .compile(&Source::new(
            "logic/t.ts",
            "const keep = [];\nexport function grow() { keep.push(new Uint8Array(8 << 10)); return keep.length; }\n",
        ))
        .expect("compiles");
    let small = Limits {
        memory_bytes: 4 << 20,
        ..Limits::default()
    };
    let mut logic = QuickJs.instantiate(&code, &small).expect("loads");
    let mut calls = 0;
    while !logic.poisoned() {
        assert!(calls < 1000, "never retired");
        let out = logic.call(&json_call("grow"));
        assert!(matches!(out, Ok(Output::Json(_))), "call {calls}: {out:?}");
        calls += 1;
    }
    assert!(
        calls > 100,
        "retired only near the limit, after {calls} calls"
    );
}

#[test]
fn only_exported_functions_are_callable() {
    let mut logic = load(
        "export const rate = 2;\nexport function f() { return rate; }\nfunction hidden() {}\n",
    );
    assert_eq!(logic.exports(), vec!["f".to_owned()]);
    assert_eq!(logic.call(&json_call("f")), Ok(Output::Json(json!(2))));
    for name in ["rate", "hidden", "toString", "__proto__"] {
        assert_eq!(
            logic.call(&json_call(name)).map_err(|e| e.code),
            Err(LogicCode::NotFound)
        );
    }
}

#[test]
fn thrown_values_without_a_message() {
    let mut logic = load(
        "export function empty() { throw new Error(); }\nexport function num() { throw 42; }\nexport function blank() { throw \"\"; }\n",
    );
    let empty = logic.call(&json_call("empty")).expect_err("throws");
    assert_eq!(
        (empty.code, empty.stack.first().map(|f| f.line)),
        (LogicCode::Error, Some(1))
    );
    assert!(empty.message.contains("without a message"));
    let num = logic.call(&json_call("num")).expect_err("throws");
    assert!(num.message.contains("threw a int"), "{}", num.message);
    let blank = logic.call(&json_call("blank")).expect_err("throws");
    assert!(
        blank.message.contains("threw a string"),
        "{}",
        blank.message
    );
}

#[test]
fn bytecode_of_another_engine_is_refused() {
    let foreign = Bytecode::new("other-engine", "logic/t.ts", vec![0; 8]);
    let err = QuickJs
        .instantiate(&foreign, &Limits::default())
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(LogicCode::Load));
    assert_eq!(QuickJs.name(), QuickJs::NAME);
}

#[test]
fn a_memory_limit_too_small_for_a_runtime_is_logic_memory() {
    let code = QuickJs
        .compile(&Source::new("logic/t.ts", "export function f() {}"))
        .expect("compiles");
    let tiny = Limits {
        memory_bytes: 4 << 10,
        ..Limits::default()
    };
    let err = QuickJs.instantiate(&code, &tiny).err().map(|e| e.code);
    assert_eq!(err, Some(LogicCode::Memory));
}

#[test]
fn a_module_that_throws_while_loading_is_logic_load() {
    let err = QuickJs
        .load(
            &Source::new("logic/t.ts", "throw new Error(\"at load\");\n"),
            &Limits::default(),
        )
        .err()
        .expect("fails");
    assert_eq!(
        (err.code, err.message.as_str()),
        (LogicCode::Load, "at load")
    );
}

#[test]
fn every_column_type_round_trips() {
    let mut logic = load(
        "export function echo(b) {\n  const c = b.cols;\n  return { cols: { f: c.f, i: c.i, l: c.l, b: c.b, s: c.s }, valid: { f: b.valid.f } };\n}\n",
    );
    let input = Batch::new(2)
        .with("f", Column::f64_opt([Some(1.5), None]))
        .and_then(|b| b.with("i", Column::new(Values::I32(vec![-1, i32::MAX]))))
        .and_then(|b| b.with("l", Column::new(Values::I64(vec![i64::MIN, i64::MAX]))))
        .and_then(|b| b.with("b", Column::new(Values::Bool(vec![true, false]))))
        .and_then(|b| {
            b.with(
                "s",
                Column::new(Values::Str(vec!["x".into(), String::new()])),
            )
        })
        .expect("batch");
    let spec = |name: &str, ty, nullable| ColumnSpec {
        name: name.into(),
        ty,
        nullable,
    };
    let expect = Expect::Columns(vec![
        spec("f", ColumnType::F64, true),
        spec("i", ColumnType::I32, false),
        spec("l", ColumnType::I64, false),
        spec("b", ColumnType::Bool, false),
        spec("s", ColumnType::Str, false),
    ]);
    let out = logic
        .call(&Call::new("echo", input.clone(), expect))
        .expect("echo");
    assert_eq!(out, Output::Columns(input));
}

#[test]
fn output_shape_edge_cases() {
    let mut logic = load(
        "export function arr() { return []; }\nexport function cols_num() { return { cols: 1 }; }\nexport function valid_num(b) { return { cols: { f: new Float64Array(b.length) }, valid: 1 }; }\nexport function stray_valid(b) { return { cols: { f: new Float64Array(b.length) }, valid: { g: new Uint8Array(1) } }; }\nexport function str_null(b) { return { cols: { s: [null] } }; }\nexport function str_len() { return { cols: { s: [] } }; }\nexport function not_array() { return { cols: { s: \"x\" } }; }\n",
    );
    let one = || Batch::new(1);
    let f = Expect::Columns(vec![ColumnSpec {
        name: "f".into(),
        ty: ColumnType::F64,
        nullable: true,
    }]);
    let s = Expect::Columns(vec![ColumnSpec {
        name: "s".into(),
        ty: ColumnType::Str,
        nullable: false,
    }]);
    let cases = [
        ("arr", f.clone(), "{ cols, valid? }"),
        ("cols_num", f.clone(), "{ cols, valid? }"),
        ("valid_num", f.clone(), "`valid` must be an object"),
        ("stray_valid", f.clone(), "unexpected column \"g\""),
        ("str_null", s.clone(), "not a string"),
        ("str_len", s.clone(), "has 0 rows"),
        ("not_array", s, "array of strings"),
    ];
    for (function, expect, needle) in cases {
        let err = logic
            .call(&Call::new(function, one(), expect))
            .expect_err(function);
        assert_eq!(err.code, LogicCode::Contract, "{function}");
        assert!(err.message.contains(needle), "{function}: {}", err.message);
    }
}
