//! The errors of this crate, each with its stable code (`docs/error-codes.md`).

use std::fmt;

/// Why a setting or a registration was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObsError {
    /// `ZN-V901`: an observability setting is invalid (the message names it and its range).
    Settings(String),
    /// `ZN-V902`: a metric registration is refused: a forbidden or malformed label or family name,
    /// a label with no values or more than the registry's `max_label_values`, bucket bounds that do
    /// not increase, a duplicate family, or the registry over its `max_series`.
    Registration(String),
}

impl ObsError {
    /// The stable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Settings(_) => "ZN-V901",
            Self::Registration(_) => "ZN-V902",
        }
    }
}

impl fmt::Display for ObsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Settings(m) => write!(f, "ZN-V901: an observability setting is invalid: {m}"),
            Self::Registration(m) => write!(f, "ZN-V902: a metric registration is refused: {m}"),
        }
    }
}

impl std::error::Error for ObsError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_error_carries_its_code() {
        let s = ObsError::Settings("lines: 0".into());
        let r = ObsError::Registration("label tenant".into());
        assert_eq!((s.code(), r.code()), ("ZN-V901", "ZN-V902"));
        assert!(s.to_string().starts_with("ZN-V901: "));
        assert!(r.to_string().starts_with("ZN-V902: "));
    }
}
