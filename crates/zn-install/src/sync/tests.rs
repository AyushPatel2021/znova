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

#[test]
fn the_code_is_the_crate_version_and_the_sync_version() {
    assert_eq!(
        code(),
        format!("{}+{SYNC_VERSION}", env!("CARGO_PKG_VERSION"))
    );
}
