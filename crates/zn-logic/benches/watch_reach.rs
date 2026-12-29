//! What can make a compute group due within one settle, in a registry of 2,000 models of 30 fields
//! (#929): per iteration one walk of each of the scale probes in turn (the last model's `c`, the
//! hub's `b`, the self-feeding `node.total`). The walk's cost is the size of what it reaches; a scan
//! of the registry's watches per group reached would multiply it by about the registry's size.
//!
//! `watch_reach <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations
//! and divides the difference by N, so building the registry and the plan cancels out.

use std::collections::BTreeSet;
use std::hint::black_box;

use zn_engine::registry::{ModelRef, Registry};
use zn_logic::plan::{Plan, Target, Watch};

#[path = "common/scale.rs"]
mod scale;

/// The models of the scale registry.
const MODELS: usize = 2_000;

/// The groups reached, whether the start feeds itself, and the watches on the way.
type Reach<'p> = (
    BTreeSet<(ModelRef, usize)>,
    bool,
    Vec<(ModelRef, &'p Watch)>,
);

/// The walk before the reverse index: each group reached scans every watch of the registry.
fn scan<'p>(registry: &Registry, plan: &'p Plan, model: ModelRef, group: usize) -> Reach<'p> {
    let start = (model, group);
    let mut reached = BTreeSet::from([start]);
    let mut feeds_itself = false;
    let mut todo = vec![start];
    let mut watches: Vec<(ModelRef, &Watch)> = Vec::new();
    while let Some((owner, g)) = todo.pop() {
        for watched in registry.models() {
            let at = watched.handle();
            for watch in plan.watches(at) {
                if watch.owner != owner || watch.target != Target::Compute(g) {
                    continue;
                }
                watches.push((at, watch));
                for (i, up) in plan.computes(at).iter().enumerate() {
                    if !up.fields.iter().any(|f| watch.triggers.contains(f)) {
                        continue;
                    }
                    if (at, i) == start {
                        feeds_itself = true;
                    } else if reached.insert((at, i)) {
                        todo.push((at, i));
                    }
                }
            }
        }
    }
    (reached, feeds_itself, watches)
}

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
        black_box(scan(&registry, &plan, black_box(model), black_box(group)));
    }
    Ok(())
}
