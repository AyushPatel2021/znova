//! `zn test [dir] [--json]`: a module's logic tests in `QuickJS`, the engine production runs logic in,
//! against the module's built bundle.
//!
//! The bundle is first checked as an install checks it (`zn_install::bundle::check`: the hash, a load
//! in `QuickJS`, the exports), so the tests run exactly what would be installed. The SDK then builds the
//! test module (`packages/sdk/src/tests.ts`: the bundle, a `node:test`/`node:assert/strict` stand-in,
//! each test file in its own function), which this command compiles once, loads, asks for its cases
//! (`__znLoad`) and runs one call per case (`__znCase`), each under the engine's limits with its own
//! deadline. A case that hits a limit poisons its runtime, so the next case gets a fresh one. Stack
//! frames are mapped back to the test or logic file and line.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use zn_runtime::{
    Batch, Call, Expect, Limits, LogicEngine, LogicInstance, Output, QuickJs, Source, SourceMap,
    parse_stack,
};

use crate::args::{self, Opt};
use crate::error::CliError;
use crate::{Env, Io, modules, node};

const OPTS: &[Opt] = &[Opt::switch("json")];

/// The name the test module is compiled under (what its stack frames carry).
const TEST_FILE: &str = "logic/tests.js";

/// CPU deadline of one test, and of registering every test.
pub const TEST_CPU: Duration = Duration::from_secs(10);

/// One test's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub file: String,
    pub name: String,
    pub ok: bool,
    pub skip: bool,
    pub message: Option<String>,
    /// `file:line:column` of the innermost frame in a source file.
    pub at: Option<String>,
}

/// The test module as the SDK builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestModule {
    pub text: String,
    pub files: Vec<(String, u32)>,
    /// The module's other test files, which only `node --test` runs.
    pub node: Vec<String>,
}

/// `zn test`.
///
/// # Errors
/// `ZN-C701`, `ZN-C702`, `ZN-C704`, `ZN-C705`, `ZN-C709`, the bundle checks' `ZN-M072`-`ZN-M075`,
/// `ZN-H430` for a compile setting out of its range.
pub fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    let a = args::parse(rest, OPTS, "test")?;
    a.at_most(1, "test")?;
    // The compile limits every other entry point sets (docs/decisions.md 2.1 "Compiling has bounds").
    zn_server::compile_limits_from(&|name| env.var(name))?;
    let dir = env.path(a.positional.first().map_or(".", String::as_str));
    let module = modules::load(&dir)?;
    zn_install::bundle::check(&module)?;
    let test_module = build(env, &module.dir)?;
    let outcomes = execute(&test_module)?;
    let failed = outcomes.iter().filter(|o| !o.ok).count();
    let skipped = outcomes.iter().filter(|o| o.skip).count();
    let passed = outcomes.iter().filter(|o| o.ok && !o.skip).count();
    if a.switch("json") {
        let tests: Vec<Value> = outcomes
            .iter()
            .map(|o| {
                json!({"file": o.file, "name": o.name, "ok": o.ok, "skip": o.skip,
                       "message": o.message, "at": o.at})
            })
            .collect();
        let report = json!({"module": module.name(), "passed": passed, "failed": failed,
                            "skipped": skipped, "tests": tests, "node": test_module.node});
        writeln!(io.out, "{report}")?;
    } else {
        write_text(io.out, &outcomes)?;
        for file in &test_module.node {
            writeln!(io.out, "{file}\n  runs under node --test only")?;
        }
        writeln!(
            io.out,
            "{passed} passed, {failed} failed, {skipped} skipped ({} in the engine)",
            module.name()
        )?;
    }
    Ok(u8::from(failed > 0))
}

fn write_text(out: &mut dyn Write, outcomes: &[Outcome]) -> Result<(), CliError> {
    let mut file = "";
    for o in outcomes {
        if o.file != file {
            file = &o.file;
            writeln!(out, "{file}")?;
        }
        let mark = match (o.ok, o.skip) {
            (_, true) => "skip",
            (true, false) => "ok  ",
            (false, false) => "FAIL",
        };
        writeln!(out, "  {mark} {}", o.name)?;
        if let Some(m) = &o.message {
            for line in m.lines() {
                writeln!(out, "       {line}")?;
            }
        }
        if let Some(at) = &o.at {
            writeln!(out, "       at {at}")?;
        }
    }
    Ok(())
}

/// The SDK's test module for the module in `dir`.
///
/// # Errors
/// `ZN-C704`, `ZN-C705`, `ZN-C709` with the SDK's message.
pub fn build(env: &Env, dir: &Path) -> Result<TestModule, CliError> {
    let script = node::sdk_script("zn-test.ts")?;
    let binary = node::binary(env, &script)?;
    let out = node::run(env, &binary, &script, &[dir.display().to_string()])?;
    if node::status("zn-test", &out)? != 0 {
        return Err(CliError::Tests(
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ));
    }
    parse_module(&out.stdout)
}

