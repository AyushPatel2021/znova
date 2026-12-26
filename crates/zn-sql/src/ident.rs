//! SQL identifiers. The only way to put a name into SQL text.

use std::fmt;

/// Longest identifier Postgres keeps without truncation.
pub const MAX_IDENT_LEN: usize = 63;

/// A validated identifier: `[a-z_][a-z0-9_]*`, at most 63 bytes. Always rendered double-quoted, so
/// reserved words (`order`, `user`, `group`) are valid names, and the character rule is defence in
/// depth: a quote can never appear inside one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ident(String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentError {
    Empty,
    TooLong(usize),
    InvalidChar(char),
    LeadingDigit,
}

impl fmt::Display for IdentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "identifier is empty"),
            Self::TooLong(n) => write!(f, "identifier is {n} bytes, max {MAX_IDENT_LEN}"),
            Self::InvalidChar(c) => write!(f, "identifier contains {c:?}; allowed: a-z, 0-9, _"),
            Self::LeadingDigit => write!(f, "identifier starts with a digit"),
        }
    }
}

impl std::error::Error for IdentError {}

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
        Ok(Self(name.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `"id"`, every table's key column.
    pub(crate) fn id() -> Self {
        Self("id".to_owned())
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
    fn accepts_and_rejects() {
        assert_eq!(
            Ident::new("sales_order").map(|i| i.to_string()),
            Ok("\"sales_order\"".into())
        );
        assert_eq!(Ident::new(""), Err(IdentError::Empty));
        assert_eq!(Ident::new("1a"), Err(IdentError::LeadingDigit));
        assert_eq!(Ident::new("a\"b"), Err(IdentError::InvalidChar('"')));
        assert_eq!(Ident::new("Name"), Err(IdentError::InvalidChar('N')));
        // Reserved words are fine: every identifier is quoted.
        for word in ["order", "user", "group", "check", "default", "select"] {
            assert_eq!(
                Ident::new(word).map(|i| i.to_string()),
                Ok(format!("\"{word}\""))
            );
        }
        assert_eq!(Ident::new(&"a".repeat(64)), Err(IdentError::TooLong(64)));
        assert!(Ident::new(&"a".repeat(63)).is_ok());
    }

    #[test]
    fn errors_explain_themselves() {
        let all = [
            (IdentError::Empty, "empty"),
            (IdentError::TooLong(70), "70 bytes"),
            (IdentError::InvalidChar('-'), "'-'"),
            (IdentError::LeadingDigit, "digit"),
        ];
        for (e, part) in all {
            assert!(e.to_string().contains(part), "{e}");
        }
    }
}
