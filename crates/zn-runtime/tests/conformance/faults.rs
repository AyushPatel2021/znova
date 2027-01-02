//! Conformance: errors, limits and the global environment.

use std::time::{Duration, Instant};

use serde_json::json;
use zn_runtime::{
    Batch, Call, Column, ColumnType, Expect, GLOBALS, Limits, LogicCode, LogicEngine,
    LogicInstance, Output, Source, SourceMap,
};

use crate::support::{columns, f64s, fails, limits, load, ok, position, source, spec};

fn qty(values: Vec<f64>) -> Batch {
    Batch::new(values.len())
        .with("qty", f64s(values))
        .expect("batch")
}

/// A thrown Error carries its message and a stack whose positions are the source's: the innermost frame
/// points into the `throw` line, within the thrown expression; the caller's frame is next.
pub fn thrown_error_position<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "errors.js");
    let err = fails(
        &mut logic,
        &Call::new("validate", qty(vec![1.0, -1.0]), Expect::Violations),
        LogicCode::Error,
    );
    assert_eq!(err.message, "negative quantity");
    let top = err.stack.first().expect("a frame");
    let (line, throw_col) = position("errors.js", "throw new Error");
    let end_col =
        throw_col + u32::try_from("throw new Error(\"negative quantity\")".len()).expect("short");
    assert_eq!((top.file.as_str(), top.line), ("logic/errors.js", line));
    assert!(
        (throw_col..end_col).contains(&top.column),
        "column {} not in the throw",
        top.column
    );
    assert_eq!(top.function.as_deref(), Some("check"));
    let caller = err.stack.get(1).expect("the caller's frame");
    assert_eq!(
        (caller.function.as_deref(), caller.line),
        (Some("validate"), position("errors.js", "check(qty[i])").0)
    );

    let null = fails(
        &mut logic,
        &Call::new("null_access", Batch::new(0), Expect::Json),
        LogicCode::Error,
    );
    assert_eq!(
        null.stack.first().map(|f| f.line),
        Some(position("errors.js", "missing.value").0)
    );
    let text = fails(
        &mut logic,
        &Call::new("throw_string", Batch::new(0), Expect::Json),
        LogicCode::Error,
    );
    assert_eq!(text.message, "plain text");
    assert!(
        !logic.poisoned(),
        "a thrown error does not poison the runtime"
    );
}

/// Types stripped to spaces keep every position, so frames point into the TypeScript source.
pub fn typed_positions<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "typed.js");
    let err = fails(
        &mut logic,
        &Call::new("parse", qty(vec![-1.0]), Expect::Violations),
        LogicCode::Error,
    );
    assert_eq!(err.message, "bad quantity");
    let (line, col) = position("typed.js", "throw new RangeError");
    let top = err.stack.first().expect("a frame");
    assert_eq!(top.line, line);
    assert!(
        top.column >= col && top.column < col + 30,
        "column {}",
        top.column
    );
}

/// A syntax error is `logic.load` with the position of the error.
pub fn syntax_error<E: LogicEngine>(engine: &E) {
    let bad = Source::new(
        "logic/bad.ts",
        "export function f(batch) {\n  return [;\n}\n",
    );
    let err = engine.compile(&bad).expect_err("must not compile");
    assert_eq!(err.code, LogicCode::Load);
    let top = err.stack.first().expect("a position");
    assert_eq!((top.file.as_str(), top.line), ("logic/bad.ts", 2));
    let import = Source::new(
        "logic/imp.ts",
        "import { x } from \"./other.js\";\nexport function f() { return x; }\n",
    );
    let err = engine
        .load(&import, &limits())
        .err()
        .expect("imports do not load");
    assert_eq!(err.code, LogicCode::Load);
}

