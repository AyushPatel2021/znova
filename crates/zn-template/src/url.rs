//! The static check of a link written in a template or a view (docs/decisions.md 7.24 part 6 and
//! 4.4 part 5): the value the markup reader decoded is preprocessed the way a browser or mail client
//! reads it (leading and trailing white space and C0 controls stripped, tabs and line breaks inside
//! removed), then its scheme must be one of the mode's, compared without case. Two modes share that
//! one preprocessing:
//!
//! - [`Mode::Mail`] (templates and reports): a relative or protocol-relative value is refused, since a
//!   mail has no base address; the schemes are [`SCHEMES`].
//! - [`Mode::App`] (module views): a relative value is the app's own origin and is accepted, except one
//!   starting `//` and any value holding a backslash; the schemes are [`APP_SCHEMES`].
//!
//! The full WHATWG parse and its serialised output come with the writers (TP2), behind this same
//! function. `spec/vectors/url.json` holds the cases of both modes.

/// The schemes a link of a mail or a report may use.
pub const SCHEMES: [&str; 5] = ["https", "http", "mailto", "tel", "cid"];

/// The schemes a link of a module view may use.
pub const APP_SCHEMES: [&str; 4] = ["https", "http", "mailto", "tel"];

/// Where a link is shown, which decides what it may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A mail or a printed report: absolute links only, [`SCHEMES`].
    Mail,
    /// The app: relative links too, [`APP_SCHEMES`].
    App,
}

/// Check a static `href` of a mail or a report ([`Mode::Mail`]).
///
/// # Errors
/// Why the value is refused.
pub fn static_href(value: &str) -> Result<(), String> {
    static_url(value, Mode::Mail)
}

/// Check a static link of `mode`.
///
/// # Errors
/// Why the value is refused.
pub fn static_url(value: &str, mode: Mode) -> Result<(), String> {
    let trimmed = value.trim_matches(|c: char| c <= ' ');
    let cleaned: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    if cleaned.is_empty() {
        return Err("the link is empty".to_owned());
    }
    if mode == Mode::App && cleaned.contains('\\') {
        return Err("the link holds a backslash, which a browser reads as a slash".to_owned());
    }
    if cleaned.starts_with("//") {
        return Err("a protocol-relative link has no scheme".to_owned());
    }
    let scheme = cleaned.split_once(':').filter(|(scheme, _)| {
        scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    let Some((scheme, rest)) = scheme else {
        if mode == Mode::Mail {
            return Err("a relative link has no base address in a mail or a print".to_owned());
        }
        return no_control(&cleaned);
    };
    let schemes: &[&str] = match mode {
        Mode::Mail => &SCHEMES,
        Mode::App => &APP_SCHEMES,
    };
    let lower = scheme.to_ascii_lowercase();
    if !schemes.contains(&lower.as_str()) {
        return Err(format!(
            "the scheme {lower:?} is not one of {}",
            schemes.join(", ")
        ));
    }
    if rest.is_empty() {
        return Err("the link has nothing after its scheme".to_owned());
    }
    no_control(&cleaned)
}

/// A control character left inside a cleaned link refuses it.
fn no_control(cleaned: &str) -> Result<(), String> {
    if cleaned.chars().any(char::is_control) {
        return Err("the link holds a control character".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Mode, static_href, static_url};

    #[test]
    fn links_that_pass() {
        for ok in [
            "https://example.com/x?a=1",
            "HTTP://example.com",
            "mailto:info",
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

    #[test]
    fn app_links_that_pass_and_are_refused() {
        for ok in [
            "/orders/1",
            "orders?page=2",
            "#top",
            "1http:x",
            "/a:b",
            "tel:1",
        ] {
            assert_eq!(static_url(ok, Mode::App), Ok(()), "{ok:?}");
        }
        for (bad, says) in [
            ("cid:logo", "not one of"),
            ("//host", "protocol-relative"),
            ("/\\host", "backslash"),
            ("https://a\\b", "backslash"),
            ("/a\u{7f}", "control"),
            ("javascript:x", "not one of"),
            ("", "empty"),
            ("https:", "nothing after"),
        ] {
            let why = static_url(bad, Mode::App).expect_err(bad);
            assert!(why.contains(says), "{bad:?}: {why}");
        }
    }

    /// Every case of `spec/vectors/url.json`, in both modes.
    #[test]
    fn the_shared_url_vectors() {
        let text = include_str!("../../../spec/vectors/url.json");
        let vectors: serde_json::Value =
            serde_json::from_str(text).unwrap_or_else(|e| panic!("url.json: {e}"));
        let cases = vectors["cases"]
            .as_array()
            .unwrap_or_else(|| panic!("url.json has cases"));
        assert!(cases.len() >= 20, "the vectors hold their cases");
        for case in cases {
            let value = case["value"].as_str().unwrap_or_else(|| panic!("{case}"));
            for (key, mode) in [("mail", Mode::Mail), ("app", Mode::App)] {
                let want = case[key].as_str().unwrap_or_else(|| panic!("{case}"));
                let got = if static_url(value, mode).is_ok() {
                    "ok"
                } else {
                    "refused"
                };
                assert_eq!(got, want, "{value:?} in {key} mode ({})", case["why"]);
            }
        }
    }
}
