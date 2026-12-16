//! A cached call through the runtime pool (docs/decisions.md 2.1 "Runtime cache by memory"): a
//! no-op call of one of eight tenants in turn, each with its runtime kept, so every call takes its
//! runtime from the cache and gives it back (the cache's two short locks), crosses to the engine
//! thread and back, and runs on QuickJS-ng. Built once before the loop; a build inside it fails.
//!
//! `pool_call <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations
//! and divides the difference by N, so start-up cancels out.

use std::hint::black_box;

use zn_runtime::{Batch, Call, Expect, ModuleKey, Pool, PoolConfig, QuickJs, Source};

const TENANTS: i64 = 8;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: i64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let pool = Pool::new(
        QuickJs,
        PoolConfig {
            threads: 1,
            ..PoolConfig::default()
        },
    )?;
    let source = Source::new("logic/noop.js", "export function noop() { return null; }\n");
    pool.install("bench", "1.0.0", &source)?;
    let noop = Call::new("noop", Batch::new(0), Expect::Json);
    let keys: Vec<ModuleKey> = (1..=TENANTS).map(|t| ModuleKey::new(t, "bench")).collect();
    for key in &keys {
        pool.call(key.clone(), noop.clone())?;
    }
    let built = pool.stats().builds;
    for i in 0..n {
        let key = keys
            .get(usize::try_from(i % TENANTS)?)
            .ok_or("no key")?
            .clone();
        black_box(pool.call(key, noop.clone())?);
    }
    if pool.stats().builds != built {
        return Err("a call built a runtime: the cache lost one".into());
    }
    Ok(())
}
