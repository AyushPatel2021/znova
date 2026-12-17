//! Freezes the realm's built-ins before a bundle is evaluated (docs/decisions.md 2.1 "The realm is frozen
//! before the bundle"). The walk is JavaScript (`realm.js`), compiled once per process with the
//! adapter's own compiler and loaded from that bytecode into every runtime, which has no parser.

use std::sync::OnceLock;

use rquickjs::{Ctx, Module};

use super::{QuickJs, raw};
use crate::engine::{Bytecode, LogicEngine, Source};
use crate::error::LogicError;

/// The module name stack frames show for the walk.
const FILE: &str = "zn:realm.js";

/// The freeze, compiled on first use. A compile error is a bug in `realm.js`, kept and returned to
/// every build (the crate's tests load runtimes, so it never ships).
pub(super) fn code() -> Result<&'static Bytecode, LogicError> {
    static CODE: OnceLock<Result<Bytecode, LogicError>> = OnceLock::new();
    CODE.get_or_init(|| QuickJs.compile(&Source::new(FILE, include_str!("realm.js"))))
        .as_ref()
        .map_err(Clone::clone)
}

/// Evaluates the walk in `ctx`: every built-in reachable from the global object or through syntax is
/// frozen, the global object itself excepted (`globals::install` freezes it last).
pub(super) fn freeze(ctx: &Ctx<'_>, code: &Bytecode) -> rquickjs::Result<()> {
    raw::load_module(ctx.clone(), code)
        .and_then(Module::eval)
        .and_then(|(_, promise)| promise.finish::<()>())
}
