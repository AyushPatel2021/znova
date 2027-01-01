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
    /// A recompute of `model` would newly point a computed reference at a record of `target` that a
    /// delete job is deleting (docs/decisions.md 2.2 "Deletes too big for one request"; the server
    /// answers `409 ZN-H444`). Nothing was written. `target` is the first reference column's (in
    /// column order) that the write newly set: the write cannot tell which check left a row out;
    /// `checked` holds every checked column's new targets (ids only, never shown).
    Deleting {
        model: String,
        target: String,
        checked: Vec<crate::effects::Checked>,
    },
    /// A computed money value of `model` did not fit its currency (`error` a [`DbError::Money`]:
    /// `ZN-S361`, `ZN-S365` or `ZN-S363`, docs/decisions.md 7.20 part 4); `field` the field its
    /// index names. Nothing was written.
    Money {
        model: String,
        field: Option<String>,
        error: DbError,
    },
    /// A settle of an outside write (a request, an action, a schedule: [`crate::Effects::meets_jobs`])
    /// met a row of `model` whose computed values or constraint a delete job in
    /// `zn_sql::cascade::PHASE` relies on (`zn_cascade_value`; docs/decisions.md 2.2, part 3b; the
    /// server answers `409 ZN-H446`). Nothing was written. `job` is the job holding the value, for the
    /// log only, never an answer; `None` when it left the phase between the read that left the row
    /// out and the read that names the job (refused all the same: a retry passes).
    Relied { model: String, job: Option<i64> },
    /// [`crate::Effects::settle_upstream`] was called between [`crate::Effects::mark`] and its
    /// `keep` or `undo`: a framework bug. An `undo` would take back what is due and leave the values
    /// written, so nothing was written.
    Marked,
    /// A delete would delete a row of `model`, or empty a reference of one, that the write must leave
    /// alone ([`crate::effects::Kept`], docs/decisions.md 2.2 "Locked records"; the server answers
    /// `409 ZN-H417`). Nothing was deleted. `model` is for the log, never an answer: the caller may
    /// not know the row.
    Kept { model: String },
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
            Self::Deleting { model, target, .. } => write!(
                f,
                "{model}: a computed reference would point at a record of {target} that is being deleted"
            ),
            Self::Money {
                model,
                field,
                error,
            } => write!(f, "{model}.{}: {error}", field.as_deref().unwrap_or("?")),
            Self::Relied { model, .. } => {
                write!(f, "a delete job relies on a value of {model}")
            }
            Self::Marked => f.write_str("a settle inside a mark"),
            Self::Kept { model } => {
                write!(
                    f,
                    "a delete reaches a record of {model} that must stay as it is"
                )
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

/// The engine's error for a batch whose rows got no answer memory while they were read (`error`, a
/// `ZN-S335`), for callers that report it like a batch over the input limit (`ZN-L612`): a smaller
/// batch needs less.
#[must_use]
pub fn over_memory(error: &DbError) -> LogicError {
    LogicError::new(
        zn_runtime::LogicCode::InputBudget,
        format!(
            "the records read for the call got no answer memory ({error}); call it on fewer \
             records"
        ),
    )
}

/// `ZN-L613`: the logic input limit setting (`ZN_LOGIC_INPUT_BYTES`) is not a whole number of
/// bytes from [`crate::runtime::InputBytes::MIN`] to [`crate::runtime::InputBytes::MAX`]; `given`
/// is the value as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputBytesError {
    pub given: String,
}

impl InputBytesError {
    /// The stable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        "ZN-L613"
    }
}

impl fmt::Display for InputBytesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use crate::runtime::InputBytes;
        write!(
            f,
            "ZN-L613: the logic input limit must be a whole number of bytes from {} to {} (the \
             memory limit of one runtime), not {:?}",
            InputBytes::MIN,
            InputBytes::MAX,
            self.given
        )
    }
}

impl std::error::Error for InputBytesError {}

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
        assert_eq!(LogicFault::Marked.to_string(), "a settle inside a mark");
        let kept = LogicFault::Kept {
            model: "a:b".into(),
        };
        assert_eq!(
            kept.to_string(),
            "a delete reaches a record of a:b that must stay as it is"
        );
        assert_eq!(over_input(1, 2).code, LogicCode::InputBudget);
        let busy = DbError::AnswerMemory {
            tenant_share: true,
            waited_ms: 0,
        };
        let memory = over_memory(&busy);
        assert_eq!(memory.code, LogicCode::InputBudget);
        assert!(memory.message.contains("ZN-S335"), "{}", memory.message);
    }
}
