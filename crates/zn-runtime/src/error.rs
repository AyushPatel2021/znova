//! Typed errors of the logic bridge. Every error carries a stable `ZN-L6xx` code and a `logic.*` name, both
//! listed in `docs/error-codes.md`, so the API, MCP and UI expose them unchanged whatever engine ran.

use std::fmt;
use std::num::NonZeroU32;
use std::time::Duration;

/// The kind of a logic failure. Codes are never renumbered or reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicCode {
    /// `ZN-L601 logic.timeout`: the call ran past its CPU deadline and was interrupted.
    Timeout,
    /// `ZN-L602 logic.memory`: the runtime hit its memory limit.
    Memory,
    /// `ZN-L603 logic.error`: the logic threw; the error carries the message and the source positions.
    Error,
    /// `ZN-L604 logic.contract`: the logic returned something other than the declared output shape.
    Contract,
    /// `ZN-L605 logic.not_found`: the module is not installed, or does not export the function.
    NotFound,
    /// `ZN-L606 logic.load`: the source does not compile, or the bytecode cannot be loaded or evaluated.
    Load,
    /// `ZN-L607 logic.input`: the host built an invalid batch (lengths, names, offsets); a batch over
    /// the input limit is `ZN-L612` ([`LogicCode::InputBudget`]).
    Input,
    /// `ZN-L608 logic.unavailable`: the runtime pool is shut down or a worker thread is gone.
    Unavailable,
    /// `ZN-L609 logic.expired`: the call's deadline passed while it waited in its engine thread's
    /// queue; it never ran.
    Expired,
    /// `ZN-L610 logic.tenant_busy`: the tenant's calls queued on this engine thread are at their cap
    /// ([`crate::PoolConfig::queue_per_tenant`]); refused at once, other tenants' calls still queue.
    TenantBusy,
    /// `ZN-L611 logic.late`: the call's deadline had already passed when it was submitted.
    Late,
    /// `ZN-L612 logic.input_budget`: the input batch is over [`crate::Limits::input_bytes`]: found
    /// by the host while it read the batch's records, or by the engine before the call.
    InputBudget,
    /// `ZN-L630 logic.open_target`: an action's answer opens a screen at a target the action does
    /// not declare (docs/decisions.md 2.2, 4.5); judged by the host before any op applies.
    OpenTarget,
    /// `ZN-L631 logic.open_no_screen`: a write set opens a screen from a call that has none (a
    /// schedule run).
    OpenNoScreen,
    /// `ZN-L632 logic.open_unresolved`: an answer's `open` has a malformed id or a filter that is not
    /// filter JSON (found here), or names a model or view the module does not see, a view of another
    /// model, an id past 2^53 - 1, an undeclared label, an id with a filter, or a filter the engine
    /// refuses (found by the host).
    OpenUnresolved,
}

impl LogicCode {
    /// Every code, in numbering order (the numbers between are other rows of docs/error-codes.md: a
    /// setting's, or the SDK glue's, raised as `logic.error`).
    pub const ALL: [Self; 15] = [
        Self::Timeout,
        Self::Memory,
        Self::Error,
        Self::Contract,
        Self::NotFound,
        Self::Load,
        Self::Input,
        Self::Unavailable,
        Self::Expired,
        Self::TenantBusy,
        Self::Late,
        Self::InputBudget,
        Self::OpenTarget,
        Self::OpenNoScreen,
        Self::OpenUnresolved,
    ];

