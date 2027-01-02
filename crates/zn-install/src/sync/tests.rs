use serde_json::json;

use super::*;

fn manifest(name: &str, version: &str, logic: Option<&str>) -> Manifest {
    let mut value = json!({
        "format": 1,
        "module": {"name": name, "version": version, "framework": "^0.1", "label": "Mod",
                   "summary": "Mod"},
        "models": [{"id": format!("{name}:item"), "stable_id": 1, "label": "Item",
                    "help": "An item", "fields": [
            {"name": "amount", "stable_id": 1, "label": "Amount", "help": "Amount",
             "type": {"kind": "int"}}]}]
    });
    if let Some(sha) = logic {
        value["logic"] = json!({"file": "logic.js", "sha256": sha, "exports": [], "files": []});
    }
    serde_json::from_value(value).unwrap_or_else(|e| panic!("{e}"))
}

fn file(module: &str, kind: Kind, name: &str, text: &str) -> RawFile {
    RawFile {
        module: module.to_owned(),
        kind,
        name: name.to_owned(),
        text: text.to_owned(),
    }
}

fn k(code: &str, target: &[Manifest], shipped: &[RawFile], demo: bool) -> String {
    key(code, target, shipped, demo).unwrap_or_else(|e| panic!("{e}"))
}

fn base() -> (Vec<Manifest>, Vec<RawFile>) {
    (
        vec![
            manifest("alpha", "1.0.0", Some(&"a".repeat(64))),
            manifest("beta", "1.0.0", None),
        ],
        vec![
            file("alpha", Kind::Data, "item.json", "[1]"),
            file("beta", Kind::Demo, "item.json", "[2]"),
        ],
    )
}

#[test]
fn the_same_target_gives_the_same_key_in_any_order() {
    let (target, shipped) = base();
    let first = k("c", &target, &shipped, false);
    assert_eq!(first.len(), 64);
    assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
    let mut target_rev = target.clone();
    target_rev.reverse();
    let mut shipped_rev = shipped.clone();
    shipped_rev.reverse();
    assert_eq!(k("c", &target_rev, &shipped_rev, false), first);
    assert_eq!(k("c", &target, &shipped, false), first, "stable");
}

#[test]
fn every_input_a_tenant_does_not_hold_changes_the_key() {
    let (target, shipped) = base();
    let first = k("c", &target, &shipped, false);
    let mut changed: Vec<(&str, String)> = Vec::new();
    changed.push(("code", k("d", &target, &shipped, false)));
    changed.push(("demo", k("c", &target, &shipped, true)));
    let mut t = target.clone();
    t[0] = manifest("alpha", "1.1.0", Some(&"a".repeat(64)));
    changed.push(("manifest", k("c", &t, &shipped, false)));
    let mut t = target.clone();
    t[0] = manifest("alpha", "1.0.0", Some(&"b".repeat(64)));
    changed.push(("logic", k("c", &t, &shipped, false)));
    let mut t = target.clone();
    t.push(manifest("gamma", "1.0.0", None));
    changed.push(("module added", k("c", &t, &shipped, false)));
    changed.push(("module removed", k("c", &target[..1], &shipped, false)));
    let mut s = shipped.clone();
    s[0].text = "[1, 3]".to_owned();
    changed.push(("data file changed", k("c", &target, &s, false)));
    let mut s = shipped.clone();
    s.push(file("alpha", Kind::Data, "other.json", "[]"));
    changed.push(("data file added", k("c", &target, &s, false)));
    changed.push(("data file removed", k("c", &target, &shipped[1..], false)));
    let mut s = shipped.clone();
    s[0].name = "renamed.json".to_owned();
    changed.push(("data file renamed", k("c", &target, &s, false)));
    for (what, key) in &changed {
        assert_ne!(key, &first, "{what}");
    }
    let mut all: Vec<&String> = changed.iter().map(|(_, k)| k).collect();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), changed.len(), "every change gives its own key");
}

#[test]
fn demo_files_count_only_when_they_load() {
    let (target, shipped) = base();
    let mut s = shipped.clone();
    s[1].text = "[2, 4]".to_owned();
    assert_eq!(
        k("c", &target, &s, false),
        k("c", &target, &shipped, false),
        "a demo file a run does not load does not matter"
    );
    assert_ne!(
        k("c", &target, &s, true),
        k("c", &target, &shipped, true),
        "it does when it loads"
    );
}

