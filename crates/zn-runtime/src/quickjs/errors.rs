//! Maps what QuickJS-ng throws to [`LogicError`]s with stable codes.

use rquickjs::{CaughtError, Ctx, Type};

use crate::error::{LogicCode, LogicError, parse_stack};

/// QuickJS-ng's message for an allocation over the runtime's memory limit.
const OUT_OF_MEMORY: &str = "out of memory";

/// The error a hit deadline becomes, whatever the engine surfaced on the way.
pub(super) fn timeout() -> LogicError {
    LogicError::new(LogicCode::Timeout, "the logic ran past its CPU deadline")
}

/// Classifies a caught failure: allocation failures are `logic.memory`, the rest `fallback`
/// (`logic.error` for calls, `logic.load` for loading, `logic.contract` for reading results).
///
/// Reading `message` and `stack` may run logic-defined getters, so callers keep the deadline armed while
/// classifying and turn the result into [`timeout`] when it fired. Any exception such a getter leaves
/// pending is cleared here.
pub(super) fn classify<'js>(
    ctx: &Ctx<'js>,
    err: CaughtError<'js>,
    fallback: LogicCode,
) -> LogicError {
    let error = match err {
        CaughtError::Exception(e) => {
            let message = e.message().unwrap_or_default();
            let stack = e.stack().as_deref().map_or_else(Vec::new, parse_stack);
            if message == OUT_OF_MEMORY {
                memory().with_stack(stack)
            } else if message.is_empty() {
                LogicError::new(fallback, "the logic threw an Error without a message")
                    .with_stack(stack)
            } else {
                LogicError::new(fallback, message).with_stack(stack)
            }
        }
        // When even the error object cannot be allocated, the engine leaves no exception value.
        CaughtError::Value(v) if v.type_of() == Type::Uninitialized => memory(),
        CaughtError::Value(v) => match v.as_string().and_then(|s| s.to_string().ok()) {
            Some(text) if !text.is_empty() => LogicError::new(fallback, text),
            _ => LogicError::new(
                fallback,
                format!("the logic threw a {} instead of an Error", v.type_name()),
            ),
        },
        CaughtError::Error(rquickjs::Error::Allocation) => memory(),
        CaughtError::Error(e) => LogicError::new(fallback, e.to_string()),
    };
    // A getter interrupted or throwing above leaves its exception pending; it must not leak into the
    // next operation.
    drop(ctx.catch());
    error
}

fn memory() -> LogicError {
    LogicError::new(LogicCode::Memory, "the logic ran out of its memory limit")
}
