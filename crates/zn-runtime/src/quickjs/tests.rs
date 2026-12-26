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

/// 4 KiB fails while the context is made (`Context::custom`), before the realm is built; a limit that
/// fails inside the realm build is the 192 KiB test below.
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

fn f64_spec(name: &str) -> ColumnSpec {
    ColumnSpec {
        name: name.into(),
        ty: ColumnType::F64,
        nullable: false,
    }
}

#[test]
fn a_detached_column_buffer_is_refused_and_leaves_no_pending_exception() {
    let runtime = rquickjs::Runtime::new().expect("runtime");
    let context = rquickjs::Context::full(&runtime).expect("context");
    context.with(|ctx| {
        let value: rquickjs::Value = ctx
            .eval("const a = new Float64Array(2); a.buffer.transfer(); ({ cols: { f: a } })")
            .expect("evaluates");
        let mut reader = super::from_js::Reader {
            ctx: &ctx,
            rows: 2,
            budget: 1 << 20,
            uncatchable: &std::cell::Cell::new(false),
        };
        let err = reader
            .output(value, &Expect::Columns(vec![f64_spec("f")]))
            .expect_err("detached");
        assert_eq!(err.code, LogicCode::Contract);
        assert!(err.message.contains("Float64Array of 2"), "{}", err.message);
        assert!(!ctx.has_exception(), "the engine's TypeError is pending");
    });
}

#[test]
fn empty_typed_columns_fit_zero_rows() {
    let mut logic = load(
        "export function empty() { return { cols: { f: new Float64Array(0), b: new Uint8Array(0) } }; }\n",
    );
    let expect = Expect::Columns(vec![
        f64_spec("f"),
        ColumnSpec {
            name: "b".into(),
            ty: ColumnType::Bool,
            nullable: false,
        },
    ]);
    let out = logic.call(&Call::new("empty", Batch::new(0), expect));
    let want = Batch::new(0)
        .with("f", Column::new(Values::F64(Vec::new())))
        .and_then(|b| b.with("b", Column::new(Values::Bool(Vec::new()))))
        .expect("batch");
    assert_eq!(out, Ok(Output::Columns(want)));
}

#[test]
fn error_text_is_capped_while_read_and_made_valid_utf8() {
    use crate::error::{MAX_MESSAGE, MAX_STACK};

    let runtime = rquickjs::Runtime::new().expect("runtime");
    let context = rquickjs::Context::full(&runtime).expect("context");
    context.with(|ctx| {
        let error: rquickjs::Exception = ctx
            .eval("const e = new Error('x\\uD800y'); e.stack = 'at f (a.js:1:1)\\n'.repeat(1 << 16); e")
            .expect("evaluates");
        let stack = super::errors::text_of(&error, "stack", MAX_STACK).expect("a stack");
        assert!(
            stack.len() <= MAX_STACK && stack.ends_with("..."),
            "{}",
            stack.len()
        );
        let message = super::errors::text_of(&error, "message", MAX_MESSAGE);
        assert_eq!(message.as_deref(), Some("x\u{FFFD}\u{FFFD}\u{FFFD}y"));
        assert_eq!(super::errors::text_of(&error, "absent", MAX_MESSAGE), None);
    });
}

#[test]
fn unpaired_surrogates_never_reach_rust_strings() {
    let mut logic = load(
        "export function column() { return { cols: { s: ['\\uD800'] } }; }\nexport function key() { return { cols: { ['\\uDC00']: 1 } }; }\nexport function message() { throw new Error('bad \\uD800'); }\nexport function thrown() { throw '\\uD800'; }\nexport function json() { return { s: 'a\\uD800' }; }\n",
    );
    let s = || {
        Expect::Columns(vec![ColumnSpec {
            name: "s".into(),
            ty: ColumnType::Str,
            nullable: false,
        }])
    };
    for function in ["column", "key"] {
        let err = logic
            .call(&Call::new(function, Batch::new(1), s()))
            .expect_err(function);
        assert_eq!(err.code, LogicCode::Contract, "{function}");
        assert!(
            err.message.contains("unpaired surrogate"),
            "{function}: {}",
            err.message
        );
    }
    let err = logic.call(&json_call("message")).expect_err("throws");
    assert_eq!(err.message, "bad \u{FFFD}\u{FFFD}\u{FFFD}");
    let err = logic.call(&json_call("thrown")).expect_err("throws");
    assert_eq!(err.message, "\u{FFFD}\u{FFFD}\u{FFFD}");
    // JSON.stringify writes a lone surrogate as the escape `\ud800`, which the JSON parser refuses.
    let err = logic.call(&json_call("json")).expect_err("refused");
    assert_eq!(err.code, LogicCode::Contract);
    assert!(err.message.contains("not JSON"), "{}", err.message);
}

