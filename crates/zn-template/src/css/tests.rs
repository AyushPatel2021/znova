use super::*;
use crate::limits::MAX_CSS_BYTES;

fn refused(src: &str) -> Problem {
    match check(src) {
        Err(p) => p,
        Ok(css) => panic!("{src:?} passed: {css:?}"),
    }
}

#[test]
fn the_example_stylesheet_passes() {
    let css = check(
        ".lead {\n  font-weight: 600;\n}\n\n.total {\n  color: var(--z-brand-accent);\n  font-weight: 600;\n}\n\n.terms {\n  color: var(--z-brand-muted);\n  font-size: 0.875em;\n}\n",
    )
    .unwrap();
    assert_eq!(
        css.classes.iter().map(String::as_str).collect::<Vec<_>>(),
        ["lead", "terms", "total"]
    );
}

#[test]
fn selectors_values_and_comments_that_pass() {
    let css = check(
        "/* header */ p, td.amount > span#x .note { color: #333; background: #fff; border: 1px solid rgb(0, 0, 0); }\n\
         table { border-collapse: collapse; width: 100%; display: table }\n\
         h1 { font-family: \"Helvetica Neue\", Arial, sans-serif; margin: 0 0 -4px; line-height: 1.5 }\n\
         .a{color:rgba(0,0,0,0.5)}",
    )
    .unwrap();
    assert!(
        css.classes.contains("amount") && css.classes.contains("note") && css.classes.contains("a")
    );
    assert!(check("").unwrap().classes.is_empty());
    assert!(check("p { }").is_ok());
}

#[test]
fn refuses_what_could_fetch_track_or_hide() {
    for (src, says) in [
        ("p { background: url(https://x/y.png) }", "url() is refused"),
        ("p { background: #fff #000 }", "a background is one colour"),
        ("p { color: Arial }", "not a colour, length"),
        ("p { background-color: url(x) }", "url() is refused"),
        (
            "p { color: expression(alert(1)) }",
            "expression() is refused",
        ),
        ("p { width: calc(1px + 2px) }", "calc() is refused"),
        ("@import 'x.css';", "at-rules"),
        ("@font-face { font-family: x }", "at-rules"),
        ("@media print { p { color: red } }", "at-rules"),
        ("p { color: \\72 ed }", "escape"),
        ("p { color: u/**/rl(x) }", "rl() is refused"),
        ("p { color: red } /* open", "never closed"),
        ("p { color: red !important }", "!important"),
        ("p { position: fixed }", "not a property"),
        ("p { behavior: x }", "not a property"),
        ("p { display: flex }", "not a display"),
        ("p { color: var(--other) }", "not a brand colour"),
        ("p { color: #12 }", "not a hex colour"),
        ("p { color: Red }", "not a colour, length"),
        ("p { width: 10vw }", "not a colour, length"),
        ("p { color: rgb(a, b, c) }", "colour of numbers"),
        ("p { content: \"x\" }", "not a property"),
        ("p { color: \"red\" }", "quoted string"),
        ("p { font-family: \"a;b\" }", "never closed"),
        ("p { font-family: \"a.b\" }", "font family name"),
        ("p { font-family: \"open }", "never closed"),
        ("p { color: rgb(0,0,0 }", "never closed"),
        ("p { color }", "not property: value"),
        ("p { color: }", "has no value"),
        ("a:hover { color: red }", "selects \"a:hover\""),
        ("* { color: red }", "selects \"*\""),
        ("p[title] { color: red }", "selects \"p[title]\""),
        ("script { color: red }", "selects \"script\""),
        ("p.Lead { color: red }", "not a class or id name"),
        ("p. { color: red }", "not a class or id name"),
        ("> p { color: red }", "nothing before it"),
        ("p > { color: red }", "ends with >"),
        ("p, { color: red }", "empty selector"),
        ("p { color: red", "never closed"),
        ("p { a { color: red } }", "never closed"),
        ("p color: red; }", "no { ... } block"),
        ("p { color: red\u{7} }", "control character"),
    ] {
        let p = refused(src);
        assert_eq!(p.code, Code::Markup, "{src:?}");
        assert!(p.message.contains(says), "{src:?}: {}", p.message);
        assert!(p.fix.is_some(), "{src:?}");
    }
}

#[test]
fn comments_keep_places() {
    let p = refused("/* one\n two */\np { position: fixed }");
    assert_eq!(p.pos.map(|p| p.line), Some(3));
}

#[test]
fn the_size_limit_is_exact() {
    let rule = "p { color: red }\n";
    let mut at = rule.repeat(MAX_CSS_BYTES / rule.len());
    at.push_str(&" ".repeat(MAX_CSS_BYTES - at.len()));
    assert_eq!(at.len(), MAX_CSS_BYTES);
    assert!(check(&at).is_ok());
    at.push(' ');
    assert_eq!(refused(&at).pos, None);
}

#[test]
fn numbers_and_words() {
    for n in ["0", "1.5", ".5", "-4px", "100%", "1.25em", "2rem", "12pt"] {
        assert!(is_number(n), "{n}");
    }
    for n in ["", "-", "1.", "1.2.3", "px", "1x", "a1"] {
        assert!(!is_number(n), "{n}");
    }
    assert!(is_ident("a-b_1") && !is_ident("1a") && !is_ident(""));
    assert!(matches!(
        word_token("inline-block", false),
        Ok(Token::Word(_))
    ));
    assert!(word_token("a--b", false).is_err());
    assert!(word_token("Arial", true).is_ok() && word_token("Arial", false).is_err());
}
