use std::collections::BTreeSet;

use super::*;
use crate::manifest::MAX_VIEW_ID_BYTES;

fn policy() -> &'static ViewPolicy {
    view_policy().unwrap_or_else(|e| panic!("{e}"))
}

/// Vue's `hyphenate`: an upper-case letter becomes `-` and its lower case.
fn hyphenate(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[test]
fn the_sdk_file_reads_as_a_policy_and_is_read_once() {
    let first = policy();
    assert!(std::ptr::eq(first, policy()));
    assert_eq!(first.url_schemes, ["https", "http", "mailto", "tel"]);
    assert_eq!(first.global_prefixes, ["aria-", "data-"]);
    assert_eq!(
        first.set_refused,
        ["id", "for", "slot", "else", "else-if", "model"]
    );
}

#[test]
fn an_unknown_or_missing_key_in_the_policy_is_refused() {
    let mut value: serde_json::Value =
        serde_json::from_str(VIEW_POLICY_JSON).unwrap_or_else(|e| panic!("{e}"));
    value["extra"] = serde_json::json!([]);
    let error = read(&value.to_string()).expect_err("unknown key");
    assert!(error.contains("unknown field `extra`"), "{error}");
    let mut value: serde_json::Value =
        serde_json::from_str(VIEW_POLICY_JSON).unwrap_or_else(|e| panic!("{e}"));
    value["directives"]["if"]["dynamic"] = serde_json::json!(true);
    let error = read(&value.to_string()).expect_err("unknown directive key");
    assert!(error.contains("unknown field `dynamic`"), "{error}");
    let mut value: serde_json::Value =
        serde_json::from_str(VIEW_POLICY_JSON).unwrap_or_else(|e| panic!("{e}"));
    value["grammars"]["tag"] = serde_json::json!("a|b");
    let error = read(&value.to_string()).expect_err("a grammar outside the subset");
    assert!(error.contains("outside the grammar subset"), "{error}");
    let mut value: serde_json::Value =
        serde_json::from_str(VIEW_POLICY_JSON).unwrap_or_else(|e| panic!("{e}"));
    if let Some(map) = value.as_object_mut() {
        map.remove("grammars");
    }
    let error = read(&value.to_string()).expect_err("missing");
    assert!(error.contains("missing field `grammars`"), "{error}");
}

#[test]
fn every_tag_is_in_the_tag_grammar_and_no_tag_is_both_allowed_and_refused() {
    let p = policy();
    for tag in p.html.keys().chain(&p.refused_tags) {
        assert!(p.grammars.tag.matches(tag), "{tag}");
    }
    let allowed: BTreeSet<&String> = p.html.keys().collect();
    for tag in &p.refused_tags {
        assert!(!allowed.contains(tag), "{tag} is allowed and refused");
    }
    // The elements refused by name (4.4 part 5), each with its own test on both sides.
    for tag in [
        "iframe",
        "frame",
        "frameset",
        "object",
        "embed",
        "applet",
        "base",
        "meta",
        "link",
        "script",
        "style",
        "form",
        "input",
        "textarea",
        "select",
        "button",
        "svg",
        "math",
        "noscript",
        "component",
        "slot",
        "teleport",
        "keep-alive",
        "suspense",
        "transition",
    ] {
        assert!(p.refused_tags.iter().any(|t| t == tag), "{tag}");
    }
    assert!(!allowed.iter().any(|t| *t == "template"));
}

#[test]
fn the_attribute_lists_are_disjoint_where_they_must_be() {
    let p = policy();
    let refused: BTreeSet<String> = p.refused_attributes.iter().map(|a| hyphenate(a)).collect();
    let mut allowed: Vec<&String> = p.global.iter().collect();
    allowed.extend(p.html.values().flatten());
    allowed.extend(&p.text_bindings);
    for name in allowed {
        assert!(
            !refused.contains(&hyphenate(name)),
            "{name} is allowed and refused"
        );
    }
    for name in [
        "style",
        "srcdoc",
        "is",
        "srcset",
        "ping",
        "innerHTML",
        "outerHTML",
    ] {
        assert!(p.refused_attributes.iter().any(|a| a == name), "{name}");
    }
    for name in [
        "href",
        "src",
        "action",
        "formaction",
        "xlink:href",
        "data",
        "poster",
        "cite",
        "background",
        "codebase",
    ] {
        assert!(p.url_attributes.iter().any(|a| a == name), "{name}");
    }
    assert!(p.global.iter().any(|a| a == "key") && p.global.iter().any(|a| a == "id"));
}

#[test]
fn the_directives_and_their_parts_are_the_designs() {
    let p = policy();
    let names: Vec<&str> = p.directives.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "bind", "else", "else-if", "for", "if", "memo", "model", "on", "once", "show", "slot",
            "text"
        ]
    );
    let parts = |name: &str| {
        let d = &p.directives[name];
        (d.argument, d.expression)
    };
    assert_eq!(parts("bind"), (Arity::Required, Arity::Required));
    assert_eq!(parts("on"), (Arity::Required, Arity::Optional));
    assert_eq!(parts("slot"), (Arity::Optional, Arity::Optional));
    assert_eq!(parts("else"), (Arity::None, Arity::None));
    assert_eq!(parts("once"), (Arity::None, Arity::None));
    for name in ["if", "else-if", "for", "show", "text", "memo"] {
        assert_eq!(parts(name), (Arity::None, Arity::Required), "{name}");
    }
    assert_eq!(parts("model"), (Arity::Optional, Arity::Required));
    assert!(
        p.directives["bind"].modifiers.is_empty(),
        "no .camel, .prop or .attr"
    );
    assert_eq!(p.directives["model"].modifiers, ["lazy", "number", "trim"]);
    assert!(
        ["html", "pre", "is"]
            .iter()
            .all(|d| !p.directives.contains_key(*d))
    );
}

