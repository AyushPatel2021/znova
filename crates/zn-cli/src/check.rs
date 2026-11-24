//! `zn check [dir...] [--json]`: the engine's `zn check` over the named modules and everything they
//! depend on, as one installation, plus each logic bundle checked as the install executor checks it
//! (`zn_install::bundle::check`: the SHA-256, compiled and loaded in `QuickJS`, the exports). The build
//! evaluates logic in V8 only; production runs it in `QuickJS`, so a bundle that loads in one and not
//! the other is caught here, before an install. Every finding carries its code, the file and line it
//! points at ([`locate`]), the manifest pointer and a fix.

mod json_line;
pub mod locate;

use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};
use zn_engine::check::{Finding, Severity};
use zn_engine::manifest::LOGIC_FILE;
use zn_install::{InstallError, Module};
use zn_runtime::SourceMap;

use crate::args::{self, Opt};
use crate::error::CliError;
use crate::{Env, Io, modules};

const OPTS: &[Opt] = &[Opt::switch("json")];

/// One finding as `zn check` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub code: String,
    pub error: bool,
    pub module: String,
    /// The file, relative to the working folder when it lies inside it.
    pub file: String,
    pub line: Option<u32>,
    /// JSON pointer into the module's manifest (empty for bundle findings).
    pub pointer: String,
    pub message: String,
    pub fix: Option<String>,
}

impl Report {
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "severity": if self.error { "error" } else { "warning" },
            "module": self.module,
            "file": self.file,
            "line": self.line,
            "pointer": self.pointer,
            "message": self.message,
            "fix": self.fix,
        })
    }
}

/// `zn check`.
///
/// # Errors
/// `ZN-C701`, and the errors of loading the modules (`ZN-C702`, `ZN-C703`, `ZN-M076`, ...).
pub fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    let a = args::parse(rest, OPTS, "check")?;
    let dirs: Vec<String> = if a.positional.is_empty() {
        vec![".".to_owned()]
    } else {
        a.positional.clone()
    };
    let roots = dirs
        .iter()
        .map(|d| modules::load(&env.path(d)))
        .collect::<Result<Vec<_>, _>>()?;
    let all = modules::with_depends(roots, &env.module_path())?;
    let reports = check(&all, env.cwd());
    let errors = reports.iter().filter(|r| r.error).count();
    if a.switch("json") {
        let list: Vec<Value> = reports.iter().map(Report::to_json).collect();
        writeln!(io.out, "{}", Value::Array(list))?;
    } else {
        for r in &reports {
            write_text(io.out, r)?;
        }
        let names: Vec<&str> = all.iter().map(Module::name).collect();
        writeln!(
            io.out,
            "{} module(s) checked ({}): {errors} error(s), {} warning(s)",
            all.len(),
            names.join(", "),
            reports.len() - errors
        )?;
    }
    Ok(u8::from(errors > 0))
}

fn write_text(out: &mut dyn Write, r: &Report) -> Result<(), CliError> {
    let at = match r.line {
        Some(line) => format!("{}:{line}", r.file),
        None => r.file.clone(),
    };
    let severity = if r.error { "error" } else { "warning" };
    let pointer = if r.pointer.is_empty() {
        String::new()
    } else {
        format!(" {}", r.pointer)
    };
    writeln!(
        out,
        "{at}: {severity} {} [{}{pointer}] {}",
        r.code, r.module, r.message
    )?;
    if let Some(fix) = &r.fix {
        writeln!(out, "  fix: {fix}")?;
    }
    Ok(())
}

/// Every finding of `modules` (in dependency order): the engine's, then each bundle's. Files are
/// shown relative to `cwd` when inside it.
#[must_use]
pub fn check(modules: &[Module], cwd: &Path) -> Vec<Report> {
    let manifests: Vec<_> = modules.iter().map(|m| m.manifest.clone()).collect();
    let mut out: Vec<Report> = zn_engine::check::check(&manifests)
        .into_iter()
        .map(|f| engine_report(modules, cwd, f))
        .collect();
    for module in modules {
        if let Err(e) = zn_install::bundle::check(module) {
            out.push(bundle_report(module, cwd, &e));
        }
    }
    out
}

/// `file` of the module in `dir` as shown: relative to `cwd` when inside it; an SDK library
/// (`@znova/sdk/decimal`) as its specifier.
fn shown(cwd: &Path, dir: &Path, file: &str) -> String {
    if file.starts_with('@') {
        return file.to_owned();
    }
    let path = dir.join(file);
    path.strip_prefix(cwd)
        .map_or_else(|_| path.display().to_string(), |p| p.display().to_string())
}

fn engine_report(modules: &[Module], cwd: &Path, f: Finding) -> Report {
    let error = f.severity == Severity::Error;
    let (file, line) = match modules.iter().find(|m| m.name() == f.module) {
        Some(m) => {
            let text =
                std::fs::read_to_string(m.dir.join("dist/manifest.json")).unwrap_or_default();
            let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
            let place = locate::place(&m.dir, &value, &text, &f.pointer);
            (shown(cwd, &m.dir, &place.file), place.line)
        }
        None => (String::new(), None),
    };
    Report {
        code: f.code.to_owned(),
        error,
        module: f.module,
        file,
        line,
        pointer: f.pointer,
        message: f.message,
        fix: f.fix,
    }
}

fn bundle_report(module: &Module, cwd: &Path, e: &InstallError) -> Report {
    let mut file = LOGIC_FILE.to_owned();
    let mut line = None;
    let fix = match e {
        InstallError::BundleLoad { error, .. } => {
            if let (Some(logic), Some(text)) = (&module.manifest.logic, &module.bundle) {
                let map = SourceMap::new(
                    LOGIC_FILE,
                    text,
                    logic.files.iter().map(|f| (f.path.as_str(), f.line)),
                );
                if let Some(frame) = map.error(error.clone()).stack.first() {
                    file.clone_from(&frame.file);
                    line = Some(frame.line);
                }
            }
            "the bundle must load in QuickJS, not only in Node.js: use only the globals logic may \
             see (no Date, Math.random, Intl, Promise or eval) and keep top-level code to constants"
        }
        InstallError::BundleHash { .. } => {
            "dist/logic.js changed after the build: run zn build and commit dist/ as written"
        }
        InstallError::BundleExports { .. } => {
            "rebuild with zn build; every function the manifest names must be exported"
        }
        _ => "run zn build to write dist/logic.js",
    };
    Report {
        code: e.code().to_owned(),
        error: true,
        module: module.name().to_owned(),
        file: shown(cwd, &module.dir, &file),
        line: line.or(Some(1)),
        pointer: String::new(),
        message: without_code(&e.to_string(), e.code()),
        fix: Some(fix.to_owned()),
    }
}

/// `text` without the leading `<code>: ` its `Display` adds (the report carries the code).
fn without_code(text: &str, code: &str) -> String {
    text.strip_prefix(code)
        .and_then(|t| t.strip_prefix(": "))
        .unwrap_or(text)
        .to_owned()
}

#[cfg(test)]
mod tests;
