use serde_json::json;

use super::*;
use crate::tests::{Scratch, manifest, write_module, zn};

const LOCK: &str = r#"{"format": 1, "models": {}, "retired_models": [], "extensions": []}"#;

fn repo() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A module `shop` with one model whose string field lacks `pii`, and its model source file.
fn faulty(root: &Path) -> std::path::PathBuf {
    let mut m = manifest("shop", &[]);
    m["models"] = json!([{"id": "shop:item", "stable_id": 1, "label": "Item", "help": "An item",
        "fields": [{"name": "title", "stable_id": 1, "label": "Title", "help": "Title",
                    "type": {"kind": "string", "max": 10}}]}]);
    let dir = write_module(root, "shop", &m, None);
    let write = || -> std::io::Result<()> {
        std::fs::write(dir.join("schema.lock.json"), LOCK)?;
        std::fs::create_dir_all(dir.join("models"))?;
        std::fs::write(
            dir.join("models/item.ts"),
            "import { f, model } from \"@znova/sdk\";\n\nexport const Item = model(\"shop:item\", {\n  label: \"Item\",\n  help: \"An item\",\n  fields: {\n    title: f.string(\"Title\").help(\"Title\").max(10),\n  },\n});\n",
        )
    };
    if let Err(e) = write() {
        panic!("{e}");
    }
    dir
}

/// A module `calc` whose bundle loads in Node.js but not in the engine (no `Date` there).
fn engine_only(root: &Path, bundle: &str) -> std::path::PathBuf {
    let mut m = manifest("calc", &[]);
    m["logic"] = json!({"file": "dist/logic.js",
        "sha256": zn_install::bundle::sha256_hex(bundle.as_bytes()),
        "exports": ["total"], "files": [{"path": "logic/total.ts", "line": 1}]});
    write_module(root, "calc", &m, Some(bundle))
}

#[test]
fn the_base_module_is_clean() {
    let (status, out, err) = zn(&["check", "modules/base"], &repo(), &[]);
    assert_eq!((status, err.as_str()), (0, ""), "{out}");
    assert_eq!(
        out,
        "1 module(s) checked (base): 0 error(s), 0 warning(s)\n"
    );
    let (status, out, _) = zn(&["check", "--json"], &repo().join("modules/base"), &[]);
    assert_eq!((status, out.as_str()), (0, "[]\n"));
}

#[test]
fn engine_findings_point_at_the_source_line() {
    let s = Scratch::new("checkfail");
    let dir = faulty(s.path());
    let reports = check(
        &[modules::load(&dir).unwrap_or_else(|e| panic!("{e}"))],
        s.path(),
    );
    let pii = reports.iter().find(|r| r.pointer.ends_with("/pii"));
    let Some(r) = pii else {
        panic!("no pii finding in {reports:?}");
    };
    assert!(r.error);
    assert_eq!(
        (r.file.as_str(), r.line),
        ("shop/models/item.ts", Some(7)),
        "{r:?}"
    );
    assert!(r.code.starts_with("ZN-E"), "{r:?}");
    assert!(r.fix.is_some());
    let (status, out, _) = zn(&["check", "shop"], s.path(), &[]);
    assert_eq!(status, 1);
    assert!(
        out.contains(&format!("shop/models/item.ts:7: error {} [shop ", r.code)),
        "{out}"
    );
    assert!(out.contains("  fix: "), "{out}");
    // The model grants no role access either: a warning at the model line.
    assert!(
        out.contains("shop/models/item.ts:3: warning ZN-E172"),
        "{out}"
    );
    assert!(out.ends_with("1 error(s), 1 warning(s)\n"), "{out}");
    let (status, out, _) = zn(&["check", "shop", "--json"], s.path(), &[]);
    assert_eq!(status, 1);
    let list: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
    let first = list
        .as_array()
        .and_then(|l| l.iter().find(|f| f["pointer"] == r.pointer.as_str()));
    let Some(first) = first else {
        panic!("{out}");
    };
    assert_eq!(first["severity"], "error");
    assert_eq!(first["file"], "shop/models/item.ts");
    assert_eq!(first["line"], 7);
}

#[test]
fn a_bundle_that_does_not_load_in_the_engine_is_an_error_at_its_line() {
    let s = Scratch::new("checkbundle");
    let dir = engine_only(
        s.path(),
        "export function total(batch) { return { cols: {} }; }\nconst started = Date.now();\n",
    );
    let reports = check(
        &[modules::load(&dir).unwrap_or_else(|e| panic!("{e}"))],
        s.path(),
    );
    assert_eq!(reports.len(), 1, "{reports:?}");
    let r = &reports[0];
    assert_eq!(r.code, "ZN-M074");
    assert_eq!((r.file.as_str(), r.line), ("calc/logic/total.ts", Some(2)));
    assert!(r.message.contains("Date"), "{r:?}");
    assert!(r.fix.as_deref().is_some_and(|f| f.contains("QuickJS")));
    let (status, out, _) = zn(&["check", "calc"], s.path(), &[]);
    assert_eq!(status, 1);
    assert!(
        out.starts_with("calc/logic/total.ts:2: error ZN-M074 [calc] "),
        "{out}"
    );
}

#[test]
fn stale_and_incomplete_bundles_are_errors() {
    let s = Scratch::new("checkstale");
    let dir = engine_only(
        s.path(),
        "export function total(b) { return { cols: {} }; }\n",
    );
    if let Err(e) = std::fs::write(dir.join("dist/logic.js"), "export function other() {}\n") {
        panic!("{e}");
    }
    let r = check(
        &[modules::load(&dir).unwrap_or_else(|e| panic!("{e}"))],
        s.path(),
    );
    assert_eq!(
        r.iter().map(|r| r.code.as_str()).collect::<Vec<_>>(),
        ["ZN-M073"]
    );
    assert_eq!(r[0].file, "calc/dist/logic.js");
    assert!(r[0].fix.as_deref().is_some_and(|f| f.contains("zn build")));
    let other = Scratch::new("checkexports");
    let dir = engine_only(other.path(), "export function other() {}\n");
    let r = check(
        &[modules::load(&dir).unwrap_or_else(|e| panic!("{e}"))],
        other.path(),
    );
    assert!(r.iter().any(|r| r.code == "ZN-M075"), "{r:?}");
}

#[test]
fn files_outside_the_working_folder_stay_absolute() {
    let s = Scratch::new("checkabs");
    let dir = engine_only(s.path(), "export function other() {}\n");
    let elsewhere = Path::new("/nonexistent-cwd");
    let r = check(
        &[modules::load(&dir).unwrap_or_else(|e| panic!("{e}"))],
        elsewhere,
    );
    assert!(r.iter().all(|r| Path::new(&r.file).is_absolute()), "{r:?}");
    let mut out = Vec::new();
    let report = Report {
        code: "ZN-E100".to_owned(),
        error: false,
        module: "m".to_owned(),
        file: "f.ts".to_owned(),
        line: None,
        pointer: String::new(),
        message: "text".to_owned(),
        fix: None,
    };
    if let Err(e) = write_text(&mut out, &report) {
        panic!("{e}");
    }
    assert_eq!(
        String::from_utf8_lossy(&out),
        "f.ts: warning ZN-E100 [m] text\n"
    );
    assert_eq!(report.to_json()["severity"], "warning");
}
