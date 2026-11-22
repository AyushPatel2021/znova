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
        }
    }
}

impl std::error::Error for LogicFault {}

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
    }
}
