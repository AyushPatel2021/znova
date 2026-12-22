//! Conformance: a module that tries to hang the engine thread, hook the host or exhaust host memory.

use std::time::{Duration, Instant};

use serde_json::json;
use zn_runtime::{
    Batch, Call, Children, Column, ColumnType, Expect, Limits, LogicCode, LogicEngine,
    LogicInstance, MAX_MESSAGE, MAX_NAME, Output, Source, Values,
};

use crate::support::{column_of, columns, f64s, fails, limits, load, ok, qty_price, source, spec};

fn short() -> Limits {
    Limits {
        cpu: Duration::from_millis(50),
        load_cpu: Duration::from_millis(50),
        ..limits()
    }
}

/// Fails with `logic.timeout` well before a hung thread would be noticed.
fn times_out<I: LogicInstance>(logic: &mut I, call: &Call) {
    let started = Instant::now();
    fails(logic, call, LogicCode::Timeout);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{}",
        call.function
    );
}

/// Getters and traps on errors and results run under the deadline.
pub fn hostile_getters<E: LogicEngine>(engine: &E) {
    let amount = || columns(&[spec("amount", ColumnType::F64, true)]);
    let input = || qty_price(vec![1.0; 2], vec![1.0; 2]);
    let cases = [
        Call::new("looping_message", Batch::new(0), Expect::Json),
        Call::new("looping_cols", input(), amount()),
        Call::new("looping_valid", input(), amount()),
        Call::new("looping_keys", input(), amount()),
    ];
    for call in cases {
        let mut logic = engine.load(&source("hostile.js"), &short()).expect("load");
        times_out(&mut logic, &call);
        assert!(logic.poisoned());
    }

    let looping_load = Source::new(
        "logic/throws.ts",
        "const e = new Error(\"x\");\nObject.defineProperty(e, \"message\", { get() { for (;;) {} } });\nthrow e;\nexport function f() {}\n",
    );
    let started = Instant::now();
    let err = engine.load(&looping_load, &short()).err().map(|e| e.code);
    assert_eq!(err, Some(LogicCode::Timeout));
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// Setters planted on `Object.prototype` and `Array.prototype`, and a replaced `Object.freeze`, are refused
/// by the frozen realm and never run in host code: loading succeeds, input is built, the global object is
/// still frozen.
pub fn prototype_setters<E: LogicEngine>(engine: &E) {
    let mut logic = engine
        .load(&source("setters.js"), &short())
        .expect("loads despite the traps");
    assert_eq!(
        ok(
            &mut logic,
            &Call::new("refused_patches", Batch::new(0), Expect::Json)
        ),
        Output::Json(json!(11)),
        "every patch is refused"
    );
    let names = Column::str_opt([Some("a".to_owned()), None, Some("c".to_owned())]);
    let input = Batch::new(1).with("name", Column::str_opt([Some("first".to_owned())]));
    let call = Call::new(
        "first_label",
        input.expect("batch"),
        columns(&[spec("label", ColumnType::Str, false)]),
    );
    let out = ok(&mut logic, &call);
    assert_eq!(
        column_of(&out, "label").values(),
        &Values::Str(vec!["first".into()])
    );

    let lines = Batch::new(3).with("name", names).expect("batch");
    let kids = Children::new(vec![0, 1, 3], lines).expect("offsets");
    let input = Batch::new(2)
        .with("lines", Column::new(Values::Children(kids)))
        .expect("batch");
    assert_eq!(
        ok(&mut logic, &Call::new("line_count", input, Expect::Json)),
        Output::Json(json!(3))
    );
    fails(
        &mut logic,
        &Call::new("set_global", Batch::new(0), Expect::Json),
        LogicCode::Error,
    );
}

/// Results are read through Proxy traps and odd buffers, and still checked; Proxy columns are refused.
pub fn odd_results<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "hostile.js");
    let input = || qty_price(vec![1.0; 3], vec![1.0; 3]);
    let amount = || columns(&[spec("amount", ColumnType::F64, false)]);
    let out = ok(&mut logic, &Call::new("proxy_result", input(), amount()));
    assert_eq!(
        column_of(&out, "amount").values(),
        &Values::F64(vec![2.0; 3])
    );
    let out = ok(&mut logic, &Call::new("resizable", input(), amount()));
    assert_eq!(
        column_of(&out, "amount").values(),
        &Values::F64(vec![4.0; 3])
    );
    // A string column must be a real array: a Proxy is refused before any of its traps runs.
    for function in ["proxy_strings", "looping_strings"] {
        let label = columns(&[spec("label", ColumnType::Str, false)]);
        let started = Instant::now();
        let err = fails(
            &mut logic,
            &Call::new(function, input(), label),
            LogicCode::Contract,
        );
        assert!(err.message.contains("array of strings"), "{}", err.message);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
    let err = fails(
        &mut logic,
        &Call::new("cyclic", input(), Expect::Json),
        LogicCode::Contract,
    );
    assert!(err.message.contains("not JSON"), "{}", err.message);
    // The first unexpected column met is reported; reading stops there.
    let err = fails(
        &mut logic,
        &Call::new("extra_columns", input(), amount()),
        LogicCode::Contract,
    );
    assert!(
        err.message.contains("unexpected column \"zz\""),
        "{}",
        err.message
    );
    // A column over a detached buffer is refused, and the runtime keeps working.
    let err = fails(
        &mut logic,
        &Call::new("detached", input(), amount()),
        LogicCode::Contract,
    );
    assert!(err.message.contains("Float64Array"), "{}", err.message);
    let out = ok(&mut logic, &Call::new("resizable", input(), amount()));
    assert_eq!(
        column_of(&out, "amount").values(),
        &Values::F64(vec![4.0; 3])
    );
}