/// A runaway loop stops at the deadline, cannot catch the interrupt, and poisons only its runtime.
pub fn timeout_loop<E: LogicEngine>(engine: &E) {
    let code = engine
        .compile(&crate::support::source("limits.js"))
        .expect("compile");
    for function in ["spin", "spin_caught"] {
        let mut logic = engine.instantiate(&code, &limits()).expect("instantiate");
        let started = Instant::now();
        let call = Call::new(function, Batch::new(0), Expect::Json).cpu(Duration::from_millis(50));
        fails(&mut logic, &call, LogicCode::Timeout);
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(50) && took < Duration::from_secs(2),
            "{function}: {took:?}"
        );
        assert!(logic.poisoned());
        fails(
            &mut logic,
            &Call::new("ok", Batch::new(0), Expect::Json),
            LogicCode::Unavailable,
        );
    }
    let mut fresh = engine.instantiate(&code, &limits()).expect("instantiate");
    assert_eq!(
        ok(&mut fresh, &Call::new("ok", Batch::new(0), Expect::Json)),
        Output::Json(json!("still alive"))
    );

    let looping = Source::new("logic/top.ts", "for (;;) {}\nexport function f() {}\n");
    let short = Limits {
        load_cpu: Duration::from_millis(50),
        ..limits()
    };
    let err = engine
        .load(&looping, &short)
        .err()
        .expect("module evaluation must stop");
    assert_eq!(err.code, LogicCode::Timeout);
}

/// Allocating past the runtime's memory limit is `logic.memory`, and the process survives.
pub fn memory_exhaustion<E: LogicEngine>(engine: &E) {
    let small = Limits {
        memory_bytes: 16 << 20,
        ..limits()
    };
    let mut logic = engine
        .load(&crate::support::source("limits.js"), &small)
        .expect("load");
    fails(
        &mut logic,
        &Call::new("hog", Batch::new(0), Expect::Json),
        LogicCode::Memory,
    );
    assert!(logic.poisoned());
}

/// Unbounded recursion hits the stack limit as a catchable error; the runtime stays usable.
pub fn stack_overflow<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "limits.js");
    let call = Call::new("deep", Batch::new(0), Expect::Json).params(json!(0));
    let err = fails(&mut logic, &call, LogicCode::Error);
    assert!(err.stack.len() <= zn_runtime::MAX_FRAMES);
    assert!(!logic.poisoned());
    assert_eq!(
        ok(&mut logic, &Call::new("ok", Batch::new(0), Expect::Json)),
        Output::Json(json!("still alive"))
    );
}

/// Logic sees exactly [`GLOBALS`]: no clock, randomness, Intl, Promise or code from strings, and it
/// cannot add globals for later calls.
pub fn forbidden_globals<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "globals.js");
    let names = ok(&mut logic, &Call::new("names", Batch::new(0), Expect::Json));
    assert_eq!(names, Output::Json(json!(GLOBALS)));
    let probes = ok(
        &mut logic,
        &Call::new("probes", Batch::new(0), Expect::Json),
    );
    let undefined = json!("undefined");
    assert_eq!(
        probes,
        Output::Json(json!({
            "date": undefined, "intl": undefined, "random": undefined, "promise": undefined,
            "eval": undefined, "performance": undefined, "weak_ref": undefined, "shared": undefined,
        }))
    );
    fails(
        &mut logic,
        &Call::new("code_from_string", Batch::new(0), Expect::Json),
        LogicCode::Error,
    );
    fails(
        &mut logic,
        &Call::new("set_global", Batch::new(0), Expect::Json),
        LogicCode::Error,
    );
    let err = fails(
        &mut logic,
        &Call::new("later", Batch::new(0), Expect::Json),
        LogicCode::Contract,
    );
    assert!(err.message.contains("Promise"), "{}", err.message);
    let read = fails(
        &mut logic,
        &Call::new("read_in_compute", Batch::new(0), Expect::Json),
        LogicCode::Error,
    );
    assert!(read.message.contains("actions only"), "{}", read.message);
}