#[test]
fn the_grammars_take_the_names_the_build_writes() {
    let g = &policy().grammars;
    assert!(g.argument.matches("modelValue") && !g.argument.matches("Model"));
    assert!(g.event.matches("update:modelValue") && !g.event.matches("a:b:c"));
    assert!(g.suffix.matches("row-id") && !g.suffix.matches("Row"));
    assert!(g.id.matches("lines_box") && !g.id.matches("lines-box") && !g.id.matches("_a"));
    assert!(
        g.id.matches(&"a".repeat(MAX_VIEW_ID_BYTES + 1)),
        "the length is a bound apart"
    );
}

/// The names of `spec/vectors/grammars.json` against the policy's own grammars, the cases the SDK
/// runs through its `RegExp` too, and the patterns outside the subset the reader refuses.
#[test]
fn the_grammars_take_and_refuse_the_shared_names() {
    let text = include_str!("../../../../../../spec/vectors/grammars.json");
    let vectors: serde_json::Value = serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}"));
    let g = &policy().grammars;
    let names = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str().map(str::to_owned))
            .collect()
    };
    let mut seen = Vec::new();
    for (name, grammar) in [
        ("tag", &g.tag),
        ("argument", &g.argument),
        ("event", &g.event),
        ("suffix", &g.suffix),
        ("id", &g.id),
    ] {
        let cases = &vectors["grammars"][name];
        let (accept, refuse) = (names(&cases["accept"]), names(&cases["refuse"]));
        assert!(!accept.is_empty() && !refuse.is_empty(), "{name}: cases");
        for n in &accept {
            assert!(grammar.matches(n), "{name} accepts {n:?}");
        }
        for n in &refuse {
            assert!(!grammar.matches(n), "{name} refuses {n:?}");
        }
        seen.push(name.to_owned());
    }
    let mut listed: Vec<String> = vectors["grammars"]
        .as_object()
        .map_or_else(Vec::new, |o| o.keys().cloned().collect());
    listed.sort();
    seen.sort();
    assert_eq!(listed, seen, "every grammar has its cases, and no more");
    let outside = names(&vectors["outside_subset"]);
    assert!(!outside.is_empty(), "outside_subset holds patterns");
    for pattern in &outside {
        assert!(
            Grammar::new(pattern).is_err(),
            "{pattern:?} is outside the subset"
        );
    }
}
