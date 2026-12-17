//! What can go wrong while running module logic against stored records. Callers map these to their own
//! codes: the server to `ZN-H4xx` answers, the install executor to `ZN-M08x`. A logic failure keeps
//! its `ZN-L6xx` code and a database failure its `ZN-S3xx` code.

use std::fmt;

use zn_runtime::LogicError;
use zn_sql::DbError;

#[derive(Debug, Clone, PartialEq)]
pub enum LogicFault {
    /// A database read or write failed; `step` names what was being done.
    Db { step: String, error: DbError },
    /// A value that does not fit its field (`logic.contract` when logic returned it), or a path the
    /// installation cannot load.
    Value {
        model: String,
        field: String,
        message: String,
    },
    /// The logic failed, its frames mapped back to the module's sources.
    Logic {
        module: String,
        function: String,
        error: LogicError,
    },
    /// `ZN-L612 logic.input_budget`: the records a call on `model` reads take its batch past the
    /// engine's input limit (`limit` bytes, [`zn_runtime::Limits::input_bytes`]), found while they
    /// were read: at least `read` bytes. Counts only rows the caller may read.
    Budget {
        model: String,
        limit: u64,
        read: u64,
    },
}

impl LogicFault {
    /// Wraps a database error of `step`.
    pub fn db(step: impl Into<String>) -> impl FnOnce(DbError) -> Self {
        let step = step.into();
        move |error| Self::Db { step, error }
    }
}

impl fmt::Display for LogicFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Db { step, error } => write!(f, "{step}: {error}"),
            Self::Value {
                model,
                field,
                message,
            } => write!(f, "{model}.{field}: {message}"),
            Self::Logic {
                module,
                function,
                error,
            } => write!(f, "{module} {function}: {error}"),
            Self::Budget { model, limit, read } => {
                write!(f, "{model}: {}", over_input(*limit, *read))
            }
        }
    }
}

impl std::error::Error for LogicFault {}

// ── Over the input limit (RT-5) ──

/// The engine's error for a batch past the input limit of `limit` bytes found holding at least
/// `read` ([`LogicFault::Budget`], `ZN-L612`, no source position), for callers that report it like
/// a call's own failure.
#[must_use]
pub fn over_input(limit: u64, read: u64) -> LogicError {
    LogicError::new(
        zn_runtime::LogicCode::InputBudget,
        format!(
            "the records read for the call hold at least {read} bytes, over the input limit of \
             {limit} bytes; call it on fewer records"
        ),
    )
}

#[cfg(test)]
mod tests {
    use zn_runtime::LogicCode;

    use super::*;

    #[test]
    fn every_fault_names_where_it_happened() {
        let db = LogicFault::db("reading x")(DbError::Decode("odd".into()));
        assert!(db.to_string().starts_with("reading x: "), "{db}");
        let value = LogicFault::Value {
            model: "a:b".into(),
            field: "c".into(),
            message: "too long".into(),
        };
        assert_eq!(value.to_string(), "a:b.c: too long");
        let logic = LogicFault::Logic {
            module: "sales".into(),
            function: "f".into(),
            error: LogicError::new(LogicCode::Error, "boom"),
        };
        assert_eq!(logic.to_string(), "sales f: ZN-L603 logic.error: boom");
        let budget = LogicFault::Budget {
            model: "a:b".into(),
            limit: 10,
            read: 11,
        };
        assert_eq!(
            budget.to_string(),
            "a:b: ZN-L612 logic.input_budget: the records read for the call hold at least 11 \
             bytes, over the input limit of 10 bytes; call it on fewer records"
        );
        assert_eq!(over_input(1, 2).code, LogicCode::InputBudget);
    }
}
