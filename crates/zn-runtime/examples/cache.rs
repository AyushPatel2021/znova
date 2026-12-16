//! The runtime cache under many tenants: `cargo run -p zn-runtime --release --example cache [tenants]
//! [rounds]` (100 and 3 by default).
//!
//! Installs the sales example's bundle once, then calls one formula compute on a one-row batch for
//! every tenant in turn (round robin), `rounds` times, through the pool with its default settings
//! (one engine thread per core, the default memory budget). Prints the runtimes built per call and
//! the median and 90th percentile call time, so a cache that evicts runtimes another tenant needs
//! again shows as builds near one per call (docs/decisions.md 2.1 "Runtime cache by memory").
#![allow(clippy::print_stdout, reason = "a probe reports on stdout")]

use std::error::Error;
use std::time::{Duration, Instant};

use zn_runtime::{
    Batch, Call, Column, ColumnSpec, ColumnType, Expect, ModuleKey, Pool, PoolConfig, QuickJs,
    Source, Values,
};

/// The sales example as zn-build bundles it.
const SALES: &str = include_str!("../../../spec/examples/sales/dist/logic.js");

fn percentile(samples: &mut [Duration], at: usize) -> Duration {
    samples.sort();
    let i = (samples.len() * at / 100).min(samples.len().saturating_sub(1));
    samples.get(i).copied().unwrap_or_default()
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let tenants: i64 = args.next().map_or(Ok(100), |a| a.parse())?;
    let rounds: usize = args.next().map_or(Ok(3), |a| a.parse())?;
    let config = PoolConfig::default();
    let pool = Pool::new(QuickJs, config)?;
    pool.install("sales", "1.0.0", &Source::new("dist/logic.js", SALES))?;
    let batch = Batch::new(1)
        .with("quantity", Column::new(Values::Str(vec!["2.5".into()])))?
        .with("price", Column::new(Values::Str(vec!["4.25".into()])))?;
    let call = Call::new(
        "sales$order_line$compute$amount",
        batch,
        Expect::Columns(vec![ColumnSpec {
            name: "amount".into(),
            ty: ColumnType::Str,
            nullable: true,
        }]),
    );
    let before = pool.stats();
    let mut samples = Vec::new();
    for _ in 0..rounds {
        for tenant in 1..=tenants {
            let started = Instant::now();
            pool.call(ModuleKey::new(tenant, "sales"), call.clone())?;
            samples.push(started.elapsed());
        }
    }
    let after = pool.stats();
    let calls = samples.len();
    let builds = after.builds - before.builds;
    println!(
        "{tenants} tenants x {rounds} rounds on {} threads: {builds} builds for {calls} calls \
         ({:.2} per call), p50 {:.2?}, p90 {:.2?}, {} runtimes alive",
        config.threads,
        f64::from(u32::try_from(builds)?) / f64::from(u32::try_from(calls)?),
        percentile(&mut samples, 50),
        percentile(&mut samples, 90),
        pool.loaded()?,
    );
    println!("{after:?}");
    Ok(())
}
