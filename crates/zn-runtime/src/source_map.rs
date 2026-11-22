//! Maps stack frames in a module's bundle back to its sources (docs/decisions.md section 2.1).
//!
//! The build joins a module's logic files, types stripped in place, into one bundle and lists them in
//! the manifest's `logic.files` with the bundle line each starts on. A frame at bundle line `l` lies in
//! the last entry starting at or before `l`, at source line `l - start + 1`, same column. An inlined
//! SDK library (`@znova/sdk/<library>`) opens with the binding of its imported names on the same line
//! (`const { add, mul } = (() => {<the library's first line>`), so on its first line the column moves
//! left by the length of that prefix; a position inside the prefix is generated code and stays a
//! bundle position.

use crate::error::{Frame, LogicError};

/// What an inlined library's first bundle line starts with, up to and including this.
const LIBRARY_OPENER: &str = "(() => {";

/// Where an SDK library entry's path starts.
const LIBRARY_PREFIX: &str = "@znova/sdk/";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    path: String,
    /// Bundle line of the source's first line, from 1.
    line: u32,
    /// Columns of generated code before the source's first line starts (libraries only).
    shift: u32,
}

/// The sources of one bundle, in bundle order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceMap {
    /// The file name frames in the bundle carry (the [`crate::Source::file`] it was compiled as).
    bundle: String,
    entries: Vec<Entry>,
}

impl SourceMap {
    /// The map of `bundle_text`, compiled under the name `bundle`, whose sources `files` lists as
    /// `(path, first bundle line)` in bundle order. Entries out of order or at line 0 are dropped,
    /// so a malformed list can only leave frames unmapped, never point them at the wrong file.
    #[must_use]
    pub fn new<'a>(
        bundle: impl Into<String>,
        bundle_text: &str,
        files: impl IntoIterator<Item = (&'a str, u32)>,
    ) -> Self {
        let lines: Vec<&str> = bundle_text.lines().collect();
        let mut entries: Vec<Entry> = Vec::new();
        for (path, line) in files {
            if line == 0 || entries.last().is_some_and(|e| e.line >= line) {
                continue;
            }
            let shift = if path.starts_with(LIBRARY_PREFIX) {
                let index = usize::try_from(line - 1).unwrap_or(usize::MAX);
                lines
                    .get(index)
                    .and_then(|text| text.find(LIBRARY_OPENER))
                    .map_or(0, |at| {
                        u32::try_from(at + LIBRARY_OPENER.len()).unwrap_or(u32::MAX)
                    })
            } else {
                0
            };
            entries.push(Entry {
                path: path.to_owned(),
                line,
                shift,
            });
        }
        Self {
            bundle: bundle.into(),
            entries,
        }
    }

    /// `frame` at its source position; unchanged when it is not in this bundle, lies before the first
    /// source, or inside generated code.
    #[must_use]
    pub fn frame(&self, frame: &Frame) -> Frame {
        let mut out = frame.clone();
        if frame.file != self.bundle {
            return out;
        }
        let Some(entry) = self.entries.iter().rev().find(|e| e.line <= frame.line) else {
            return out;
        };
        let line = frame.line - entry.line + 1;
        let column = if line == 1 && entry.shift > 0 {
            if frame.column <= entry.shift {
                return out;
            }
            frame.column - entry.shift
        } else {
            frame.column
        };
        out.file.clone_from(&entry.path);
        out.line = line;
        out.column = column;
        out
    }

