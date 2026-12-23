//! File names (docs/decisions.md 7.8 "Names"): a name is a label, never a path. No store key, spool
//! name or response path is built from it. A name that breaks a rule is refused with `400 ZN-F233`,
//! never cleaned silently, so a downloaded file saves under the same name everywhere.

use unicode_normalization::UnicodeNormalization as _;

use crate::error::FilesError;

/// The bidirectional controls, so `invoice<RLO>fdp.exe` cannot pose as a PDF.
const BIDI: [char; 9] = [
    '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}',
    '\u{2067}',
];
const BIDI_ISOLATES: [char; 2] = ['\u{2068}', '\u{2069}'];

/// The device names a file may not be called on some systems, with any extension.
const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

fn reserved(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    if RESERVED.contains(&upper.as_str()) {
        return true;
    }
    let numbered = |prefix: &str| {
        upper
            .strip_prefix(prefix)
            .is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit() && d != "0")
    };
    numbered("COM") || numbered("LPT")
}

/// `raw` in NFC when it is an acceptable name of at most `max_bytes` bytes after NFC.
///
/// # Errors
/// `ZN-F233` with the rule it breaks: empty or too long, a `/`, `\`, NUL, control character (C0, C1
/// or DEL), a bidirectional control, `.` or `..`, a leading or trailing space, a trailing dot, or a
/// reserved device name with any extension.
pub fn check(raw: &str, max_bytes: u32) -> Result<String, FilesError> {
    let name: String = raw.nfc().collect();
    if name.is_empty() {
        return Err(FilesError::Name("is empty"));
    }
    if name.len() > usize::try_from(max_bytes).unwrap_or(usize::MAX) {
        return Err(FilesError::Name("is longer than ZN_FILES_NAME_BYTES"));
    }
    for c in name.chars() {
        if c == '/' || c == '\\' {
            return Err(FilesError::Name("holds a slash or a backslash"));
        }
        if c.is_control() {
            return Err(FilesError::Name("holds a control character"));
        }
        if BIDI.contains(&c) || BIDI_ISOLATES.contains(&c) {
            return Err(FilesError::Name("holds a bidirectional control"));
        }
    }
    if name == "." || name == ".." {
        return Err(FilesError::Name("is . or .."));
    }
    if name.starts_with(' ') || name.ends_with(' ') {
        return Err(FilesError::Name("starts or ends with a space"));
    }
    if name.ends_with('.') {
        return Err(FilesError::Name("ends with a dot"));
    }
    let stem = name.split('.').next().unwrap_or_default();
    if reserved(stem) {
        return Err(FilesError::Name("is a reserved device name"));
    }
    Ok(name)
}

/// The extension of a checked name, lowercase ASCII, when it has one (`report.CSV` is `csv`).
#[must_use]
pub fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() || !ext.is_ascii() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn why(name: &str) -> &'static str {
        match check(name, 255) {
            Err(FilesError::Name(why)) => why,
            other => panic!("expected ZN-F233 for {name:?}, got {other:?}"),
        }
    }

    #[test]
    fn plain_names_pass_in_nfc() {
        for ok in [
            "report.pdf",
            "Q3 figures (final).xlsx",
            "a",
            ".profile",
            "photo..jpg",
            "cond.txt",
            "COM0.txt",
            "COM10.txt",
            "consent.txt",
            "\u{4e2d}\u{6587}.txt",
        ] {
            assert_eq!(check(ok, 255).ok().as_deref(), Some(ok), "{ok}");
        }
        // A decomposed name is stored composed.
        assert_eq!(
            check("Cafe\u{301}.txt", 255).ok().as_deref(),
            Some("Caf\u{e9}.txt")
        );
    }

    #[test]
    fn the_length_is_counted_in_bytes_after_nfc_at_its_edge() {
        let at = "a".repeat(255);
        assert!(check(&at, 255).is_ok());
        assert_eq!(why(&"a".repeat(256)), "is longer than ZN_FILES_NAME_BYTES");
        // 127 decomposed e-acutes are 381 bytes, 254 once composed: inside 255.
        let decomposed = "e\u{301}".repeat(127);
        assert!(check(&decomposed, 254).is_ok());
        assert!(check(&decomposed, 253).is_err());
        assert_eq!(why(""), "is empty");
    }

    #[test]
    fn every_rule_refuses_its_names() {
        for (name, rule) in [
            ("a/b", "holds a slash or a backslash"),
            ("..\\x", "holds a slash or a backslash"),
            ("a\0b", "holds a control character"),
            ("a\nb", "holds a control character"),
            ("a\u{7f}b", "holds a control character"),
            ("a\u{85}b", "holds a control character"),
            ("a\u{9f}b", "holds a control character"),
            ("invoice\u{202e}fdp.exe", "holds a bidirectional control"),
            ("a\u{200e}", "holds a bidirectional control"),
            ("a\u{200f}", "holds a bidirectional control"),
            ("a\u{202a}", "holds a bidirectional control"),
            ("a\u{2066}", "holds a bidirectional control"),
            ("a\u{2069}", "holds a bidirectional control"),
            (".", "is . or .."),
            ("..", "is . or .."),
            (" a", "starts or ends with a space"),
            ("a ", "starts or ends with a space"),
            ("a.", "ends with a dot"),
            ("CON", "is a reserved device name"),
            ("con.txt", "is a reserved device name"),
            ("Prn.tar.gz", "is a reserved device name"),
            ("aux", "is a reserved device name"),
            ("NUL.pdf", "is a reserved device name"),
            ("com1", "is a reserved device name"),
            ("LPT9.doc", "is a reserved device name"),
        ] {
            assert_eq!(why(name), rule, "{name:?}");
        }
    }

    #[test]
    fn extensions_are_lowercase_and_need_a_stem() {
        assert_eq!(extension("report.CSV").as_deref(), Some("csv"));
        assert_eq!(extension("a.tar.gz").as_deref(), Some("gz"));
        assert_eq!(extension("README"), None);
        assert_eq!(extension(".profile"), None);
        assert_eq!(extension("x.\u{e9}"), None);
    }
}
