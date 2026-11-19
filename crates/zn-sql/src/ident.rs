//! SQL identifiers. The only way to put a name into SQL text.

use std::fmt;

/// Longest identifier Postgres keeps without truncation.
pub const MAX_IDENT_LEN: usize = 63;

/// A validated identifier: `[a-z_][a-z0-9_]*`, at most 63 bytes, not a reserved word.
/// Always rendered double-quoted, so validation is defence in depth rather than the only guard.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ident(String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentError {
    Empty,
    TooLong(usize),
    InvalidChar(char),
    LeadingDigit,
    Reserved(String),
}

impl fmt::Display for IdentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "identifier is empty"),
            Self::TooLong(n) => write!(f, "identifier is {n} bytes, max {MAX_IDENT_LEN}"),
            Self::InvalidChar(c) => write!(f, "identifier contains {c:?}; allowed: a-z, 0-9, _"),
            Self::LeadingDigit => write!(f, "identifier starts with a digit"),
            Self::Reserved(w) => write!(f, "identifier {w:?} is a reserved word"),
        }
    }
}

impl std::error::Error for IdentError {}

/// Words that are reserved in Postgres in every context (keep sorted for binary search).
const RESERVED: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "constraint",
    "create",
    "current_catalog",
    "current_date",
    "current_role",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "from",
    "grant",
    "group",
    "having",
    "in",
    "initially",
    "intersect",
    "into",
    "lateral",
    "leading",
    "limit",
    "localtime",
    "localtimestamp",
    "not",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "placing",
    "primary",
    "references",
    "returning",
    "select",
    "session_user",
    "some",
    "symmetric",
    "system_user",
    "table",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "variadic",
    "when",
    "where",
    "window",
    "with",
];

impl Ident {
    /// # Errors
    /// Returns the first rule the name breaks.
    pub fn new(name: &str) -> Result<Self, IdentError> {
        let Some(first) = name.chars().next() else {
            return Err(IdentError::Empty);
        };
        if name.len() > MAX_IDENT_LEN {
            return Err(IdentError::TooLong(name.len()));
        }
        if first.is_ascii_digit() {
            return Err(IdentError::LeadingDigit);
        }
        if let Some(c) = name
            .chars()
            .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_'))
        {
            return Err(IdentError::InvalidChar(c));
        }
        if RESERVED.binary_search(&name).is_ok() {
            return Err(IdentError::Reserved(name.to_owned()));
        }
        Ok(Self(name.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Ident {
    /// Renders quoted: `"name"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{}\"", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_list_is_sorted() {
        assert!(RESERVED.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn accepts_and_rejects() {
        assert_eq!(
            Ident::new("sales_order").map(|i| i.to_string()),
            Ok("\"sales_order\"".into())
        );
        assert_eq!(Ident::new(""), Err(IdentError::Empty));
        assert_eq!(Ident::new("1a"), Err(IdentError::LeadingDigit));
        assert_eq!(Ident::new("a\"b"), Err(IdentError::InvalidChar('"')));
        assert_eq!(Ident::new("Name"), Err(IdentError::InvalidChar('N')));
        assert_eq!(
            Ident::new("order"),
            Err(IdentError::Reserved("order".into()))
        );
        assert_eq!(Ident::new(&"a".repeat(64)), Err(IdentError::TooLong(64)));
    }
}
