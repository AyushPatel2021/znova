//! Building the plan of a registry of 2,000 models of 30 fields (#929): every model watches the
//! same hub, so a watch build that searches the hub's watches for the one to merge into grows with
//! the square of the models.
//!
//! `plan_build <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations
//! and divides the difference by N, so building the registry cancels out.

use std::hint::black_box;

use zn_logic::plan::Plan;

#[path = "common/scale.rs"]
mod scale;

/// The models of the scale registry.
const MODELS: usize = 2_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let registry = scale::registry(MODELS)?;
    for _ in 0..n {
        black_box(Plan::new(black_box(&registry)));
    }
    Ok(())
}
