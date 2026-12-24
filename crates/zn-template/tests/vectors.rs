//! The shared template vectors (`spec/vectors/template.json`): the slot grammar, the asset names and
//! the markup zn-template reads alone. The SDK's tests read the same slots and asset names.

use serde_json::Value as Json;
use zn_template::slots::{self, TextKind};
use zn_template::tree::{self, Kind, is_asset_name};

const VECTORS: &str = include_str!("../../../spec/vectors/template.json");

fn vectors(key: &str) -> Vec<Json> {
    let all: Json =
        serde_json::from_str(VECTORS).unwrap_or_else(|e| panic!("the vectors are not JSON: {e}"));
    all[key]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("{key} is not a list of vectors"))
}

fn text<'a>(v: &'a Json, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_else(|| panic!("{key} in {v}"))
}

#[test]
fn slots_follow_the_shared_grammar() {
    let cases = vectors("slots");
    assert!(cases.len() >= 20);
    for v in &cases {
        let src = text(v, "text");
        let got = slots::parse(src, TextKind::Subject)
            .ok()
            .map(|s| s.into_iter().map(|s| s.path.join(".")).collect::<Vec<_>>());
        let want = v["slots"].as_array().map(|l| {
            l.iter()
                .filter_map(|p| p.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        });
        assert_eq!(got, want, "{src:?}");
        // A file name reads the same grammar.
        assert_eq!(
            slots::parse(src, TextKind::Filename).is_ok(),
            want.is_some(),
            "{src:?} as a file name"
        );
    }
}

#[test]
fn asset_names_follow_the_shared_rule() {
    for v in &vectors("assets") {
        let name = text(v, "name");
        assert_eq!(
            is_asset_name(name),
            v["ok"].as_bool() == Some(true),
            "{name:?}"
        );
    }
}

#[test]
fn markup_is_read_as_the_vectors_say() {
    for v in &vectors("markup") {
        let src = text(v, "src");
        let kind = match text(v, "kind") {
            "mail" => Kind::Mail,
            "text" => Kind::Text,
            "report" => Kind::Report,
            "shared" => Kind::Shared,
            other => panic!("unknown kind {other}"),
        };
        let got = tree::parse(src, kind)
            .err()
            .and_then(|p| p.first().map(|p| p.code.as_str()));
        assert_eq!(got, v["code"].as_str(), "{src:?} as {kind:?}");
    }
}