#[test]
fn loading_has_its_own_deadline_and_calls_keep_theirs() {
    // Loading spins far past `cpu` but well inside `load_cpu`; the same spin in a call times out.
    let text = "function spin() { let n = 0; for (let i = 0; i < 2000000; i++) n += i; return n; }\nconst loaded = spin();\nexport function f() { return spin() + loaded; }\n";
    let code = QuickJs
        .compile(&Source::new("logic/t.ts", text))
        .expect("compiles");
    let limits = Limits {
        cpu: std::time::Duration::from_micros(1),
        ..Limits::default()
    };
    let mut logic = QuickJs.instantiate(&code, &limits).expect("loads");
    assert_eq!(
        logic.call(&json_call("f")).map_err(|e| e.code),
        Err(LogicCode::Timeout)
    );
    let short_load = Limits {
        load_cpu: std::time::Duration::from_micros(1),
        ..Limits::default()
    };
    let err = QuickJs
        .instantiate(&code, &short_load)
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(LogicCode::Timeout));
}

#[test]
fn a_runtime_the_host_cannot_allocate_is_unavailable_not_logic_memory() {
    // Before any limit applies, an allocation failure is the host's state: a caller may retry.
    let host = super::host_failed(&rquickjs::Error::Allocation);
    assert_eq!(host.code, LogicCode::Unavailable);
    // Under the runtime's own limit it stays the module's `logic.memory`.
    let limited = super::load_failed(&rquickjs::Error::Allocation);
    assert_eq!(limited.code, LogicCode::Memory);
}

#[test]
fn a_memory_limit_too_small_for_the_frozen_realm_is_logic_memory() {
    let code = QuickJs
        .compile(&Source::new(
            "logic/t.ts",
            "export function f() { return 1; }\n",
        ))
        .expect("compiles");
    // The context fits in this limit; the realm's freeze, which realizes every built-in method, does not.
    let tiny = Limits {
        memory_bytes: 192 << 10,
        ..Limits::default()
    };
    let err = QuickJs.instantiate(&code, &tiny).err();
    assert_eq!(
        err.as_ref().map(|e| (e.code, e.message.as_str())),
        Some((LogicCode::Memory, "the logic ran out of its memory limit")),
        "{err:?}"
    );
}

#[test]
fn a_realm_not_built_in_time_is_unavailable() {
    use std::rc::Rc;

    let runtime = rquickjs::Runtime::new().expect("runtime");
    let guard = Rc::new(super::Guard::default());
    let handler = Rc::clone(&guard);
    runtime.set_interrupt_handler(Some(Box::new(move || handler.expired())));
    let context = rquickjs::Context::custom::<super::Intrinsics>(&runtime).expect("context");
    let host = Rc::new(super::HostState::default());
    let realm = super::realm::code().expect("the realm compiles");
    let err = context
        .with(|ctx| super::build_realm(&ctx, &host, realm, &guard, std::time::Duration::ZERO));
    assert_eq!(
        err.map_err(|e| (e.code, e.message)),
        Err((
            LogicCode::Unavailable,
            "the host could not build the logic realm in time".to_owned()
        ))
    );
}

/// What `realm_failed` makes of a value thrown while the realm is built, from `throw` in `text`.
fn realm_failure(text: &'static str) -> (LogicCode, String) {
    use rquickjs::CatchResultExt;

    let runtime = rquickjs::Runtime::new().expect("runtime");
    let context = rquickjs::Context::full(&runtime).expect("context");
    context.with(|ctx| {
        let caught = ctx
            .eval::<(), _>(text)
            .catch(&ctx)
            .expect_err("the script throws");
        let error = super::realm_failed(&ctx, caught);
        (error.code, error.message)
    })
}

