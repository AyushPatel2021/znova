//! Resource limits of a runtime and the deadline of its calls.

use std::time::Duration;

use crate::error::LogicError;

/// Resource limits of a runtime and the default deadline of its calls.
///
/// # How far past the deadline a call can run
///
/// The CPU deadline is checked by the engine, not enforced by the operating system. QuickJS-ng asks the
/// host whether to stop once every 10,000 ticks of an interrupt counter, which counts down on calls,
/// backward jumps (loop iterations), regular-expression steps and the element loops of some builtins.
/// Plain JavaScript therefore stops within about 10,000 cheap steps of the deadline: 0.1 ms measured.
/// A builtin that does its work in one native step without asking (`JSON.stringify` of a large value,
/// `Array.prototype.join`, `String.prototype.repeat`) runs to its end first. Its work is bounded by the
/// data it can touch, which must fit in [`Limits::memory_bytes`], so the overrun is bounded by the time
/// to process the runtime's memory once, but that can be long: on the development laptop (release build,
/// i5-8350U) `JSON.stringify` of a 1.5-million-element array ran 0.75 s past a 10 ms deadline, `join`
/// of it 0.11 s, `repeat` 3 ms, a default `sort` 5 ms. Reading a result back (`JSON.stringify` again)
/// has the same bound; copying it into Rust is bounded by [`Limits::output_bytes`]. No hard wall-clock
/// limit exists yet: the killable worker process of docs/decisions.md section 2.1 is planned, not built,
/// so until it is, this overrun is the bound.
///
/// # Loading a module has its own deadline
///
/// Deadlines are measured on the monotonic clock, so time the thread waits for a CPU (a busy host, a
/// page coming back from swap) counts against them. Evaluating a module runs once per runtime and does
/// not grow with any batch, so it gets [`Limits::load_cpu`], long enough that a loaded host never fails
/// a module that loads in milliseconds when idle, while a module that never finishes loading is still
/// stopped. A call keeps [`Limits::cpu`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Memory limit of the whole runtime, enforced by the engine's allocator.
    pub memory_bytes: usize,
    /// Maximum JS stack depth in bytes, at most [`Limits::MAX_STACK_BYTES`].
    pub stack_bytes: usize,
    /// Largest input batch accepted ([`Batch::byte_size`](crate::Batch::byte_size)).
    pub input_bytes: usize,
    /// Largest result copied out of the engine: the bytes of strings and result keys copied, and for
    /// JSON results an upper bound of the host memory parsing takes (three times the text, for the
    /// copied strings and the parser's growing scratch buffer, plus the parsed values), counted before
    /// it is parsed. Over it is `logic.contract`, so a result can never exhaust host memory.
    pub output_bytes: usize,
    /// Default CPU deadline of a call. See the type docs for how far past it a call can run.
    pub cpu: Duration,
    /// The longest deadline a call may ask for ([`Call::cpu`](crate::Call::cpu) is clamped to it).
    pub max_cpu: Duration,
    /// Deadline of evaluating the module when it loads (see the type docs: not a call's deadline).
    pub load_cpu: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 << 20,
            stack_bytes: 512 << 10,
            input_bytes: 32 << 20,
            output_bytes: 32 << 20,
            cpu: Duration::from_secs(1),
            max_cpu: Duration::from_secs(30),
            load_cpu: Duration::from_secs(10),
        }
    }
}

impl Limits {
    /// The largest stack limit an engine enforces: rquickjs reads a larger one as 0, which turns the
    /// engine's stack check off, so a runaway recursion would overflow the engine thread's native stack.
    pub const MAX_STACK_BYTES: usize = 16 << 20;

    /// The deadline of a call that asks for `requested`: the default when it asks for none, never more
    /// than [`Limits::max_cpu`].
    #[must_use]
    pub fn effective_cpu(&self, requested: Option<Duration>) -> Duration {
        requested.unwrap_or(self.cpu).min(self.max_cpu)
    }

    /// Engines read 0 as "no limit", so every limit must be positive, and the stack limit at most
    /// [`Limits::MAX_STACK_BYTES`], above which the engine reads it as 0 too.
    ///
    /// # Errors
    /// `logic.input` naming the first limit that is 0, or the stack limit when it is too large.
    pub fn validate(&self) -> Result<(), LogicError> {
        if self.stack_bytes > Self::MAX_STACK_BYTES {
            return Err(LogicError::input(format!(
                "limit stack_bytes must be at most {} bytes",
                Self::MAX_STACK_BYTES
            )));
        }
        let zero = [
            ("memory_bytes", self.memory_bytes == 0),
            ("stack_bytes", self.stack_bytes == 0),
            ("input_bytes", self.input_bytes == 0),
            ("output_bytes", self.output_bytes == 0),
            ("cpu", self.cpu.is_zero()),
            ("max_cpu", self.max_cpu.is_zero()),
            ("load_cpu", self.load_cpu.is_zero()),
        ];
        match zero.iter().find(|(_, is_zero)| *is_zero) {
            Some((name, _)) => Err(LogicError::input(format!("limit {name} must be positive"))),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LogicCode;

    #[test]
    fn default_limits_are_valid() {
        let limits = Limits::default();
        assert!(limits.memory_bytes > limits.stack_bytes && limits.cpu > Duration::ZERO);
        assert_eq!(limits.validate(), Ok(()));
    }

    #[test]
    fn deadlines_are_clamped_to_the_maximum() {
        let limits = Limits::default();
        assert_eq!(limits.effective_cpu(None), limits.cpu);
        assert_eq!(
            limits.effective_cpu(Some(Duration::from_millis(5))),
            Duration::from_millis(5)
        );
        assert_eq!(limits.effective_cpu(Some(Duration::MAX)), limits.max_cpu);
    }

    #[test]
    fn zero_limits_are_refused() {
        type Zero = fn(&mut Limits);
        let cases: [(&str, Zero); 7] = [
            ("memory_bytes", |l| l.memory_bytes = 0),
            ("stack_bytes", |l| l.stack_bytes = 0),
            ("input_bytes", |l| l.input_bytes = 0),
            ("output_bytes", |l| l.output_bytes = 0),
            ("cpu", |l| l.cpu = Duration::ZERO),
            ("max_cpu", |l| l.max_cpu = Duration::ZERO),
            ("load_cpu", |l| l.load_cpu = Duration::ZERO),
        ];
        for (name, zero) in cases {
            let mut limits = Limits::default();
            zero(&mut limits);
            let err = limits
                .validate()
                .map_err(|e| (e.code, e.message.contains(name)));
            assert_eq!(err, Err((LogicCode::Input, true)), "{name}");
        }
    }

    #[test]
    fn a_stack_limit_the_engine_would_ignore_is_refused() {
        let at = Limits {
            stack_bytes: Limits::MAX_STACK_BYTES,
            ..Limits::default()
        };
        assert_eq!(at.validate(), Ok(()));
        let over = Limits {
            stack_bytes: Limits::MAX_STACK_BYTES + 1,
            ..Limits::default()
        };
        let err = over
            .validate()
            .map_err(|e| (e.code, e.message.contains("stack_bytes")));
        assert_eq!(err, Err((LogicCode::Input, true)));
    }
}
