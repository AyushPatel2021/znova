//! Text templates with `{path}` slots: a mail's subject and a report's file name (docs/decisions.md
//! 7.24 parts 3 and 6). A slot is a field path; a brace that opens or closes no slot is refused. Both
//! are header-context text, so the source holds no line break or control character, and its length is
//! bounded as the rendered text is: [`MAX_SUBJECT_CHARS`] characters for a subject,
//! [`MAX_FILENAME_BYTES`] bytes for a file name.

use crate::expr;
use crate::limits::{MAX_FILENAME_BYTES, MAX_SUBJECT_CHARS};
use crate::problem::{Code, Pos, Problem};

/// Which text a template writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Subject,
    Filename,
}

/// One slot and where it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub path: Vec<String>,
    pub pos: Pos,
}

/// The slots of `src`.
///
/// # Errors
/// `ZN-E495` for a text over its bound or holding a control character, `ZN-E496` for a brace that
/// opens or closes no slot or a slot that is not a field path.
pub fn parse(src: &str, kind: TextKind) -> Result<Vec<Slot>, Problem> {
    match kind {
        TextKind::Subject if src.chars().count() > MAX_SUBJECT_CHARS => {
            return Err(Problem::new(
                Code::Markup,
                None,
                format!("the subject is over {MAX_SUBJECT_CHARS} characters"),
            )
            .fix("shorten it: mail clients cut long subjects"));
        }
        TextKind::Filename if src.len() > MAX_FILENAME_BYTES => {
            return Err(Problem::new(
                Code::Markup,
                None,
                format!("the file name is over {MAX_FILENAME_BYTES} bytes"),
            )
            .fix("shorten it"));
        }
        _ => {}
    }
    if src.trim().is_empty() {
        return Err(Problem::new(Code::Markup, None, "the text is empty")
            .fix("write the text, with {path} slots for values"));
    }
    let mut out = Vec::new();
    let mut pos = Pos::START;
    let mut slot: Option<(String, Pos)> = None;
    for c in src.chars() {
        if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            return Err(Problem::new(
                Code::Markup,
                pos,
                "the text holds a line break or a control character",
            )
            .fix("keep it on one line: it is a header"));
        }
        match (c, &mut slot) {
            ('{', None) => slot = Some((String::new(), pos)),
            ('{', Some(_)) => return Err(brace(pos, "a '{' inside a slot")),
            ('}', None) => return Err(brace(pos, "a '}' that closes no slot")),
            ('}', Some((text, at))) => {
                let at = *at;
                let mut path_pos = at;
                path_pos.column += 1;
                let path = expr::parse_path(text, path_pos)?;
                out.push(Slot {
                    path,
                    pos: path_pos,
                });
                slot = None;
            }
            (_, Some((text, _))) => text.push(c),
            (_, None) => {}
        }
        pos.column += 1;
    }
    if let Some((_, at)) = slot {
        return Err(brace(at, "a '{' that starts no slot"));
    }
    Ok(out)
}

fn brace(pos: Pos, what: &str) -> Problem {
    Problem::new(Code::Expr, pos, format!("the text has {what}")).fix(
        "write record values as {path} slots, e.g. \"Quotation of {quoted_on}\"; no other braces",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_slots_and_places() {
        let slots = parse("Quotation {number} of {customer.name}", TextKind::Subject).unwrap();
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].path, ["number"]);
        assert_eq!(
            slots[0].pos,
            Pos {
                line: 1,
                column: 12
            }
        );
        assert_eq!(slots[1].path, ["customer", "name"]);
        assert!(parse("No slot", TextKind::Filename).unwrap().is_empty());
    }

    #[test]
    fn refuses_braces_and_controls() {
        for (src, code, says) in [
            ("a } b", Code::Expr, "closes no slot"),
            ("a { b", Code::Expr, "starts no slot"),
            ("{a{b}}", Code::Expr, "inside a slot"),
            ("{}", Code::Expr, "not a field path"),
            ("{Total}", Code::Expr, "not a field path"),
            ("{a b}", Code::Expr, "not a field path"),
            ("a\nb", Code::Markup, "line break"),
            ("a\u{202e}b", Code::Markup, "control"),
            ("  ", Code::Markup, "empty"),
        ] {
            let p = parse(src, TextKind::Subject).unwrap_err();
            assert_eq!(p.code, code, "{src:?}");
            assert!(p.message.contains(says), "{src:?}: {}", p.message);
        }
    }

    #[test]
    fn the_bounds_are_exact() {
        let at = "é".repeat(MAX_SUBJECT_CHARS);
        assert!(parse(&at, TextKind::Subject).is_ok());
        assert!(parse(&(at + "x"), TextKind::Subject).is_err());
        let at = "a".repeat(MAX_FILENAME_BYTES);
        assert!(parse(&at, TextKind::Filename).is_ok());
        assert!(parse(&(at + "a"), TextKind::Filename).is_err());
        // Bytes, not characters, for a file name.
        assert!(parse(&"é".repeat(MAX_FILENAME_BYTES / 2 + 1), TextKind::Filename).is_err());
    }
}
