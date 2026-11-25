//! Typed errors of this crate, with stable codes (`ZN-J7xx`, docs/error-codes.md).

use std::fmt;

use zn_sql::{DbError, IdentError};

/// Stable codes, also written at the start of a job's `last_error`.
pub mod code {
    /// The queue could not be read or written.
    pub const DATABASE: &str = "ZN-J701";
    /// A leased job's kind has no handler, or its principal is malformed: it is buried.
    pub const NO_HANDLER: &str = "ZN-J702";
    /// The handler failed; the job is retried while attempts remain, else buried.
    pub const FAILED: &str = "ZN-J703";
    /// The lease ran out (or the job was buried) before the job finished: its work rolled back.
    pub const LEASE_LOST: &str = "ZN-J704";
    /// The job ran longer than its lease and was stopped.
    pub const TIMED_OUT: &str = "ZN-J705";
    /// The handler panicked; the job is retried once its lease runs out.
    pub const PANICKED: &str = "ZN-J706";
    /// A job's kind and principal do not match: `zn.*` kinds run as the framework, every other kind
    /// as a user or a role. Refused at enqueue; a row that holds one anyway is buried.
    pub const PRINCIPAL: &str = "ZN-J707";
}

/// What can go wrong outside a job's own work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobsError {
    /// `ZN-J701`.
    Database(DbError),
    /// `ZN-J701`: a table name of the queue migration (a framework bug).
    Names(String),
    /// `ZN-J707`: the kind and the principal of a job to enqueue do not match.
    Principal(String),
}

impl fmt::Display for JobsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(e) => write!(f, "{}: the job queue is unavailable: {e}", code::DATABASE),
            Self::Names(e) => write!(f, "{}: a queue table name is invalid: {e}", code::DATABASE),
            Self::Principal(e) => write!(f, "{}: {e}", code::PRINCIPAL),
        }
    }
}

impl std::error::Error for JobsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(e) => Some(e),
            Self::Names(_) | Self::Principal(_) => None,
        }
    }
}

impl From<DbError> for JobsError {
    fn from(e: DbError) -> Self {
        Self::Database(e)
    }
}

impl From<IdentError> for JobsError {
    fn from(e: IdentError) -> Self {
        Self::Names(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_carry_their_code_and_source() {
        let db = JobsError::from(DbError::Connect("down".into()));
        assert!(db.to_string().starts_with("ZN-J701: "), "{db}");
        assert!(std::error::Error::source(&db).is_some());
        let names = JobsError::from(zn_sql::Ident::new("").err().unwrap_or_else(|| {
            panic!("an empty name is invalid");
        }));
        assert!(names.to_string().starts_with("ZN-J701: "), "{names}");
        assert!(std::error::Error::source(&names).is_none());
        let principal = JobsError::Principal("x".into());
        assert_eq!(principal.to_string(), "ZN-J707: x");
        assert!(std::error::Error::source(&principal).is_none());
    }
}