/// No module loader: `import()` loads nothing (its promise is a `logic.contract` result and never
/// settles, even across calls), and `import.meta` holds nothing.
pub fn no_module_loader<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "globals.js");
    let call = |name: &str| Call::new(name, Batch::new(0), Expect::Json);
    let err = fails(&mut logic, &call("dynamic_import"), LogicCode::Contract);
    assert!(err.message.contains("Promise"), "{}", err.message);
    let never = Output::Json(json!("never"));
    assert_eq!(ok(&mut logic, &call("start_import")), never);
    assert_eq!(ok(&mut logic, &call("import_state")), never);
    assert_eq!(ok(&mut logic, &call("names")), Output::Json(json!(GLOBALS)));
    assert_eq!(ok(&mut logic, &call("import_state")), never);
    assert_eq!(
        ok(&mut logic, &call("import_meta")),
        Output::Json(json!("{}"))
    );
}

/// No `Intl`, and the locale-sensitive built-ins give the same answer everywhere.
pub fn no_intl<E: LogicEngine>(engine: &E) {
    let src = Source::new(
        "logic/intl.ts",
        "export function f() { return [typeof Intl, (1234.5).toFixed(1), \"b\" > \"a\"]; }\n",
    );
    let mut logic = engine.load(&src, &limits()).expect("load");
    let out = ok(&mut logic, &Call::new("f", Batch::new(0), Expect::Json));
    assert_eq!(out, Output::Json(json!(["undefined", "1234.5", true])));
    let spec_only = columns(&[spec("x", ColumnType::F64, false)]);
    fails(
        &mut logic,
        &Call::new("f", Batch::new(0), spec_only),
        LogicCode::Contract,
    );
}

/// A throw inside an inlined SDK library maps back to the library, and the calling frame to the logic
/// file, through the manifest's `logic.files` (docs/decisions.md section 2.1).
pub fn spec_frames_map_to_sources<E: LogicEngine>(engine: &E) {
    let manifest: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../spec/examples/sales/dist/manifest.json"
    ))
    .expect("manifest");
    let files: Vec<(&str, u32)> = manifest["logic"]["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|f| {
            let line = f["line"].as_u64().and_then(|l| u32::try_from(l).ok());
            (f["path"].as_str().expect("path"), line.expect("line"))
        })
        .collect();
    let bundle = source("sales.js");
    let map = SourceMap::new(bundle.file.clone(), &bundle.text, files);
    let mut logic = load(engine, "sales.js");
    let text = |v: &str| Column::str_opt(vec![Some(v.to_owned())]);
    let input = Batch::new(1)
        .with("quantity", text("not a number"))
        .and_then(|b| b.with("price", text("1")))
        .expect("batch");
    let call = Call::new(
        "sales$order_line$compute$amount",
        input,
        columns(&[spec("amount", ColumnType::Str, true)]),
    );
    let error = map.error(fails(&mut logic, &call, LogicCode::Error));
    let top = error.stack.first().expect("a frame");
    assert_eq!(top.file, "@znova/sdk/decimal", "{error:?}");
    let library = include_str!("../../../../packages/sdk/src/decimal.ts");
    let thrown = library
        .lines()
        .position(|l| l.contains("is not a decimal string"))
        .expect("the throw");
    assert_eq!(top.line as usize, thrown + 1, "{error:?}");
    // The formula `quantity * price` (the model file) is evaluated by the bundled records runtime,
    // which parses an operand's text in one place.
    let caller = error
        .stack
        .iter()
        .find(|f| f.file == "@znova/sdk/records")
        .expect("the runtime frame");
    let runtime = include_str!("../../../../packages/sdk/src/records.ts");
    let call_line = runtime
        .lines()
        // The one line of the evaluator that calls the library's parser, whatever its arguments.
        .position(|l| l.contains("dec.parseDecimal("))
        .expect("the call");
    assert_eq!(caller.line as usize, call_line + 1, "{error:?}");
}