#[test]
fn parts_never_run_together() {
    // "ab" + "c" and "a" + "bc" are two different files of one module.
    let target = vec![manifest("alpha", "1.0.0", None)];
    let one = [file("alpha", Kind::Data, "ab", "c")];
    let two = [file("alpha", Kind::Data, "a", "bc")];
    assert_ne!(k("c", &target, &one, false), k("c", &target, &two, false));
}

/// The files of this crate's `src/` outside the data half, each with the reason it writes nothing a
/// tenant keeps (or nothing a run of the same target could write differently).
const OUTSIDE: [(&str, &str); 14] = [
    ("apply.rs", "the schema half: once per database, every run"),
    (
        "bridges.rs",
        "what a release records of waiting bridges, for the schema half",
    ),
    (
        "bundle.rs",
        "checks a bundle; its text is in the key through logic.sha256",
    ),
    ("error.rs", "the errors"),
    (
        "fit.rs",
        "compares the installed release with a target; writes nothing",
    ),
    (
        "pages.rs",
        "how recompute pages are cut, not what they write",
    ),
    ("release.rs", "the schema half's release records"),
    ("retrying.rs", "when a transaction is tried again"),
    (
        "schema.rs",
        "framework tables, applied once through the migration ledger",
    ),
    (
        "source.rs",
        "reads the module path; what it reads is in the key",
    ),
    (
        "steps.rs",
        "the schema half's release records: the steps of a plan, stored and read back",
    ),
    ("sync.rs", "the key itself"),
    (
        "newer.rs",
        "the texts of a refusal on a newer database; writes nothing",
    ),
    (
        "stand.rs",
        "where a target stands against the releases; writes nothing",
    ),
];

/// Every `.rs` file under `dir`, as a path relative to `root` with `/` separators.
fn rust_files(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    for entry in entries {
        let path = entry.unwrap_or_else(|e| panic!("{e}")).path();
        if path.is_dir() {
            rust_files(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let relative = path.strip_prefix(root).unwrap_or_else(|e| panic!("{e}"));
            let parts: Vec<String> = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push(parts.join("/"));
        }
    }
}

#[test]
fn every_file_of_the_crate_is_in_the_data_half_or_says_why_not() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &src, &mut files);
    let inside: Vec<&str> = SOURCES.iter().map(|(path, _)| *path).collect();
    let outside: Vec<&str> = OUTSIDE.iter().map(|(path, _)| *path).collect();
    // Test modules (`x/tests.rs`) compile only into tests.
    let tests = |f: &str| f.ends_with("/tests.rs");
    let mut unknown: Vec<&String> = files
        .iter()
        .filter(|f| !tests(f) && !inside.contains(&f.as_str()) && !outside.contains(&f.as_str()))
        .collect();
    unknown.sort_unstable();
    assert!(
        unknown.is_empty(),
        "{unknown:?}: add each to sync::SOURCES when its code decides what a tenant's data half \
         writes, else to OUTSIDE with the reason"
    );
    for path in inside.iter().chain(&outside) {
        assert!(
            files.iter().any(|f| f == path),
            "{path} is gone: drop it here"
        );
        assert!(
            !(inside.contains(path) && outside.contains(path)),
            "{path} twice"
        );
    }
    for (path, text) in SOURCES {
        let on_disk = std::fs::read_to_string(src.join(path)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(text, on_disk, "{path}: the compiled-in text is the file");
    }
}

#[test]
fn the_code_is_the_crate_version_the_sync_version_and_the_sources() {
    let code = code();
    let prefix = format!("{}+{SYNC_VERSION}+", env!("CARGO_PKG_VERSION"));
    let sha = code
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("{code}"));
    assert_eq!(sha.len(), 64, "{code}");
    assert!(
        sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "{code}"
    );
    assert_eq!(code, super::code(), "stable");
    // The statement texts count: the same sources with another statement give another SHA-256.
    let mut h = Sha256::new();
    for (path, text) in SOURCES {
        length_prefixed(&mut h, path.as_bytes());
        length_prefixed(&mut h, text.as_bytes());
    }
    for text in zn_sql::queue::install_statements() {
        length_prefixed(&mut h, b"zn_sql::queue");
        length_prefixed(&mut h, text.as_bytes());
    }
    assert_eq!(sha, hex(&h.finalize()), "sources then statements");
}