#[test]
fn a_realm_build_that_throws_a_value_ran_out_of_memory() {
    // An engine out of memory cannot build its error, so it throws null.
    assert_eq!(
        realm_failure("throw null"),
        (
            LogicCode::Memory,
            "the logic ran out of its memory limit".to_owned()
        )
    );
}

#[test]
fn a_realm_build_that_throws_an_error_is_unavailable() {
    assert_eq!(
        realm_failure("throw new Error('the realm could not be frozen')"),
        (
            LogicCode::Unavailable,
            "the realm could not be frozen".to_owned()
        )
    );
}

/// What `classify` makes of the value `text` throws, and whether it flagged an uncatchable error. The
/// full context has `InternalError`, whose instances QuickJS-ng makes uncatchable like its own.
fn classified(text: &'static str) -> (LogicCode, String, bool) {
    use rquickjs::CatchResultExt;

    let runtime = rquickjs::Runtime::new().expect("runtime");
    let context = rquickjs::Context::full(&runtime).expect("context");
    context.with(|ctx| {
        let caught = ctx
            .eval::<(), _>(text)
            .catch(&ctx)
            .expect_err("the script throws");
        let uncatchable = std::cell::Cell::new(false);
        let error = super::errors::classify(&ctx, caught, LogicCode::Error, &uncatchable);
        assert!(!ctx.has_exception(), "nothing stays pending");
        (error.code, error.message, uncatchable.get())
    })
}

#[test]
fn every_engine_out_of_memory_message_is_logic_memory() {
    let memory = "the logic ran out of its memory limit".to_owned();
    for text in [
        "throw new InternalError('out of memory')",
        "throw new InternalError('out of memory in regexp execution')",
    ] {
        assert_eq!(
            classified(text),
            (LogicCode::Memory, memory.clone(), true),
            "{text}"
        );
    }
}

#[test]
fn an_error_logic_throws_with_the_engine_message_is_not_logic_memory() {
    assert_eq!(
        classified("throw new Error('out of memory')"),
        (LogicCode::Error, "out of memory".to_owned(), false)
    );
    let mut logic = load("export function f() { throw new Error('out of memory'); }\n");
    let err = logic.call(&json_call("f")).expect_err("throws");
    assert_eq!(
        (err.code, err.message.as_str()),
        (LogicCode::Error, "out of memory")
    );
    assert!(!logic.poisoned(), "a catchable error keeps the runtime");
}

#[test]
fn any_uncatchable_error_is_flagged_whatever_its_code() {
    assert_eq!(
        classified("throw new InternalError('string too long')"),
        (LogicCode::Error, "string too long".to_owned(), true)
    );
    assert_eq!(
        classified("throw new RangeError('Maximum call stack size exceeded')"),
        (
            LogicCode::Error,
            "Maximum call stack size exceeded".to_owned(),
            false
        )
    );
}

#[test]
fn an_uncatchable_error_a_getter_leaves_pending_is_flagged() {
    // Reading `message` runs the getter, whose uncatchable error stays pending until classify clears it.
    assert_eq!(
        classified(
            "const e = new Error(); Object.defineProperty(e, 'message', { get() { throw new InternalError('out of memory'); } }); throw e"
        ),
        (
            LogicCode::Error,
            "the logic threw an Error without a message".to_owned(),
            true
        )
    );
}

#[test]
fn discarding_a_pending_exception_flags_only_an_uncatchable_one() {
    use rquickjs::CatchResultExt;

    let runtime = rquickjs::Runtime::new().expect("runtime");
    let context = rquickjs::Context::full(&runtime).expect("context");
    context.with(|ctx| {
        let flag = std::cell::Cell::new(false);
        super::errors::discard_pending(&ctx, &flag);
        assert!(!flag.get(), "nothing pending");
        for (text, uncatchable) in [
            ("throw new TypeError('x')", false),
            ("throw new InternalError('x')", true),
        ] {
            let flag = std::cell::Cell::new(false);
            // `eval` leaves the exception pending; `catch` would take it.
            let thrown = ctx.eval::<(), _>(text);
            assert!(thrown.is_err() && ctx.has_exception(), "{text}");
            super::errors::discard_pending(&ctx, &flag);
            assert_eq!(flag.get(), uncatchable, "{text}");
            assert!(!ctx.has_exception(), "{text}");
            let two: i32 = ctx.eval("1 + 1").catch(&ctx).expect("the context runs on");
            assert_eq!(two, 2);
        }
    });
}

