//! The engine-neutral bridge. An adapter (QuickJS-ng now; a WASM tier or V8 later) implements
//! [`LogicEngine`] and passes the conformance suite in `tests/conformance`; nothing else in the framework
//! knows which engine runs.

use std::sync::Arc;

use crate::call::{Call, Limits, Output};
use crate::error::{LogicCode, LogicError};

/// A module's logic as plain JavaScript (an ES module whose exports are the logic functions), with types
/// already stripped preserving line and column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The name stack frames show: the module-relative path of the TypeScript file (`logic/order.ts`).
    pub file: String,
    pub text: String,
}

impl Source {
    #[must_use]
    pub fn new(file: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            text: text.into(),
        }
    }
}

/// Compiled logic for one engine build. Only an adapter in this crate can make one (from source it
/// compiled itself in this process), so foreign or tampered bytes never reach the engine's loader, which
/// trusts its input (see `quickjs/raw.rs`). Never add `Deserialize`, a public constructor or any way to
/// load it from storage or the network: persisting compiled logic needs a signed, versioned format first.
/// Cheap to clone: the bytes are shared.
#[derive(Clone, PartialEq, Eq)]
pub struct Bytecode {
    engine: &'static str,
    file: Arc<str>,
    bytes: Arc<[u8]>,
}

impl Bytecode {
    pub(crate) fn new(engine: &'static str, file: &str, bytes: Vec<u8>) -> Self {
        Self {
            engine,
            file: file.into(),
            bytes: bytes.into(),
        }
    }

    /// The adapter that compiled it.
    #[must_use]
    pub fn engine(&self) -> &'static str {
        self.engine
    }

    /// The source file name it was compiled from.
    #[must_use]
    pub fn file(&self) -> &str {
        &self.file
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Refuses bytecode compiled by another adapter.
    pub(crate) fn check_engine(&self, engine: &'static str) -> Result<(), LogicError> {
        if self.engine == engine {
            Ok(())
        } else {
            Err(LogicError::new(
                LogicCode::Load,
                format!("bytecode of engine {} cannot load in {engine}", self.engine),
            ))
        }
    }
}

impl std::fmt::Debug for Bytecode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bytecode")
            .field("engine", &self.engine)
            .field("file", &self.file)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// An engine adapter. Shared by every engine thread, so it holds configuration only.
pub trait LogicEngine: Send + Sync + 'static {
    /// A loaded module. Bound to the thread that made it (engine runtimes are not `Send`).
    type Instance: LogicInstance;

    /// A stable adapter name, recorded in its bytecode.
    fn name(&self) -> &'static str;

    /// Compiles a module once; the result loads fast on any engine thread. Blocking, within the
    /// adapter's compile limits (QuickJS-ng: [`crate::CompileLimits`]).
    ///
    /// # Errors
    /// `logic.load` when the source does not compile (with the position of the syntax error), is over
    /// the byte limit or nests past the stack limit; `logic.timeout` past the compile deadline;
    /// `logic.unavailable` when every compile slot is taken.
    fn compile(&self, source: &Source) -> Result<Bytecode, LogicError>;

    /// A fresh runtime with `limits`, the module loaded from `code` and evaluated.
    ///
    /// # Errors
    /// `logic.load` when the bytecode is another adapter's or evaluating the module fails;
    /// `logic.timeout`/`logic.memory` when evaluating it exceeds the limits.
    fn instantiate(&self, code: &Bytecode, limits: &Limits) -> Result<Self::Instance, LogicError>;

    /// [`LogicEngine::compile`] then [`LogicEngine::instantiate`].
    ///
    /// # Errors
    /// As those two.
    fn load(&self, source: &Source, limits: &Limits) -> Result<Self::Instance, LogicError> {
        self.instantiate(&self.compile(source)?, limits)
    }
}

/// A loaded module in its own runtime.
pub trait LogicInstance {
    /// Runs one exported function on a batch and checks its result against `call.expect`.
    ///
    /// # Errors
    /// Every [`LogicCode`] but `logic.load` and `logic.unavailable`. After `logic.timeout`,
    /// `logic.memory` or any error the logic could not catch the instance is
    /// [poisoned](LogicInstance::poisoned).
    fn call(&mut self, call: &Call) -> Result<Output, LogicError>;

    /// The names of the module's exported functions, sorted.
    fn exports(&self) -> Vec<String>;

    /// Bytes the runtime holds now.
    fn memory_used(&self) -> usize;

    /// True once a limit was hit: engine limits have known gaps, so such a runtime is never trusted
    /// again and the pool replaces it.
    fn poisoned(&self) -> bool;

    /// Bytes the runtime held when last measured: as built, then after the calls that measure
    /// (a slow or failed call, and every few calls). A field read, so the pool reads it after
    /// every call to account the runtime against its memory budget; [`LogicInstance::memory_used`]
    /// measures now and may walk the heap.
    fn memory_held(&self) -> usize;

    /// Measures now when a call ran since the last measure, and returns the bytes held then
    /// (`None` when nothing ran since). A runtime then holding 90 % of its limit is
    /// [poisoned](LogicInstance::poisoned), as after a call. The pool calls it off the call path,
    /// once a tick, so a runtime that grew on calls too fast to measure is accounted within a tick.
    fn remeasure(&mut self) -> Option<usize>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytecode_knows_its_engine() {
        let code = Bytecode::new("a", "logic/x.ts", vec![1, 2, 3]);
        assert_eq!(
            (code.engine(), code.file(), code.len()),
            ("a", "logic/x.ts", 3)
        );
        assert!(!code.is_empty());
        assert_eq!(code.bytes(), &[1, 2, 3]);
        assert!(code.check_engine("a").is_ok());
        let err = code.check_engine("b").err().map(|e| e.code);
        assert_eq!(err, Some(LogicCode::Load));
        assert_eq!(
            format!("{code:?}"),
            "Bytecode { engine: \"a\", file: \"logic/x.ts\", len: 3 }"
        );
        assert_eq!(
            Source::new("f", "t"),
            Source {
                file: "f".into(),
                text: "t".into()
            }
        );
    }
}