/// The JSON the SDK prints: `{ text, files: [{path, line}], tests, node }`.
///
/// # Errors
/// `ZN-C709` when it is not that.
pub fn parse_module(bytes: &[u8]) -> Result<TestModule, CliError> {
    let bad = || CliError::Tests("the SDK's test module is malformed".to_owned());
    let v: Value = serde_json::from_slice(bytes).map_err(|_| bad())?;
    let text = v["text"].as_str().ok_or_else(bad)?.to_owned();
    let files = v["files"]
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|f| {
            let path = f["path"].as_str()?.to_owned();
            let line = u32::try_from(f["line"].as_u64()?).ok()?;
            Some((path, line))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(bad)?;
    let node = v["node"]
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|f| f.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(bad)?;
    Ok(TestModule { text, files, node })
}

/// A case `__znLoad` registered.
struct Listed {
    file: String,
    name: String,
}

/// Compiles `module` once and runs every case, each on a runtime nothing poisoned.
///
/// # Errors
/// `ZN-C709` when the module does not compile or load, or registering the tests fails.
pub fn execute(module: &TestModule) -> Result<Vec<Outcome>, CliError> {
    let engine = QuickJs;
    let map = SourceMap::new(
        TEST_FILE,
        &module.text,
        module.files.iter().map(|(p, l)| (p.as_str(), *l)),
    );
    let load_error = |e: zn_runtime::LogicError| {
        let e = map.error(e);
        let at = e.stack.first().map_or_else(String::new, |f| {
            format!(" at {}:{}:{}", f.file, f.line, f.column)
        });
        CliError::Tests(format!(
            "the tests do not load in the engine{at}: {}",
            e.message
        ))
    };
    let code = engine
        .compile(&Source::new(TEST_FILE, module.text.as_str()))
        .map_err(load_error)?;
    let limits = Limits::default();
    let fresh = || -> Result<(_, Vec<Listed>), CliError> {
        let mut instance = engine.instantiate(&code, &limits).map_err(load_error)?;
        let listed = call(&mut instance, "__znLoad", json!({})).map_err(load_error)?;
        let cases = listed
            .as_array()
            .ok_or_else(|| CliError::Tests("__znLoad returned no list".to_owned()))?
            .iter()
            .map(|c| Listed {
                file: c["file"].as_str().unwrap_or_default().to_owned(),
                name: c["name"].as_str().unwrap_or_default().to_owned(),
            })
            .collect();
        Ok((instance, cases))
    };
    let (mut instance, cases) = fresh()?;
    let mut out = Vec::with_capacity(cases.len());
    for (index, Listed { file, name }) in cases.iter().enumerate() {
        if instance.poisoned() {
            instance = fresh()?.0;
        }
        let result = call(&mut instance, "__znCase", json!({ "index": index }));
        out.push(outcome(&map, file, name, result));
    }
    Ok(out)
}

fn call(
    instance: &mut impl LogicInstance,
    function: &str,
    params: Value,
) -> Result<Value, zn_runtime::LogicError> {
    let c = Call::new(function, Batch::new(0), Expect::Json)
        .params(params)
        .cpu(TEST_CPU);
    match instance.call(&c)? {
        Output::Json(v) => Ok(v),
        _ => Ok(Value::Null),
    }
}

/// The first frame of `stack` that lies in a source file (not the harness or the test module).
fn first_source(map: &SourceMap, frames: &[zn_runtime::Frame]) -> Option<String> {
    frames
        .iter()
        .map(|f| map.frame(f))
        .find(|f| {
            ["tests/", "logic/", "models/", "lib/"]
                .iter()
                .any(|folder| f.file.starts_with(folder))
                && f.file != TEST_FILE
        })
        .map(|f| format!("{}:{}:{}", f.file, f.line, f.column))
}

fn outcome(
    map: &SourceMap,
    file: &str,
    name: &str,
    result: Result<Value, zn_runtime::LogicError>,
) -> Outcome {
    let base = Outcome {
        file: file.to_owned(),
        name: name.to_owned(),
        ok: false,
        skip: false,
        message: None,
        at: None,
    };
    match result {
        Ok(v) => {
            let frames = v["stack"].as_str().map_or_else(Vec::new, parse_stack);
            Outcome {
                ok: v["ok"].as_bool().unwrap_or(false),
                skip: v["skip"].as_bool().unwrap_or(false),
                message: v["message"].as_str().map(str::to_owned),
                at: first_source(map, &frames),
                ..base
            }
        }
        // The engine stopped the case: a limit, or a result it refused.
        Err(e) => Outcome {
            message: Some(format!("{}: {}", e.code.name(), e.message)),
            at: first_source(map, &map.error(e.clone()).stack),
            ..base
        },
    }
}

#[cfg(test)]
mod tests;
