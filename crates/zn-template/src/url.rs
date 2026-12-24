//! The static check of a link written in a template (docs/decisions.md 7.24 part 6): the value the
//! markup reader decoded is preprocessed the way a browser or mail client reads it (leading and
//! trailing white space and C0 controls stripped, tabs and line breaks inside removed), then its scheme
//! must be one of [`SCHEMES`], compared without case. A relative or protocol-relative value is refused,
//! since a mail has no base address. The full WHATWG parse and its serialised output come with the
//! writers (TP2), behind this same function.

/// The schemes a link may use.
pub const SCHEMES: [&str; 5] = ["https", "http", "mailto", "tel", "cid"];

/// Check a static `href`.
///
/// # Errors
/// Why the value is refused.
pub fn static_href(value: &str) -> Result<(), String> {
    let trimmed = value.trim_matches(|c: char| c <= ' ');
    let cleaned: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    if cleaned.is_empty() {
        return Err("the link is empty".to_owned());
    }
    if cleaned.starts_with("//") {
        return Err("a protocol-relative link has no scheme".to_owned());
    }
    let Some((scheme, rest)) = cleaned.split_once(':') else {
        return Err("a relative link has no base address in a mail or a print".to_owned());
    };
    let well_formed = scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !well_formed {
        return Err("a relative link has no base address in a mail or a print".to_owned());
    }
    let lower = scheme.to_ascii_lowercase();
    if !SCHEMES.contains(&lower.as_str()) {
        return Err(format!(
            "the scheme {lower:?} is not one of {}",
            SCHEMES.join(", ")
        ));
    }
    if rest.is_empty() {
        return Err("the link has nothing after its scheme".to_owned());
    }
    if cleaned.chars().any(char::is_control) {
        return Err("the link holds a control character".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::static_href;

    #[test]
    fn links_that_pass() {
        for ok in [
            "https://example.com/x?a=1",
            "HTTP://example.com",
            "mailto:info@example.com",
            "tel:+15550100",
            "cid:logo",
            "  https://x.example  ",
        ] {
            assert_eq!(static_href(ok), Ok(()), "{ok:?}");
        }
    }

    #[test]
    fn links_that_are_refused() {
        for (bad, says) in [
            ("javascript:alert(1)", "not one of"),
            ("JAVASCRIPT:alert(1)", "not one of"),
            ("java\tscript:alert(1)", "not one of"),
            ("java\nscript:alert(1)", "not one of"),
            ("\u{1}javascript:alert(1)", "not one of"),
            (" javascript:x", "not one of"),
            ("data:text/html,x", "not one of"),
            ("vbscript:x", "not one of"),
            ("//host/x", "protocol-relative"),
            ("/x", "relative"),
            ("x/y", "relative"),
            ("1http:x", "relative"),
            ("", "empty"),
            ("\u{1} ", "empty"),
            ("https:", "nothing after"),
            ("https://a\u{7f}b", "control"),
        ] {
            let why = static_href(bad).expect_err(bad);
            assert!(why.contains(says), "{bad:?}: {why}");
        }
    }
}