    /// The stable `ZN-L6xx` code.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Timeout => "ZN-L601",
            Self::Memory => "ZN-L602",
            Self::Error => "ZN-L603",
            Self::Contract => "ZN-L604",
            Self::NotFound => "ZN-L605",
            Self::Load => "ZN-L606",
            Self::Input => "ZN-L607",
            Self::Unavailable => "ZN-L608",
            Self::Expired => "ZN-L609",
            Self::TenantBusy => "ZN-L610",
            Self::Late => "ZN-L611",
            Self::InputBudget => "ZN-L612",
            Self::OpenTarget => "ZN-L630",
            Self::OpenNoScreen => "ZN-L631",
            Self::OpenUnresolved => "ZN-L632",
        }
    }

    /// The engine-neutral name (`logic.timeout`, ...).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Timeout => "logic.timeout",
            Self::Memory => "logic.memory",
            Self::Error => "logic.error",
            Self::Contract => "logic.contract",
            Self::NotFound => "logic.not_found",
            Self::Load => "logic.load",
            Self::Input => "logic.input",
            Self::Unavailable => "logic.unavailable",
            Self::Expired => "logic.expired",
            Self::TenantBusy => "logic.tenant_busy",
            Self::Late => "logic.late",
            Self::InputBudget => "logic.input_budget",
            Self::OpenTarget => "logic.open_target",
            Self::OpenNoScreen => "logic.open_no_screen",
            Self::OpenUnresolved => "logic.open_unresolved",
        }
    }
}

/// One stack frame. Types are stripped preserving line and column, so these are positions in the
/// module's TypeScript source too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// The function name, when the frame has one.
    pub function: Option<String>,
    pub file: String,
    /// 1-based.
    pub line: u32,
    /// 1-based.
    pub column: u32,
}

/// A failed compile, load or call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicError {
    pub code: LogicCode,
    /// The logic's own error message, or the host's description of the failure. Host-written text never
    /// contains input values; logic-written text is the module author's and may quote record values the
    /// calling user can read, so it goes to that user and to logs of that tenant only. At most
    /// [`MAX_MESSAGE`] bytes.
    pub message: String,
    /// Innermost frame first; empty when the failure has no source position.
    pub stack: Vec<Frame>,
    /// [`LogicError::retry_after`] in whole milliseconds, rounded up: four bytes, so the error,
    /// carried inside every caller's own error type, stays its size.
    retry_ms: Option<NonZeroU32>,
}

/// At most this many frames are kept (deep recursion would otherwise produce thousands).
pub const MAX_FRAMES: usize = 32;

/// Longer messages are cut at a character boundary and end in `...`.
pub const MAX_MESSAGE: usize = 1024;

/// At most this many bytes of an engine stack trace are read; frames past it are dropped.
pub const MAX_STACK: usize = 64 << 10;

/// Longer function and file names in a [`Frame`] are cut like messages.
pub const MAX_NAME: usize = 256;

impl LogicError {
    #[must_use]
    pub fn new(code: LogicCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: cap(message.into()),
            stack: Vec::new(),
            retry_ms: None,
        }
    }

    #[must_use]
    pub fn with_stack(mut self, stack: Vec<Frame>) -> Self {
        self.stack = stack;
        self
    }

    pub(crate) fn input(message: impl Into<String>) -> Self {
        Self::new(LogicCode::Input, message)
    }

    pub(crate) fn contract(message: impl Into<String>) -> Self {
        Self::new(LogicCode::Contract, message)
    }

    /// This error, saying the refused work may succeed when tried again after `wait`
    /// ([`LogicError::retry_after`]; whole milliseconds, rounded up, at least one, at most
    /// `u32::MAX`).
    #[must_use]
    pub fn retry_in(mut self, wait: Duration) -> Self {
        let ms = wait.as_nanos().div_ceil(1_000_000);
        self.retry_ms = Some(u32::try_from(ms).ok().and_then(NonZeroU32::new).unwrap_or(
            if ms == 0 {
                NonZeroU32::MIN
            } else {
                NonZeroU32::MAX
            },
        ));
        self
    }

    /// How long until the refused work may succeed when tried again, when the refusal knows: the
    /// rest of the window a failed build of the tenant's runtime is refused for
    /// (`logic.unavailable`, docs/decisions.md 2.1 "Failed builds back off"), at most
    /// `PoolConfig::load_backoff`. `None` for every other error.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_ms
            .map(|ms| Duration::from_millis(u64::from(ms.get())))
    }
}

