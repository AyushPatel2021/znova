//! A numbered field's declaration (docs/decisions.md 7.17 part 2): the field key `sequence` on a stored
//! `string` field, and its format, parsed once into parts. The format renders here for the vectors
//! (`spec/vectors/sequence.json`) and for `zn check`'s width rule; the draw's SQL renderer (zn-sql
//! `sequence`, SQ1) is checked against the same vectors.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};

/// The most characters of a format.
pub const FORMAT_MAX_CHARS: usize = 64;
/// The widest counter padding, and the most digits a counter has.
pub const WIDTH_MAX: u8 = 18;
/// The most scope fields of one sequence.
pub const SCOPE_MAX: usize = 4;
/// The most enum values of one `when` assignment.
pub const WHEN_MAX: usize = 8;
/// The largest counter value (and `start`): 18 digits.
pub const COUNTER_MAX: u64 = 999_999_999_999_999_999;

/// `sequence: { kind, format, reset, scope, date, assign, start }`, every key written after the build
/// fills the defaults (`date` as `null` when the tenant's today dates the series).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sequence {
    pub kind: SequenceKind,
    /// Literal text, date parts and the counter (`ORD-{yy}{month}-{n:4}`).
    pub format: String,
    pub reset: Reset,
    /// Fields of the model whose values pick the series, in declaration order (0 to [`SCOPE_MAX`]).
    pub scope: Vec<String>,
    /// A stored `date` field of the model whose value dates the series; `None`: the tenant's today.
    /// The key is required (written `null`), as the schema says: a missing key is refused.
    #[serde(deserialize_with = "Option::deserialize")]
    pub date: Option<String>,
    pub assign: Assign,
    /// The first number of every new series (1 to [`COUNTER_MAX`]).
    pub start: u64,
}

/// Whether numbers are drawn inside the write (no gap) or from a block reserved before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SequenceKind {
    Gapless,
    Fast,
}

/// When a series starts again at `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reset {
    Never,
    Year,
    Month,
    Day,
}

/// When a record gets its number: `"create"`, or `{"when": {"<enum field>": [values]}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Assign {
    Create,
    When(BTreeMap<String, Vec<String>>),
}

impl Reset {
    /// The series' period key of `date` (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`, or empty for `never`).
    #[must_use]
    pub fn period(self, date: Date) -> String {
        match self {
            Self::Never => String::new(),
            Self::Year => format!("{:04}", date.year),
            Self::Month => format!("{:04}-{:02}", date.year, date.month),
            Self::Day => format!("{:04}-{:02}-{:02}", date.year, date.month, date.day),
        }
    }
}

/// A calendar date a format renders from (a series' date).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

impl Date {
    /// `YYYY-MM-DD` of a real calendar day, years 1 to 9999.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '-');
        let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
        if y.len() != 4 || m.len() != 2 || d.len() != 2 {
            return None;
        }
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if !(digits(y) && digits(m) && digits(d)) {
            return None;
        }
        let date = Self {
            year: y.parse().ok()?,
            month: m.parse().ok()?,
            day: d.parse().ok()?,
        };
        let leap = date.year.is_multiple_of(4)
            && (!date.year.is_multiple_of(100) || date.year.is_multiple_of(400));
        let days = match date.month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        (date.year >= 1 && (1..=days).contains(&date.day)).then_some(date)
    }
}

/// One part of a format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Literal text (`{{` and `}}` already read as one brace).
    Text(String),
    /// `{n}` (width 1) or `{n:W}`: the counter, zero-padded to at least `width` digits.
    Counter { width: u8 },
    /// `{year}`: 4 digits.
    Year,
    /// `{yy}`: the last 2 digits of the year.
    Yy,
    /// `{month}`: 2 digits.
    Month,
    /// `{day}`: 2 digits.
    Day,
}

/// A parsed format: exactly one counter, at most [`FORMAT_MAX_CHARS`] characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Format {
    parts: Vec<Part>,
}

/// Why a format is refused (`ZN-E431`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatError {
    TooLong(usize),
    NoCounter,
    TwoCounters,
    Width(String),
    UnknownPart(String),
    UnpairedBrace,
    NotPrintable(char),
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong(n) => write!(
                f,
                "the format has {n} characters, more than {FORMAT_MAX_CHARS}"
            ),
            Self::NoCounter => f.write_str("the format has no counter ({n} or {n:W})"),
            Self::TwoCounters => f.write_str("the format has more than one counter"),
            Self::Width(w) => write!(
                f,
                "the counter width {w:?} is not a whole number from 1 to {WIDTH_MAX}"
            ),
            Self::UnknownPart(p) => write!(f, "{{{p}}} is not a format part"),
            Self::UnpairedBrace => {
                f.write_str("a brace is not paired; write {{ or }} for a literal brace")
            }
            Self::NotPrintable(c) => write!(f, "{c:?} is not a printable character"),
        }
    }
}

