//! A logic runtime built from bytecode (docs/decisions.md 2.1 "The realm is frozen before the bundle"):
//! a new QuickJS-ng runtime and context, the realm frozen before the bundle, and a small module loaded
//! from its compiled bytecode, then dropped. This is what a tenant's first call and every runtime the
//! cache let go pay; the realm freeze is most of it. Compiled once and built once before the loop, so
//! the realm's own bytecode (compiled once per process) is start-up.
//!
//! `instantiate <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations
//! and divides the difference by N, so start-up cancels out.

use std::hint::black_box;

use zn_runtime::{Limits, LogicEngine, QuickJs, Source};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u32 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let code = QuickJs.compile(&Source::new(
        "logic/noop.js",
        "export function noop() { return null; }\n",
    ))?;
    let limits = Limits::default();
    drop(QuickJs.instantiate(&code, &limits)?);
    for _ in 0..n {
        black_box(QuickJs.instantiate(&code, &limits)?);
    }
    Ok(())
}
