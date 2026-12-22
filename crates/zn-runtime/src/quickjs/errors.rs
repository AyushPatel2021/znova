//! Maps what QuickJS-ng throws to [`LogicError`]s with stable codes.

use std::cell::Cell;

use rquickjs::convert::Coerced;
use rquickjs::{CaughtError, Ctx, Exception, Type};

use crate::error::{LogicCode, LogicError, MAX_MESSAGE, MAX_STACK, capped, parse_stack};

/// How QuickJS-ng's messages for an allocation over the runtime's memory limit start: "out of memory"
/// itself, and "out of memory in regexp execution" when a regular expression's backtracking stack cannot
/// grow.
const OUT_OF_MEMORY: &str = "out of memory";

/// The error a hit deadline becomes, whatever the engine surfaced on the way.
pub(super) fn timeout() -> LogicError {
    LogicError::new(LogicCode::Timeout, "the logic ran past its CPU deadline")
}

/// Classifies a caught failure: allocation failures are `logic.memory`, the rest `fallback`
/// (`logic.error` for calls, `logic.load` for loading, `logic.contract` for reading results).
///
/// An uncatchable error (QuickJS-ng makes every `InternalError` one: out of memory, a string past the
/// engine's length limit, a corrupted regular expression, the deadline's interrupt) unwinds without
/// running the logic's `catch` or `finally` blocks, so module state it was updating may be half
/// written. Classifying one sets `uncatchable`, and the caller retires the runtime. Out of memory is
/// `logic.memory` only when the engine raised it: an `Error` logic throws with the same message stays
/// `fallback`.
///
/// Reading `message` and `stack` may run logic-defined getters, so callers keep the deadline armed while
/// classifying and turn the result into [`timeout`] when it fired. Any exception such a getter leaves
/// pending is cleared right after its read ([`discard_pending`]), before the next read can replace it.
/// At most [`MAX_MESSAGE`] bytes of a message and [`MAX_STACK`] bytes of a stack are copied out of the
/// engine, whatever their length there.
pub(super) fn classify<'js>(
    ctx: &Ctx<'js>,
    err: CaughtError<'js>,
    fallback: LogicCode,
    uncatchable: &Cell<bool>,
) -> LogicError {
    let error = match err {
        CaughtError::Exception(e) => {
            let engine = e.is_uncatchable_error();
            if engine {
                uncatchable.set(true);
            }
            // Each read may run a getter that leaves an exception pending, and a later throw replaces a
            // pending one in the engine, so each is checked before the next read.
            let message = text_of(&e, "message", MAX_MESSAGE).unwrap_or_default();
            discard_pending(ctx, uncatchable);
            let stack = text_of(&e, "stack", MAX_STACK).map_or_else(Vec::new, |s| parse_stack(&s));
            discard_pending(ctx, uncatchable);
            if engine && message.starts_with(OUT_OF_MEMORY) {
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
        CaughtError::Value(v) => match v.as_string().and_then(|s| text(s.clone(), MAX_MESSAGE)) {
            Some(text) if !text.is_empty() => LogicError::new(fallback, text),
            _ => LogicError::new(
                fallback,
                format!("the logic threw a {} instead of an Error", v.type_name()),
            ),
        },
        CaughtError::Error(rquickjs::Error::Allocation) => memory(),
        CaughtError::Error(e) => LogicError::new(fallback, e.to_string()),
    };
    // Nothing may stay pending into the next operation (reading a thrown string's text included).
    discard_pending(ctx, uncatchable);
    error
}

/// Clears the exception a host read left pending, so it cannot leak into the next operation, and sets
/// `uncatchable` when it was an uncatchable error (a getter the host ran that hit the memory limit
/// skipped its own `finally` blocks just the same).
pub(super) fn discard_pending(ctx: &Ctx<'_>, uncatchable: &Cell<bool>) {
    if ctx.catch().is_uncatchable_error() {
        uncatchable.set(true);
    }
}

pub(super) fn memory() -> LogicError {
    LogicError::new(LogicCode::Memory, "the logic ran out of its memory limit")
}

/// A property of a thrown error converted to text as `String(value)` would, at most `max` bytes of it
/// copied out of the engine ([`text`]); `None` when it is absent or cannot be read.
pub(super) fn text_of(error: &Exception<'_>, key: &str, max: usize) -> Option<String> {
    let value = error
        .get::<_, Option<Coerced<rquickjs::String>>>(key)
        .ok()??;
    text(value.0, max)
}

/// At most `max` bytes of an engine string ([`capped`]), with anything that is not valid UTF-8 (an
/// unpaired surrogate) replaced by U+FFFD. Only a prefix a little longer than `max` is decoded, so a
/// huge string costs the host no more than a short one (the engine converts it whole, inside its own
/// memory limit); `None` when the engine cannot convert it.
fn text(s: rquickjs::String<'_>, max: usize) -> Option<String> {
    let engine = s.to_cstring().ok()?;
    let bytes = engine.as_bytes();
    // Decoding never shrinks the text (each invalid sequence of up to 3 bytes becomes a 3-byte U+FFFD),
    // so a cut source longer than `max` still decodes to more than `max` bytes and is marked `...`.
    let cut = &bytes[..bytes.len().min(max.saturating_add(4))];
    Some(capped(&String::from_utf8_lossy(cut), max))
}
