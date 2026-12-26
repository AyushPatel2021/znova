//! The shared views vectors (`spec/vectors/views.json`, docs/decisions.md 4.4 part 3): every case
//! whose side is `both` or `check`, its module entries added to the fixtures of the same name, run
//! through `zn check`, which must find exactly the expected finding (code, module, pointer and
//! severity) or none. A case of side `build` is the SDK's alone (a file's blocks, which the manifest
//! never holds); the count of each side is pinned so none is skipped silently.

mod common;

use common::{all_json, expand_fill, manifest};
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
            let mut file = file.clone();
            expand_fill(&mut file).unwrap_or_else(|e| panic!("{}: fill: {e}", case["name"]));
            let entry = file["entry"].take();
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

/// A vector file holding `source` and `entry`, with `fill` when given.
fn fill_file(source: &str, entry: Json, fill: Option<Json>) -> Json {
    let mut file = serde_json::json!({"source": source, "entry": entry});
    if let Some(fill) = fill {
        file["fill"] = fill;
    }
    file
}

#[test]
fn the_fill_form_expands_the_source_and_the_entry_in_place() {
    let node = serde_json::json!({"tag": "b", "line": 3});
    let fill = serde_json::json!({"times": 3, "source": "<b/>$&$$", "node": node});
    let entry = serde_json::json!({"template": [{"tag": "div", "children": [
        {"tag": "i"}, {"fill": true}, {"tag": "u"}]}]});
    let mut file = fill_file(
        "<template>\n<div><i/>@@fill@@<u/></div>\n</template>\n",
        entry,
        Some(fill),
    );
    assert_eq!(expand_fill(&mut file), Ok(()));
    // Taken literally: no replacement pattern is read.
    assert_eq!(
        file["source"],
        "<template>\n<div><i/><b/>$&$$<b/>$&$$<b/>$&$$<u/></div>\n</template>\n"
    );
    let children = file["entry"]["template"][0]["children"].clone();
    assert_eq!(
        children,
        serde_json::json!([{"tag": "i"}, node, node, node, {"tag": "u"}])
    );
    // Zero copies leave the list without the mark; `content` and `template` are node lists too.
    for key in ["template", "content"] {
        let fill = serde_json::json!({"times": 0, "source": "<b/>", "node": {"tag": "b"}});
        let entry = serde_json::json!({ key: [{"fill": true}] });
        let mut file = fill_file("@@fill@@", entry, Some(fill));
        assert_eq!(expand_fill(&mut file), Ok(()), "{key}");
        assert_eq!(file["source"], "");
        assert_eq!(file["entry"][key], serde_json::json!([]));
    }
    // The copies are not walked again, so a node holding a mark is copied as it is.
    let marked = serde_json::json!({"tag": "b", "children": [{"fill": true}]});
    let fill = serde_json::json!({"times": 2, "source": "x", "node": marked});
    let mut file = fill_file(
        "@@fill@@",
        serde_json::json!({"template": [{"fill": true}]}),
        Some(fill),
    );
    assert_eq!(expand_fill(&mut file), Ok(()));
    assert_eq!(
        file["entry"]["template"],
        serde_json::json!([marked, marked])
    );
    // A file without fill and without marks is left as it is.
    let plain = fill_file(
        "<template>\n<b/>\n</template>\n",
        serde_json::json!({"template": []}),
        None,
    );
    let mut same = plain.clone();
    assert_eq!(expand_fill(&mut same), Ok(()));
    assert_eq!(same, plain);
}

#[test]
fn each_malformed_fill_fails_the_case() {
    let good = serde_json::json!({"times": 2, "source": "<b/>", "node": {"tag": "b"}});
    let one = serde_json::json!({"template": [{"fill": true}]});
    let cases = [
        (
            "@@fill@@",
            one.clone(),
            None,
            "a fill mark in a file without fill",
        ),
        ("x", one.clone(), None, "a fill mark in a file without fill"),
        (
            "@@fill@@",
            serde_json::json!({"template": []}),
            None,
            "a fill mark in a file without fill",
        ),
        (
            "@@fill@@",
            one.clone(),
            Some(serde_json::json!({"times": -1, "source": "", "node": {}})),
            "fill times is not a whole number from 0",
        ),
        (
            "@@fill@@",
            one.clone(),
            Some(serde_json::json!({"times": 1.5, "source": "", "node": {}})),
            "fill times is not a whole number from 0",
        ),
        (
            "@@fill@@",
            one.clone(),
            Some(serde_json::json!({"times": 1, "source": 3, "node": {}})),
            "fill source is not text",
        ),
        (
            "@@fill@@",
            one.clone(),
            Some(serde_json::json!({"times": 1, "source": "", "node": "b"})),
            "fill node is not an object",
        ),
        (
            "x",
            one.clone(),
            Some(good.clone()),
            "0 source marks, not one",
        ),
        (
            "@@fill@@@@fill@@",
            one.clone(),
            Some(good.clone()),
            "2 source marks, not one",
        ),
        (
            "@@fill@@",
            serde_json::json!({"template": []}),
            Some(good.clone()),
            "0 entry marks, not one",
        ),
        (
            "@@fill@@",
            serde_json::json!({"template": [{"fill": true}], "content": [{"fill": true}]}),
            Some(good.clone()),
            "2 entry marks, not one",
        ),
        // Outside a node list: an attribute value, a list under another key, a list in a list.
        (
            "@@fill@@",
            serde_json::json!({"attributes": {"title": {"fill": true}}}),
            Some(good.clone()),
            "the entry mark is not in a list of nodes",
        ),
        (
            "@@fill@@",
            serde_json::json!({"ops": [{"fill": true}]}),
            Some(good.clone()),
            "the entry mark is not in a list of nodes",
        ),
        (
            "@@fill@@",
            serde_json::json!({"template": [[{"fill": true}]]}),
            Some(good.clone()),
            "the entry mark is not in a list of nodes",
        ),
    ];
    for (source, entry, fill, why) in cases {
        let mut file = fill_file(source, entry.clone(), fill);
        assert_eq!(
            expand_fill(&mut file),
            Err(why.to_owned()),
            "{source} {entry}"
        );
    }
}