/// A field may be named like an `Object.prototype` member; presence means an own property.
pub fn prototype_named_fields<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "hostile.js");
    let input = Batch::new(2)
        .with("constructor", f64s(vec![1.0, 2.0]))
        .expect("batch");
    let expect = || columns(&[spec("constructor", ColumnType::F64, false)]);
    let out = ok(&mut logic, &Call::new("constructor_field", input, expect()));
    assert_eq!(
        column_of(&out, "constructor").values(),
        &Values::F64(vec![1.0, 2.0])
    );
    let err = fails(
        &mut logic,
        &Call::new("no_constructor", Batch::new(2), expect()),
        LogicCode::Contract,
    );
    assert!(err.message.contains("missing column"), "{}", err.message);
}

/// What is copied out of the engine is capped, whatever the engine holds.
pub fn output_budget<E: LogicEngine>(engine: &E) {
    let small = Limits {
        output_bytes: 1 << 20,
        ..limits()
    };
    let mut logic = engine.load(&source("hostile.js"), &small).expect("load");
    let rows = 64;
    let input = Batch::new(rows)
        .with("qty", f64s(vec![1.0; rows]))
        .expect("batch");
    let label = columns(&[spec("label", ColumnType::Str, false)]);
    let err = fails(
        &mut logic,
        &Call::new("repeated_string", input, label),
        LogicCode::Contract,
    );
    assert!(err.message.contains("output budget"), "{}", err.message);
    // A huge JSON text, a short one of many tiny values (the parsed value counts), a huge key.
    let amount = || columns(&[spec("amount", ColumnType::F64, false)]);
    for (function, expect) in [
        ("big_json", Expect::Json),
        ("tiny_values", Expect::Json),
        ("long_key", amount()),
    ] {
        let err = fails(
            &mut logic,
            &Call::new(function, Batch::new(0), expect),
            LogicCode::Contract,
        );
        assert!(
            err.message.contains("output budget"),
            "{function}: {}",
            err.message
        );
    }
    assert!(!logic.poisoned());
}

/// Running out of memory cannot be caught by logic: the call fails with `logic.memory` however the
/// logic wraps it, and the runtime it left full is retired.
pub fn out_of_memory_is_not_catchable<E: LogicEngine>(engine: &E) {
    let small = Limits {
        memory_bytes: 16 << 20,
        ..limits()
    };
    let mut logic = engine.load(&source("hostile.js"), &small).expect("load");
    fails(
        &mut logic,
        &Call::new("hoard", Batch::new(0), Expect::Json),
        LogicCode::Memory,
    );
    assert!(
        logic.poisoned(),
        "a runtime left at its memory limit is not reused"
    );
}

/// A deadline longer than the maximum is clamped to it.
pub fn deadline_is_clamped<E: LogicEngine>(engine: &E) {
    let capped = Limits {
        max_cpu: Duration::from_millis(50),
        ..limits()
    };
    let mut logic = engine
        .load(
            &source("limits.js"),
            &Limits {
                cpu: Duration::from_millis(50),
                ..capped
            },
        )
        .expect("load");
    times_out(
        &mut logic,
        &Call::new("spin", Batch::new(0), Expect::Json).cpu(Duration::MAX),
    );
    let zero = Limits {
        memory_bytes: 0,
        ..limits()
    };
    let err = engine
        .load(&source("limits.js"), &zero)
        .err()
        .map(|e| e.code);
    assert_eq!(
        err,
        Some(LogicCode::Input),
        "a zero limit would mean no limit"
    );
}

/// A huge error message and a huge function name in the stack come out capped.
pub fn long_error_text<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "hostile.js");
    let err = fails(
        &mut logic,
        &Call::new("long_message", Batch::new(0), Expect::Json),
        LogicCode::Error,
    );
    assert_eq!(err.message.len(), MAX_MESSAGE);
    assert!(err.message.starts_with("mmm") && err.message.ends_with("..."));
    let err = fails(
        &mut logic,
        &Call::new("long_name", Batch::new(0), Expect::Json),
        LogicCode::Error,
    );
    assert_eq!(err.message, "deep");
    let top = err.stack.first().expect("the throwing frame");
    let function = top.function.as_deref().unwrap_or_default();
    assert!(
        function.len() <= MAX_NAME && function.starts_with("fff") && function.ends_with("..."),
        "{function}"
    );
    assert_eq!(top.file, "logic/hostile.js");
}
