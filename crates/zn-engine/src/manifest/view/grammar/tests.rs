use super::*;

fn grammar(pattern: &str) -> Grammar {
    Grammar::new(pattern).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn a_name_matches_only_whole() {
    // The policy's own grammars are run over `spec/vectors/grammars.json` (`policy/tests.rs`);
    // these patterns test the matcher alone.
    let g = grammar("x[0-9]+(-y)?");
    for name in ["x1", "x12-y", "x0"] {
        assert!(g.matches(name), "{name}");
    }
    for name in ["", "x", "x1-", "x1-yy", "ax1", "x1 ", "X1", "x١"] {
        assert!(!g.matches(name), "{name}");
    }
}

#[test]
fn a_name_past_the_bound_matches_nothing() {
    let g = grammar("[a-z]+");
    assert!(g.matches(&"a".repeat(MAX_MATCH_BYTES)));
    assert!(!g.matches(&"a".repeat(MAX_MATCH_BYTES + 1)));
    // Bytes, not characters: a name of 4,095 bytes and one two-byte character is past it.
    let any = grammar("[a-zé]+");
    assert!(!any.matches(&format!("{}é", "a".repeat(MAX_MATCH_BYTES - 1))));
    assert!(any.matches(&format!("{}é", "a".repeat(MAX_MATCH_BYTES - 2))));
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
    let long = "a".repeat(MAX_MATCH_BYTES - 1);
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
        ("[--z]", 2, "a hyphen in a class is only first or last"),
        ("[a-c-e]", 4, "a hyphen in a class is only first or last"),
        ("[a--]", 3, "a hyphen in a class is only first or last"),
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
