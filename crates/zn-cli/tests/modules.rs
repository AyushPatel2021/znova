//! Every module in `modules/` as a module author sees it through `zn`: `zn check` finds nothing, and
//! `zn test` runs its logic tests in the engine (`QuickJS`, against the committed bundle) and every one
//! passes. Needs the Node.js pinned in `.nvmrc` (CI installs it in the rust job), since the SDK builds
//! the test module.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::path::{Path, PathBuf};

use serde_json::Value;
use zn_cli::{Env, Io};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The environment Node.js is found from, nothing else.
fn env() -> Env {
    let vars: BTreeMap<String, String> = ["PATH", "HOME", "NVM_DIR", "ZN_NODE"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_owned(), v)))
        .collect();
    Env::new(repo(), vars)
}

fn zn(args: &[&str]) -> (u8, String, String) {
    let args: Vec<String> = args.iter().map(|&a| a.to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = zn_sql::block_on(async {
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };
        zn_cli::run(&args, &env(), &mut io).await
    });
    let status = match status {
        Ok(s) => s,
        Err(e) => panic!("{e}"),
    };
    (
        status,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

/// `modules/<name>` for every module folder (one with a `module.ts`).
fn modules() -> Result<Vec<String>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(repo().join("modules"))? {
        let entry = entry?;
        if entry.path().join("module.ts").is_file() {
            found.push(format!("modules/{}", entry.file_name().to_string_lossy()));
        }
    }
    found.sort();
    if found.is_empty() {
        return Err("no module in modules/".into());
    }
    Ok(found)
}

#[test]
fn every_module_checks_clean() -> Result {
    let dirs = modules()?;
    let mut args = vec!["check", "--json"];
    args.extend(dirs.iter().map(String::as_str));
    let (status, out, err) = zn(&args);
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    assert_eq!(out, "[]\n");
    Ok(())
}

#[test]
fn every_module_passes_its_logic_tests_in_the_engine() -> Result {
    for dir in modules()? {
        let (status, out, err) = zn(&["test", &dir, "--json"]);
        assert_eq!((status, err.as_str()), (0, ""), "{dir}: {out}");
        let report: Value = serde_json::from_str(&out)?;
        assert_eq!(report["failed"], 0, "{dir}: {out}");
        let tests = report["tests"].as_array().map_or(0, Vec::len);
        let passed = report["passed"].as_u64().unwrap_or(0);
        assert!(passed > 0, "{dir} runs no logic test: {out}");
        assert_eq!(
            usize::try_from(passed)?,
            tests - usize::try_from(report["skipped"].as_u64().unwrap_or(0))?,
            "{dir}: {out}"
        );
        // Every test file of the three folders ran, but those of disabled files.
        let ran: BTreeSet<String> = report["tests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["file"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(ran, engine_tests(&dir)?, "{dir}: {out}");
    }
    Ok(())
}

/// The test files on disk in `tests/lib/`, `tests/models/` and `tests/logic/` of the module `dir`, without the
/// tests of the files its manifest lists in `disabled`, which `zn test` leaves out with them.
fn engine_tests(dir: &str) -> Result<BTreeSet<String>> {
    let manifest = std::fs::read(repo().join(dir).join("dist/manifest.json"))?;
    let manifest: Value = serde_json::from_slice(&manifest)?;
    let disabled: BTreeSet<String> = manifest["module"]["disabled"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            Some(format!(
                "tests/{}.test.ts",
                f.as_str()?.strip_suffix(".ts")?
            ))
        })
        .collect();
    let mut found = BTreeSet::new();
    for folder in ["tests/lib", "tests/models", "tests/logic"] {
        let at = repo().join(dir).join(folder);
        if at.is_dir() {
            for entry in std::fs::read_dir(at)? {
                let name = entry?.file_name();
                found.insert(format!("{folder}/{}", name.to_string_lossy()));
            }
        }
    }
    Ok(&found - &disabled)
}

#[test]
fn a_failing_logic_test_fails_zn_test_at_its_line() -> Result {
    // A copy of base with a model test that asserts something false.
    let root = std::env::temp_dir().join(format!("zn-cli-modules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let guard = Scratch(root.clone());
    let copy = root.join("modules/base");
    std::fs::create_dir_all(&copy)?;
    let base = repo().join("modules/base");
    for sub in ["dist", "lib", "models", "tests/lib", "tests/models"] {
        std::fs::create_dir_all(copy.join(sub))?;
        for entry in std::fs::read_dir(base.join(sub))? {
            let entry = entry?;
            std::fs::copy(entry.path(), copy.join(sub).join(entry.file_name()))?;
        }
    }
    for file in ["module.ts", "schema.lock.json"] {
        std::fs::copy(base.join(file), copy.join(file))?;
    }
    std::fs::write(
        copy.join("tests/models/zz_broken.test.ts"),
        "import assert from \"node:assert/strict\";\nimport { test } from \"node:test\";\n\ntest(\"is false\", () => {\n  assert.equal(1, 2);\n});\n",
    )?;
    // The SDK is found from the module folder upwards.
    std::os::unix::fs::symlink(repo().join("packages"), root.join("packages"))?;
    std::os::unix::fs::symlink(repo().join("node_modules"), root.join("node_modules"))?;
    std::fs::copy(repo().join(".nvmrc"), root.join(".nvmrc"))?;
    let dir = copy.display().to_string();
    let (status, out, err) = zn(&["test", &dir]);
    assert_eq!((status, err.as_str()), (1, ""), "{out}");
    assert!(
        out.contains("tests/models/zz_broken.test.ts\n  FAIL is false\n"),
        "{out}"
    );
    assert!(
        out.contains("at tests/models/zz_broken.test.ts:5:"),
        "{out}"
    );
    assert!(
        out.contains(" 1 failed, 0 skipped (base in the engine)\n"),
        "{out}"
    );
    drop(guard);
    Ok(())
}

/// A scratch folder, removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