    /// `error` with every frame mapped through [`SourceMap::frame`].
    #[must_use]
    pub fn error(&self, mut error: LogicError) -> LogicError {
        error.stack = error.stack.iter().map(|f| self.frame(f)).collect();
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LogicCode;

    const BUNDLE: &str = "const { add } = (() => {// decimal\nfunction add() {}\nreturn { add };\n})();\n\
                          export function a() {\n  throw new Error('x');\n}\nexport function b() {}\n";

    fn map() -> SourceMap {
        SourceMap::new(
            "dist/logic.js",
            BUNDLE,
            [
                ("@znova/sdk/decimal", 1),
                ("logic/a.ts", 5),
                ("logic/b.ts", 8),
            ],
        )
    }

    fn at(file: &str, line: u32, column: u32) -> Frame {
        Frame {
            function: Some("f".into()),
            file: file.into(),
            line,
            column,
        }
    }

    fn pos(f: &Frame) -> (&str, u32, u32) {
        (f.file.as_str(), f.line, f.column)
    }

    #[test]
    fn frames_map_to_their_file_and_line() {
        let m = map();
        assert_eq!(
            pos(&m.frame(&at("dist/logic.js", 6, 9))),
            ("logic/a.ts", 2, 9)
        );
        assert_eq!(
            pos(&m.frame(&at("dist/logic.js", 8, 1))),
            ("logic/b.ts", 1, 1)
        );
        assert_eq!(
            pos(&m.frame(&at("dist/logic.js", 2, 4))),
            ("@znova/sdk/decimal", 2, 4)
        );
        assert_eq!(
            m.frame(&at("dist/logic.js", 6, 9)).function.as_deref(),
            Some("f")
        );
    }

    #[test]
    fn a_library_first_line_moves_left_by_its_binding() {
        let m = map();
        let opener = u32::try_from("const { add } = (() => {".len()).unwrap_or(0);
        assert_eq!(
            pos(&m.frame(&at("dist/logic.js", 1, opener + 3))),
            ("@znova/sdk/decimal", 1, 3)
        );
        // Inside the binding: generated code, left as a bundle position.
        assert_eq!(
            pos(&m.frame(&at("dist/logic.js", 1, 5))),
            ("dist/logic.js", 1, 5)
        );
    }

    #[test]
    fn other_files_and_positions_before_any_source_stay() {
        let m = SourceMap::new("dist/logic.js", "x\ny\n", [("logic/a.ts", 2)]);
        assert_eq!(
            pos(&m.frame(&at("dist/logic.js", 1, 1))),
            ("dist/logic.js", 1, 1)
        );
        assert_eq!(pos(&m.frame(&at("other.js", 2, 1))), ("other.js", 2, 1));
        assert_eq!(
            pos(&m.frame(&at("dist/logic.js", 2, 7))),
            ("logic/a.ts", 1, 7)
        );
    }

    #[test]
    fn malformed_entries_are_dropped() {
        let m = SourceMap::new(
            "b.js",
            "a\nb\nc\n",
            [
                ("logic/z.ts", 0),
                ("logic/a.ts", 2),
                ("logic/b.ts", 2),
                ("logic/c.ts", 1),
            ],
        );
        assert_eq!(pos(&m.frame(&at("b.js", 3, 1))), ("logic/a.ts", 2, 1));
        assert_eq!(pos(&m.frame(&at("b.js", 1, 1))), ("b.js", 1, 1));
        // A library entry whose line holds no opener has no shift.
        let m = SourceMap::new("b.js", "plain\n", [("@znova/sdk/decimal", 1)]);
        assert_eq!(
            pos(&m.frame(&at("b.js", 1, 2))),
            ("@znova/sdk/decimal", 1, 2)
        );
        let m = SourceMap::new("b.js", "", [("@znova/sdk/decimal", 4)]);
        assert_eq!(
            pos(&m.frame(&at("b.js", 4, 2))),
            ("@znova/sdk/decimal", 1, 2)
        );
    }

    #[test]
    fn errors_map_every_frame() {
        let e = LogicError::new(LogicCode::Error, "x")
            .with_stack(vec![at("dist/logic.js", 6, 9), at("dist/logic.js", 8, 2)]);
        let e = map().error(e);
        let frames: Vec<_> = e.stack.iter().map(pos).collect();
        assert_eq!(frames, [("logic/a.ts", 2, 9), ("logic/b.ts", 1, 2)]);
        assert_eq!(e.message, "x");
    }
}