/// Unbounded recursion at the largest stack limit allowed ([`Limits::MAX_STACK_BYTES`], above which the
/// engine would turn its stack check off) is still the catchable `logic.error`, never a crash of the
/// thread. The pool gives an engine thread twice the stack limit; this one gets 48 MiB, so only the
/// engine's own check can stop the recursion first.
pub fn stack_overflow_at_the_maximum_limit<E: LogicEngine>(engine: &E) {
    let deepest = Limits {
        stack_bytes: Limits::MAX_STACK_BYTES,
        ..limits()
    };
    // A stack overflow of the thread itself aborts the whole test process.
    let joined = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("max-stack".into())
            .stack_size(48 << 20)
            .spawn_scoped(scope, || {
                let mut logic = engine.load(&source("limits.js"), &deepest).expect("load");
                let call = Call::new("deep", Batch::new(0), Expect::Json).params(json!(0));
                let err = fails(&mut logic, &call, LogicCode::Error);
                assert!(err.stack.len() <= zn_runtime::MAX_FRAMES);
                assert!(!logic.poisoned());
                assert_eq!(
                    ok(&mut logic, &Call::new("ok", Batch::new(0), Expect::Json)),
                    Output::Json(json!("still alive"))
                );
            })
            .expect("a thread with a 48 MiB stack")
            .join()
    });
    if let Err(panic) = joined {
        std::panic::resume_unwind(panic);
    }
}

/// A regular expression that backtracks far past the deadline runs inside one builtin, and the engine asks for the
/// deadline there too: `logic.timeout`, which logic cannot catch, and the runtime is retired.
pub fn regexp_backtracking_times_out<E: LogicEngine>(engine: &E) {
    let code = engine.compile(&source("limits.js")).expect("compile");
    for function in ["regexp_backtracking", "regexp_backtracking_caught"] {
        let mut logic = engine.instantiate(&code, &limits()).expect("instantiate");
        let call = Call::new(function, Batch::new(0), Expect::Json).cpu(Duration::from_secs(900));
        let started = std::time::Instant::now();
        let out = ok(&mut logic, &call);
        assert!(
            started.elapsed().is_zero(),
            "measured {out:?} after {:?}",
            started.elapsed()
        );
        fails(&mut logic, &call, LogicCode::Timeout);
        assert!(logic.poisoned(), "{function}");
        fails(
            &mut logic,
            &Call::new("ok", Batch::new(0), Expect::Json),
            LogicCode::Unavailable,
        );
    }
}

/// Recursion inside the engine's own builtins stops at the stack limit like recursion of logic does: an
/// error logic can catch, and the runtime stays usable. The thread has twice the engine's limit, the
/// least a pool accepts (`PoolConfig::thread_stack_bytes`), so a builtin that recursed without the
/// engine's check would overflow it and abort the whole test process.
pub fn native_recursion_ends_catchable<E: LogicEngine>(engine: &E) {
    const RANGE: (&str, &str) = ("RangeError", "Maximum call stack size exceeded");
    let joined = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("native-recursion".into())
            .stack_size(2 * limits().stack_bytes)
            .spawn_scoped(scope, || {
                let mut logic = load(engine, "limits.js");
                for (kind, (name, message)) in [
                    ("parse", RANGE),
                    ("stringify", RANGE),
                    ("proxy", RANGE),
                    ("bound", RANGE),
                    ("join", RANGE),
                    ("flat", RANGE),
                    ("regexp", ("SyntaxError", "stack overflow")),
                ] {
                    let call = |caught: bool| {
                        Call::new("native_recursion", Batch::new(0), Expect::Json)
                            .params(json!({ "kind": kind, "caught": caught }))
                    };
                    let err = fails(&mut logic, &call(false), LogicCode::Error);
                    assert_eq!(err.message, message, "{kind}");
                    assert!(!logic.poisoned(), "{kind}");
                    assert_eq!(
                        ok(&mut logic, &call(true)),
                        Output::Json(json!(format!("{name}: {message}"))),
                        "{kind}"
                    );
                    assert!(!logic.poisoned(), "{kind}, caught");
                    assert_eq!(
                        ok(&mut logic, &Call::new("ok", Batch::new(0), Expect::Json)),
                        Output::Json(json!("still alive")),
                        "{kind}"
                    );
                }
            })
            .expect("a thread with twice the stack limit")
            .join()
    });
    if let Err(panic) = joined {
        std::panic::resume_unwind(panic);
    }
}
