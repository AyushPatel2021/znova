//! What a check refuses: a stable code, the place in the source and a fix (docs/decisions.md 7.24
//! part 18). Codes are `zn check`'s `ZN-E495`-`ZN-E499`; the caller turns a [`Problem`] into its own
//! finding and names the file.

use std::fmt;

/// The code of a refusal, one per kind of rule (docs/error-codes.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Code {
    /// `ZN-E495`: markup refused (not well formed, outside the output kind's lists, a forbidden
    /// element or attribute, a template over a contract constant, mail CSS outside its allowlist).
    Markup,
    /// `ZN-E496`: an expression refused (grammar, function, argument kinds, a path, a condition, a
    /// loop source).
    Expr,
    /// `ZN-E497`: a loop or an include refused (nesting, limits, `z-more`, rows, partials).
    Loop,
    /// `ZN-E498`: a block or a patch refused (a duplicate block, an unknown template or block).
    Block,
    /// `ZN-E499`: a report definition, folder, asset or brand capability refused.
    Report,
}

impl Code {
    /// The stable code text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markup => "ZN-E495",
            Self::Expr => "ZN-E496",
            Self::Loop => "ZN-E497",
            Self::Block => "ZN-E498",
            Self::Report => "ZN-E499",
        }
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A place in a source text: line and column, both from 1, the column counted in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Pos {
    pub line: u32,
    pub column: u32,
}

impl Pos {
    /// The start of a text.
    pub const START: Self = Self { line: 1, column: 1 };
}

impl fmt::Display for Pos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}, column {}", self.line, self.column)
    }
}

/// One refusal. The message names the construct, never a value of a record (there are none here).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub code: Code,
    /// Where in the source; `None` for a refusal of the whole text (its size).
    pub pos: Option<Pos>,
    pub message: String,
    pub fix: Option<String>,
}

impl Problem {
    #[must_use]
    pub fn new(code: Code, pos: impl Into<Option<Pos>>, message: impl Into<String>) -> Self {
        Self {
            code,
            pos: pos.into(),
            message: message.into(),
            fix: None,
        }
    }

    #[must_use]
    pub fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    /// The message with its place in front, as a finding shows it.
    #[must_use]
    pub fn located(&self) -> String {
        match self.pos {
            Some(pos) => format!("{pos}: {}", self.message),
            None => self.message.clone(),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.located())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_the_registered_ones() {
        let all = [
            Code::Markup,
            Code::Expr,
            Code::Loop,
            Code::Block,
            Code::Report,
        ];
        let text: Vec<String> = all.iter().map(ToString::to_string).collect();
        assert_eq!(
            text,
            ["ZN-E495", "ZN-E496", "ZN-E497", "ZN-E498", "ZN-E499"]
        );
    }

    #[test]
    fn a_problem_shows_its_place_and_fix() {
        let p = Problem::new(Code::Expr, Pos { line: 3, column: 7 }, "unknown function")
            .fix("use money");
        assert_eq!(p.to_string(), "ZN-E496: line 3, column 7: unknown function");
        assert_eq!(p.fix.as_deref(), Some("use money"));
        let whole = Problem::new(Code::Markup, None, "too large");
        assert_eq!(whole.located(), "too large");
        assert_eq!(Pos::START.to_string(), "line 1, column 1");
    }
}