impl fmt::Display for LogicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}: {}",
            self.code.code(),
            self.code.name(),
            self.message
        )?;
        if let Some(top) = self.stack.first() {
            write!(f, " (at {}:{}:{})", top.file, top.line, top.column)?;
        }
        Ok(())
    }
}

impl std::error::Error for LogicError {}

fn cap(message: String) -> String {
    if message.len() > MAX_MESSAGE {
        capped(&message, MAX_MESSAGE)
    } else {
        message
    }
}

/// `text` when it has at most `max` bytes (`max` at least 3), else its longest prefix that leaves room
/// for `...`, cut at a character boundary, followed by `...`.
pub(crate) fn capped(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut cut = prefix(text, max.saturating_sub(3)).to_owned();
    cut.push_str("...");
    cut
}

/// The longest prefix of `text` with at most `max` bytes that ends at a character boundary.
pub(crate) fn prefix(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Parses an engine stack trace of lines `at name (file:line:col)` or `at file:line:col`. Frames without
/// a position (native code) are skipped; at most [`MAX_FRAMES`] are kept, names are cut to [`MAX_NAME`]
/// bytes.
#[must_use]
pub fn parse_stack(stack: &str) -> Vec<Frame> {
    stack
        .lines()
        .filter_map(parse_frame)
        .take(MAX_FRAMES)
        .collect()
}

fn parse_frame(line: &str) -> Option<Frame> {
    let rest = line.trim().strip_prefix("at ")?;
    let (function, location) = match rest.strip_suffix(')').and_then(|r| r.rsplit_once(" (")) {
        Some((name, loc)) => (Some(name), loc),
        None => (None, rest),
    };
    let (head, column) = location.rsplit_once(':')?;
    let (file, line_no) = head.rsplit_once(':')?;
    if file.is_empty() {
        return None;
    }
    Some(Frame {
        function: function.map(|f| capped(f, MAX_NAME)),
        file: capped(file, MAX_NAME),
        line: line_no.parse().ok()?,
        column: column.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_distinct_ascending_and_each_in_its_row() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/error-codes.md");
        let rows = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mut seen = std::collections::HashSet::new();
        let mut last = 600;
        for code in LogicCode::ALL {
            let number: u32 = code
                .code()
                .strip_prefix("ZN-L")
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("{}", code.code()));
            assert!(number > last, "{} after ZN-L{last}", code.code());
            last = number;
            assert!(code.name().starts_with("logic."));
            assert!(seen.insert(code.name()));
            // Its row names both the code and the name, and is raised (not reserved).
            let row = rows
                .lines()
                .find(|l| l.starts_with(&format!("| `{}` |", code.code())))
                .unwrap_or_else(|| panic!("no row of {} in docs/error-codes.md", code.code()));
            assert!(row.contains(code.name()), "{row}");
            assert!(!row.to_lowercase().contains("reserved"), "{row}");
        }
    }

    #[test]
    fn parses_named_anonymous_and_native_frames() {
        let stack = "    at f (logic/order.js:3:15)\n    at logic/bad.js:2:2\n    at <native>\n    at g (native)\n";
        let frames = parse_stack(stack);
        assert_eq!(
            frames,
            vec![
                Frame {
                    function: Some("f".into()),
                    file: "logic/order.js".into(),
                    line: 3,
                    column: 15
                },
                Frame {
                    function: None,
                    file: "logic/bad.js".into(),
                    line: 2,
                    column: 2
                },
            ]
        );
    }

    #[test]
    fn rejects_malformed_positions() {
        assert_eq!(parse_stack("at f (a.js:x:1)"), vec![]);
        assert_eq!(parse_stack("at f (a.js:1:y)"), vec![]);
        assert_eq!(parse_stack("at :1:2"), vec![]);
        assert_eq!(parse_stack("not a frame"), vec![]);
    }

    #[test]
    fn caps_the_number_of_frames() {
        let stack = "at d (a.js:1:1)\n".repeat(MAX_FRAMES * 3);
        assert_eq!(parse_stack(&stack).len(), MAX_FRAMES);
    }

    #[test]
    fn long_messages_are_cut_at_a_char_boundary() {
        assert_eq!(LogicError::new(LogicCode::Error, "short").message, "short");
        let exact = "a".repeat(MAX_MESSAGE);
        assert_eq!(
            LogicError::new(LogicCode::Error, exact.clone()).message,
            exact
        );
        let long = LogicError::new(LogicCode::Error, "é".repeat(MAX_MESSAGE));
        assert!(long.message.len() <= MAX_MESSAGE && long.message.ends_with("..."));
        assert!(
            long.message
                .trim_end_matches("...")
                .chars()
                .all(|c| c == 'é')
        );
    }

    #[test]
    fn display_shows_code_name_message_and_top_position() {
        let plain = LogicError::new(LogicCode::Timeout, "over 50 ms");
        assert_eq!(plain.to_string(), "ZN-L601 logic.timeout: over 50 ms");
        let placed =
            LogicError::new(LogicCode::Error, "boom").with_stack(parse_stack("at f (a.js:3:5)"));
        assert_eq!(
            placed.to_string(),
            "ZN-L603 logic.error: boom (at a.js:3:5)"
        );
    }

    #[test]
    fn prefixes_and_caps_end_at_char_boundaries() {
        assert_eq!(prefix("abc", 5), "abc");
        assert_eq!(prefix("abc", 2), "ab");
        assert_eq!(prefix("aé", 2), "a");
        assert_eq!(prefix("é", 0), "");
        assert_eq!(capped("abcdef", 6), "abcdef");
        assert_eq!(capped("abcdefg", 6), "abc...");
        assert_eq!(capped("ééé", 5), "é...");
        assert_eq!(capped("ééé", 4), "...");
        assert_eq!(capped("aééé", 6), "aé...");
    }

    #[test]
    fn long_frame_names_are_cut() {
        let name = "f".repeat(MAX_NAME * 4);
        let file = format!("{}.js", "d/".repeat(MAX_NAME));
        let frames = parse_stack(&format!("at {name} ({file}:3:5)"));
        let [frame] = frames.as_slice() else {
            panic!("one frame: {frames:?}");
        };
        let function = frame.function.as_deref().unwrap_or_default();
        assert_eq!((function.len(), frame.file.len()), (MAX_NAME, MAX_NAME));
        assert!(function.ends_with("...") && frame.file.ends_with("..."));
        assert_eq!((frame.line, frame.column), (3, 5));
    }

    #[test]
    fn a_refusal_carries_its_wait_in_whole_milliseconds_rounded_up() {
        let e = || LogicError::new(LogicCode::Unavailable, "refused");
        assert_eq!(e().retry_after(), None, "none unless the refusal knows");
        let ms = Duration::from_millis;
        assert_eq!(e().retry_in(ms(250)).retry_after(), Some(ms(250)));
        assert_eq!(
            e().retry_in(Duration::from_micros(1200)).retry_after(),
            Some(ms(2))
        );
        assert_eq!(e().retry_in(Duration::ZERO).retry_after(), Some(ms(1)));
        assert_eq!(
            e().retry_in(Duration::MAX).retry_after(),
            Some(ms(u64::from(u32::MAX)))
        );
        // It never shows in the text, and the error stays its size inside callers' errors.
        assert_eq!(e().retry_in(ms(5)).to_string(), e().to_string());
        assert_eq!(
            std::mem::size_of::<LogicError>(),
            std::mem::size_of::<(LogicCode, String, Vec<Frame>)>()
        );
    }
}
