//! What can make a compute group due within one settle, in a registry of 2,000 models of 30 fields
//! (#929): per iteration one [`Plan::upstream`] of each of the scale probes in turn (the last
//! model's `c`, the hub's `b`, the self-feeding `node.total`). The walk's cost is the size of what
//! it reaches; a scan of the registry's watches per group reached would multiply it by about the
//! registry's size.
//!
//! `watch_reach <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations
//! and divides the difference by N, so building the registry and the plan cancels out. Only nearly:
//! the registry's maps hash with a seed drawn per process, so the start-up's count differs between
//! the two runs by up to about a million instructions, which 3,000 iterations of a walk of about
//! 2,500 left as a 12 % swing (#965). The crate declares 200,000 iterations, which divide it to a
//! few instructions; the plan's own maps hash with a fixed seed, so the walk itself costs the same
//! in every run.

use std::hint::black_box;

use zn_logic::plan::Plan;

#[path = "common/scale.rs"]
mod scale;

/// The models of the scale registry.
const MODELS: usize = 2_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let registry = scale::registry(MODELS)?;
    let plan = Plan::new(&registry);
    let probes = scale::probes(&registry, MODELS);
    let mut turns = probes.iter().cycle();
    for _ in 0..n {
        let Some(&(model, group)) = turns.next() else {
            break;
        };
        black_box(plan.upstream(black_box(model), black_box(group)));
    }
    Ok(())
}