#[test]
fn an_uncatchable_error_while_reading_a_result_is_flagged() {
    let runtime = rquickjs::Runtime::new().expect("runtime");
    let context = rquickjs::Context::full(&runtime).expect("context");
    context.with(|ctx| {
        let value: rquickjs::Value = ctx
            .eval("({ get cols() { throw new InternalError('string too long'); } })")
            .expect("evaluates");
        let uncatchable = std::cell::Cell::new(false);
        let mut reader = super::from_js::Reader {
            ctx: &ctx,
            rows: 1,
            budget: 1 << 20,
            uncatchable: &uncatchable,
        };
        let err = reader
            .output(value, &Expect::Columns(vec![f64_spec("f")]))
            .expect_err("the getter throws");
        assert_eq!(err.code, LogicCode::Contract);
        assert!(err.message.contains("string too long"), "{}", err.message);
        assert!(uncatchable.get());
        assert!(!ctx.has_exception());
    });
}

#[test]
fn an_uncatchable_error_a_later_getter_overwrites_still_retires_the_runtime() {
    // The message getter hits the engine's string length limit (uncatchable), then the stack getter
    // throws an ordinary TypeError, which replaces the pending exception in the engine.
    let mut logic = load(
        "export function f() {\n  const e = new Error('x');\n  Object.defineProperty(e, 'message', { get() { let s = 'x'.repeat(1 << 20); for (;;) s = s + s; } });\n  Object.defineProperty(e, 'stack', { get() { throw new TypeError('later'); } });\n  throw e;\n}\n",
    );
    let err = logic.call(&json_call("f")).expect_err("throws");
    assert_eq!(
        (err.code, err.message.as_str()),
        (
            LogicCode::Error,
            "the logic threw an Error without a message"
        )
    );
    assert!(
        logic.poisoned(),
        "the message getter skipped its finally blocks"
    );
    // The same at the classify level, with an engine-flagged error from the message getter.
    assert_eq!(
        classified(
            "const e = new Error('x'); Object.defineProperty(e, 'message', { get() { throw new InternalError('out of memory'); } }); Object.defineProperty(e, 'stack', { get() { throw new TypeError('later'); } }); throw e"
        ),
        (
            LogicCode::Error,
            "the logic threw an Error without a message".to_owned(),
            true
        )
    );
}

// ── Compiling within its bounds ──

const SMALL: &str = "export function f() { return 1; }";

/// Slots of a test's own, so its count never meets other tests' compiles.
fn own_slots(n: u32) -> zn_fair::Fair<()> {
    zn_fair::Fair::new(n, n).expect("slots")
}

/// Runs `f` with this thread's compiles taking `slots`.
fn with_slots<T>(slots: &zn_fair::Fair<()>, f: impl FnOnce() -> T) -> T {
    super::TEST_SLOTS.with(|s| *s.borrow_mut() = Some(slots.clone()));
    let out = f();
    super::TEST_SLOTS.with(|s| *s.borrow_mut() = None);
    out
}