impl Format {
    /// Parses `text` (docs/decisions.md 7.17 part 2 "The format").
    ///
    /// # Errors
    /// The first rule the format breaks.
    pub fn parse(text: &str) -> Result<Self, FormatError> {
        let count = text.chars().count();
        if count > FORMAT_MAX_CHARS {
            return Err(FormatError::TooLong(count));
        }
        if let Some(c) = text.chars().find(|c| !printable(*c)) {
            return Err(FormatError::NotPrintable(c));
        }
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut chars = text.chars().peekable();
        let mut counters = 0;
        while let Some(c) = chars.next() {
            match c {
                '{' if chars.peek() == Some(&'{') => {
                    chars.next();
                    literal.push('{');
                }
                '}' if chars.peek() == Some(&'}') => {
                    chars.next();
                    literal.push('}');
                }
                '}' => return Err(FormatError::UnpairedBrace),
                '{' => {
                    let mut name = String::new();
                    loop {
                        match chars.next() {
                            Some('}') => break,
                            Some('{') | None => return Err(FormatError::UnpairedBrace),
                            Some(c) => name.push(c),
                        }
                    }
                    let part = part(&name)?;
                    if matches!(part, Part::Counter { .. }) {
                        counters += 1;
                    }
                    if !literal.is_empty() {
                        parts.push(Part::Text(std::mem::take(&mut literal)));
                    }
                    parts.push(part);
                }
                c => literal.push(c),
            }
        }
        if !literal.is_empty() {
            parts.push(Part::Text(literal));
        }
        match counters {
            0 => Err(FormatError::NoCounter),
            1 => Ok(Self { parts }),
            _ => Err(FormatError::TwoCounters),
        }
    }

    #[must_use]
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// The text of counter value `n` dated `date`: the counter padded to its width, never cut.
    #[must_use]
    pub fn render(&self, n: u64, date: Date) -> String {
        let mut out = String::new();
        for part in &self.parts {
            // Writing into a `String` cannot fail.
            let _ = match part {
                Part::Text(t) => out.write_str(t),
                Part::Counter { width } => {
                    write!(out, "{n:0>width$}", width = usize::from(*width))
                }
                Part::Year => write!(out, "{:04}", date.year),
                Part::Yy => write!(out, "{:02}", date.year % 100),
                Part::Month => write!(out, "{:02}", date.month),
                Part::Day => write!(out, "{:02}", date.day),
            };
        }
        out
    }

    /// The characters of the widest value: the counter at [`WIDTH_MAX`] digits (`ZN-E436`).
    #[must_use]
    pub fn widest(&self) -> usize {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Text(t) => t.chars().count(),
                Part::Counter { width } => usize::from((*width).max(WIDTH_MAX)),
                Part::Year => 4,
                Part::Yy | Part::Month | Part::Day => 2,
            })
            .sum()
    }

    /// Whether the format shows the period `reset` names (`ZN-E432`), so two periods never issue the
    /// same text. With `{yy}` alone that holds within 100 years, and the draw numbers no others
    /// (decisions 7.17 part 2).
    #[must_use]
    pub fn shows(&self, reset: Reset) -> bool {
        let has = |wanted: &[Part]| self.parts.iter().any(|p| wanted.contains(p));
        let year = has(&[Part::Year, Part::Yy]);
        match reset {
            Reset::Never => true,
            Reset::Year => year,
            Reset::Month => year && has(&[Part::Month]),
            Reset::Day => year && has(&[Part::Month]) && has(&[Part::Day]),
        }
    }
}

fn part(name: &str) -> Result<Part, FormatError> {
    Ok(match name {
        "n" => Part::Counter { width: 1 },
        "year" => Part::Year,
        "yy" => Part::Yy,
        "month" => Part::Month,
        "day" => Part::Day,
        _ => match name.strip_prefix("n:") {
            Some(w) => {
                // Canonical digits only: `{n:05}` is refused, as `{n:5}` says the same.
                let width =
                    (!w.is_empty() && !w.starts_with('0') && w.bytes().all(|b| b.is_ascii_digit()))
                        .then(|| w.parse::<u8>().ok())
                        .flatten()
                        .filter(|w| (1..=WIDTH_MAX).contains(w))
                        .ok_or_else(|| FormatError::Width(w.to_owned()))?;
                Part::Counter { width }
            }
            None => return Err(FormatError::UnknownPart(name.to_owned())),
        },
    })
}

/// A character a format may hold: not a control character, no whitespace but the space, and none of
/// the invisible format characters that could make two numbers look alike (zero-width characters,
/// direction marks and overrides, word joiners, the byte order mark, the soft hyphen, the Arabic letter
/// mark, the Mongolian vowel separator, the interlinear annotation marks and the tag characters).
/// `@znova/sdk/testing` refuses the same set.
fn printable(c: char) -> bool {
    !(c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
        ))
}

#[cfg(test)]
mod tests;
