use super::*;

fn grammar(pattern: &str) -> Grammar {
    Grammar::new(pattern).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn a_tag_grammar_takes_kebab_case_and_nothing_else() {
    let tag = grammar("[a-z][a-z0-9]*(-[a-z0-9]+)*");
    for name in [
        "a",
        "h1",
        "field",
        "action-button",
        "mail-timeline-2",
        "x-1-2",
    ] {
        assert!(tag.matches(name), "{name}");
    }
    for name in [
        "",
        "1a",
        "Field",
        "actionButton",
        "action--button",
        "action-",
        "-action",
        "a_b",
        "a b",
        "é",
    ] {
        assert!(!tag.matches(name), "{name}");
    }
}

#[test]
fn an_event_grammar_takes_one_colon_part() {
    let event = grammar("[a-z][a-zA-Z0-9-]*(:[a-z][a-zA-Z0-9-]*)?");
    for name in [
        "click",
        "update:modelValue",
        "row-click",
        "update:model-value",
    ] {
        assert!(event.matches(name), "{name}");
    }
    for name in ["update:", ":x", "a:b:c", "Click", "update:Model", "a::b"] {
        assert!(!event.matches(name), "{name}");
    }
}

#[test]
fn every_repetition_and_a_class_with_a_literal_hyphen() {
    let g = grammar("ab?c*(de)+[-x_]");
    for name in ["ade-", "abde_", "acccdedex", "abcdede-"] {
        assert!(g.matches(name), "{name}");
    }
    for name in ["a", "ab", "ade", "abbde-", "adex-", "ad-"] {
        assert!(!g.matches(name), "{name}");
    }
    let trailing = grammar("[a-]+");
    assert!(trailing.matches("a-a-") && !trailing.matches("b"));
    let range_then_hyphen = grammar("[0-9-]+");
    assert!(range_then_hyphen.matches("1-2") && !range_then_hyphen.matches("a"));
}

#[test]
fn a_nested_repetition_matches_in_linear_steps() {
    // A pattern a backtracking matcher takes exponential time on; stepped states never do.
    let g = grammar("(a+)+b");
    let long = "a".repeat(10_000);
    assert!(!g.matches(&long));
    assert!(g.matches(&format!("{long}b")));
}

#[test]
fn a_pattern_outside_the_subset_is_refused_with_its_place() {
    for (pattern, at, reason) in [
        ("", 0, "a grammar is never empty"),
        ("a.b", 1, "outside the grammar subset"),
        ("a|b", 1, "outside the grammar subset"),
        ("^a", 0, "outside the grammar subset"),
        ("a$", 1, "outside the grammar subset"),
        ("\\d", 0, "outside the grammar subset"),
        ("a{2}", 1, "outside the grammar subset"),
        ("[^a]", 1, "a negated class"),
        ("[]", 1, "an empty class"),
        ("[a", 0, "a class is never closed"),
        ("[a-", 0, "a class is never closed"),
        ("[z-a]", 3, "a range out of order"),
        ("[[]", 1, "outside the grammar subset"),
        ("()", 0, "an empty group"),
        ("(a", 0, "a group is never closed"),
        ("a)", 1, "a character out of place"),
        ("*a", 0, "a character out of place"),
        ("a**", 2, "a repetition repeated"),
        ("a+?", 2, "a repetition repeated"),
        ("]", 0, "a character out of place"),
    ] {
        let error = Grammar::new(pattern).expect_err(pattern);
        assert_eq!((error.at, error.reason), (at, reason), "{pattern}");
        assert!(error.to_string().contains(reason));
    }
}

#[test]
fn a_grammar_reads_and_writes_as_its_pattern() {
    let g: Grammar = serde_json::from_str(r#""[a-z]+""#).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(g.pattern(), "[a-z]+");
    assert_eq!(format!("{g:?}"), r#"Grammar("[a-z]+")"#);
    assert_eq!(
        serde_json::to_string(&g).unwrap_or_else(|e| panic!("{e}")),
        r#""[a-z]+""#
    );
    let refused = serde_json::from_str::<Grammar>(r#""a|b""#).expect_err("refused");
    assert!(refused.to_string().contains("outside the grammar subset"));
}