/// Waits until every slot of `slots` is free again (a compile left behind ending).
fn until_free(slots: &zn_fair::Fair<()>) {
    for _ in 0..10_000 {
        if slots.stats().in_use == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("a slot never came back: {:?}", slots.stats());
}

/// Nesting deeper than the engine's stack limit is `logic.load`, never an overflow of the host's
/// stack, whichever thread called; a module at an ordinary depth compiles.
#[test]
fn nesting_past_the_compile_stack_is_logic_load() {
    let deep = 200_000;
    let nested = move || format!("export const x = {}{};", "[".repeat(deep), "]".repeat(deep));
    let err = QuickJs
        .compile(&Source::new("logic/deep.ts", nested()))
        .err()
        .map(|e| (e.code, e.message.contains("stack")));
    assert_eq!(err, Some((LogicCode::Load, true)));
    // From a thread with a small stack too: the compile runs on its own.
    let small = std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(move || {
            QuickJs
                .compile(&Source::new("logic/deep.ts", nested()))
                .err()
                .map(|e| e.code)
        })
        .expect("a thread")
        .join()
        .expect("no overflow");
    assert_eq!(small, Some(LogicCode::Load));
    let fine = format!("export const x = {}{};", "[".repeat(100), "]".repeat(100));
    assert!(QuickJs.compile(&Source::new("logic/fine.ts", fine)).is_ok());
}

/// A compile still running at its deadline answers `logic.timeout`; the compile left behind keeps
/// its slot until it ends, then gives it back. The work is held on a channel, so the deadline is
/// passed for certain.
#[test]
fn a_compile_past_its_deadline_is_logic_timeout_and_frees_its_slot() {
    let slots = own_slots(1);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let err = super::run_bounded(
        &Source::new("logic/t.ts", SMALL),
        std::time::Duration::from_millis(5),
        &slots,
        move |source, stack| {
            let _ = held.recv();
            super::compile_here(source, stack)
        },
    )
    .err()
    .map(|e| (e.code, e.message));
    assert_eq!(
        err,
        Some((
            LogicCode::Timeout,
            "compiling the module took longer than 5 ms".to_owned()
        ))
    );
    assert_eq!(slots.stats().in_use, 1, "held by the compile left behind");
    release.send(()).expect("the compile waits");
    until_free(&slots);
    let code = with_slots(&slots, || {
        QuickJs.compile(&Source::new("logic/t.ts", SMALL))
    });
    assert!(code.is_ok(), "{code:?}");
}

/// A compile that panics answers `logic.load` and gives its slot back before the answer.
#[test]
fn a_compile_that_panics_is_logic_load_and_frees_its_slot() {
    let slots = own_slots(1);
    let err = super::run_bounded(
        &Source::new("logic/t.ts", SMALL),
        super::CompileLimits::DEFAULT.time,
        &slots,
        |_, _| panic!("a compile that fails hard"),
    )
    .err()
    .map(|e| (e.code, e.message));
    assert_eq!(
        err,
        Some((
            LogicCode::Load,
            "the compile ended without an answer".to_owned()
        ))
    );
    assert_eq!(slots.stats().in_use, 0);
}

/// Every slot taken: one more compile is refused with `logic.unavailable` and starts no thread; once a
/// slot is free it compiles. The realm still compiles and a runtime still builds meanwhile: it takes
/// no slot, so a busy host never fails a load through it.
#[test]
fn a_compile_past_the_slots_is_logic_unavailable_but_runtimes_still_build() {
    let code = QuickJs
        .compile(&Source::new("logic/t.ts", SMALL))
        .expect("compiles");
    let slots = own_slots(2);
    let held = (slots.try_acquire(&(), 1), slots.try_acquire(&(), 1));
    assert!(held.0.is_ok() && held.1.is_ok());
    with_slots(&slots, || {
        let err = QuickJs
            .compile(&Source::new("logic/t.ts", SMALL))
            .err()
            .map(|e| e.code);
        assert_eq!(err, Some(LogicCode::Unavailable));
        assert!(super::realm::compile().is_ok());
        assert!(QuickJs.instantiate(&code, &Limits::default()).is_ok());
    });
    assert_eq!(slots.stats().in_use, 2);
    drop(held);
    let again = with_slots(&slots, || {
        QuickJs.compile(&Source::new("logic/t.ts", SMALL))
    });
    assert!(again.is_ok(), "{again:?}");
}

/// A source over the byte limit is `logic.load` before any work; at the limit it compiles.
#[test]
fn a_source_over_the_compile_bytes_is_logic_load() {
    let limit = super::limits().bytes;
    let at = format!("export const t = '{}';", "a".repeat(limit - 20));
    assert_eq!(at.len(), limit, "exactly at the limit");
    assert!(QuickJs.compile(&Source::new("logic/at.ts", at)).is_ok());
    let over = "a".repeat(limit + 1);
    let err = QuickJs
        .compile(&Source::new("logic/over.ts", over))
        .err()
        .map(|e| (e.code, e.message.contains("ZN_LOGIC_COMPILE_BYTES")));
    assert_eq!(err, Some((LogicCode::Load, true)));
}

/// The limits' ranges, and setting them once per process.
#[test]
fn compile_limits_are_checked_at_their_edges_and_set_once() {
    use super::CompileLimits as L;
    let d = L::DEFAULT;
    assert_eq!(
        (d.time, d.slots, d.bytes),
        (std::time::Duration::from_secs(30), 8, 4 << 20)
    );
    let edges = [
        L {
            time: L::MIN_TIME,
            slots: 1,
            bytes: L::MIN_BYTES,
        },
        L {
            time: L::MAX_TIME,
            slots: L::MAX_SLOTS,
            bytes: L::MAX_BYTES,
        },
    ];
    for ok in edges {
        assert_eq!(ok.validate(), Ok(()), "{ok:?}");
    }
    let past = [
        L {
            time: std::time::Duration::from_millis(999),
            ..d
        },
        L {
            time: L::MAX_TIME + std::time::Duration::from_millis(1),
            ..d
        },
        L { slots: 0, ..d },
        L {
            slots: L::MAX_SLOTS + 1,
            ..d
        },
        L {
            bytes: L::MIN_BYTES - 1,
            ..d
        },
        L {
            bytes: L::MAX_BYTES + 1,
            ..d
        },
    ];
    for bad in past {
        assert_eq!(
            bad.validate().map_err(|e| e.code),
            Err(LogicCode::Input),
            "{bad:?}"
        );
    }
    // The process keeps the defaults here: setting them again is a no-op, others are refused.
    assert_eq!(QuickJs::configure_compile(d), Ok(()));
    let other = QuickJs::configure_compile(L { slots: 9, ..d }).map_err(|e| e.code);
    assert_eq!(other, Err(LogicCode::Input));
    assert_eq!(super::limits(), d);
    // The process's slots report once a compile made them.
    assert!(QuickJs.compile(&Source::new("logic/t.ts", SMALL)).is_ok());
    let stats = QuickJs::compile_stats().map(|s| (s.total, s.per_key));
    assert_eq!(stats, Some((8, 8)));
}

// ── One compile's answer | #728 ──

fn answered(answered: super::Answered) -> String {
    match answered {
        super::Answered::Waiting => "waiting".to_owned(),
        super::Answered::Done(Ok(code)) => format!("done {}", code.file()),
        super::Answered::Done(Err(e)) => format!("failed {:?}", e.code),
        super::Answered::Gone => "gone".to_owned(),
    }
}

fn tiny_code() -> Bytecode {
    Bytecode::new(QuickJs::NAME, "logic/t.ts", vec![1])
}

/// A sent answer is what the caller takes, also when it was sent before the caller waited; once taken
/// the answer reads as gone, and the reply's own drop changes nothing.
#[test]
fn an_answer_sent_is_taken_once() {
    let answer = std::sync::Arc::new(super::Answer::default());
    super::Reply(std::sync::Arc::clone(&answer)).send(Ok(tiny_code()));
    assert_eq!(
        answered(answer.wait(std::time::Duration::ZERO)),
        "done logic/t.ts"
    );
    assert_eq!(answered(answer.wait(std::time::Duration::ZERO)), "gone");
}

/// A reply dropped without an answer (its thread ended another way) wakes the waiting caller with gone,
/// which `run_bounded` reports as `logic.load`.
#[test]
fn a_reply_dropped_unsent_wakes_the_caller_with_gone() {
    let answer = std::sync::Arc::new(super::Answer::default());
    let reply = super::Reply(std::sync::Arc::clone(&answer));
    let thread = std::thread::spawn(move || drop(reply));
    let got = answered(answer.wait(super::CompileLimits::DEFAULT.time));
    assert_eq!(got, "gone");
    assert!(thread.join().is_ok());
}

/// No answer within the wait is waiting (the caller's timeout); an answer that comes after is never
/// read, so the thread that made it drops it. A failed compile is passed on as it was.
#[test]
fn an_answer_too_late_is_dropped_and_a_failure_is_passed_on() {
    let answer = std::sync::Arc::new(super::Answer::default());
    let reply = super::Reply(std::sync::Arc::clone(&answer));
    assert_eq!(answered(answer.wait(std::time::Duration::ZERO)), "waiting");
    reply.send(Ok(tiny_code()));
    assert_eq!(answered(answer.wait(std::time::Duration::ZERO)), "gone");

    let failed = std::sync::Arc::new(super::Answer::default());
    super::Reply(std::sync::Arc::clone(&failed)).send(Err(crate::error::LogicError::new(
        LogicCode::Load,
        "a compile that failed",
    )));
    assert_eq!(
        answered(failed.wait(std::time::Duration::ZERO)),
        "failed Load"
    );
}
