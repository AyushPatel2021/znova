//! The shared views vectors (`spec/vectors/views.json`, docs/decisions.md 4.4 part 3): every case
//! whose side is `both` or `check`, its module entries added to the fixtures of the same name, run
//! through `zn check`, which must find exactly the expected finding (code, module, pointer and
//! severity) or none. A case of side `build` is the SDK's alone (a file's blocks, which the manifest
//! never holds); the count of each side is pinned so none is skipped silently.

mod common;

use common::{all_json, manifest};
use serde_json::Value as Json;
use zn_engine::check::{Finding, Severity, check};

const VECTORS: &str = include_str!("../../../spec/vectors/views.json");

/// The fixtures with `case`'s entries added: a view entry to `views`, a patch entry (one with
/// `ops`) to `view_patches`, each list sorted by id as the build writes it.
fn manifests(case: &Json) -> Vec<Json> {
    let mut m = all_json();
    for module in case["modules"].as_array().into_iter().flatten() {
        let name = module["module"]
            .as_str()
            .unwrap_or_else(|| panic!("{module}"));
        let fixture = m
            .iter_mut()
            .find(|f| f["module"]["name"] == name)
            .unwrap_or_else(|| panic!("no fixture module {name}"));
        for file in module["files"].as_array().into_iter().flatten() {
            let entry = file["entry"].clone();
            let key = if entry.get("ops").is_some() {
                "view_patches"
            } else {
                "views"
            };
            let list = fixture
                .as_object_mut()
                .unwrap_or_else(|| panic!("a fixture is an object"))
                .entry(key)
                .or_insert_with(|| Json::Array(Vec::new()));
            let items = list
                .as_array_mut()
                .unwrap_or_else(|| panic!("{key} is a list"));
            items.push(entry);
            items.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        }
    }
    m
}

fn run(case: &Json) -> Vec<Finding> {
    let manifests: Vec<_> = manifests(case).into_iter().map(manifest).collect();
    check(&manifests)
}

#[test]
fn every_check_case_finds_exactly_what_it_expects() {
    let vectors: Json = serde_json::from_str(VECTORS).unwrap_or_else(|e| panic!("views.json: {e}"));
    let cases = vectors["cases"]
        .as_array()
        .unwrap_or_else(|| panic!("views.json has cases"));
    let (mut both, mut only_check, mut build) = (0, 0, 0);
    let mut failed = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap_or_default();
        match case["side"].as_str() {
            Some("both") => both += 1,
            Some("check") => only_check += 1,
            Some("build") => {
                build += 1;
                continue;
            }
            other => panic!("{name}: side {other:?}"),
        }
        let found = run(case);
        let expect = &case["expect"];
        let ok = if expect == "ok" {
            found.is_empty()
        } else {
            let severity = match expect["severity"].as_str() {
                Some("warning") => Severity::Warning,
                _ => Severity::Error,
            };
            matches!(found.as_slice(), [f] if f.code == expect["code"]
                && f.module == expect["module"]
                && f.pointer == expect["pointer"]
                && f.severity == severity)
        };
        if !ok {
            failed.push(format!("{name}: expected {expect}, found {found:#?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
    assert_eq!(
        (both, only_check, build),
        (33, 6, 1),
        "the cases of each side"
    );
}
