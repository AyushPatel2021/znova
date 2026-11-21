//! Logic engine benchmarks: `cargo run -p zn-runtime --release --example bench`.
//!
//! Cold start (compile, runtime from bytecode, first batch), warm no-op calls direct and through the
//! pool, and the 10k-row batches of the conformance suite, every result checked against Rust.
#![allow(clippy::print_stdout, reason = "a benchmark reports on stdout")]

use std::error::Error;
use std::time::{Duration, Instant};

use zn_runtime::{
    Batch, Call, Children, Column, ColumnSpec, ColumnType, Expect, Limits, LogicEngine,
    LogicInstance, ModuleKey, Output, Pool, PoolConfig, QuickJs, Source, Values,
};

const ROWS: u32 = 10_000;
const LINES_PER_ORDER: u32 = 5;

const SOURCE: &str = include_str!("../tests/conformance/batch.js");
const ORDERS: &str = include_str!("../tests/conformance/children.js");

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples.get(samples.len() / 2).copied().unwrap_or_default()
}

fn time<T>(
    runs: usize,
    mut f: impl FnMut() -> Result<T, Box<dyn Error>>,
) -> Result<Duration, Box<dyn Error>> {
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let started = Instant::now();
        f()?;
        samples.push(started.elapsed());
    }
    Ok(median(samples))
}

fn flat_batch() -> Result<(Batch, Vec<f64>), Box<dyn Error>> {
    let qty: Vec<f64> = (0..ROWS).map(|i| f64::from(i % 17) + 0.5).collect();
    let price: Vec<f64> = (0..ROWS).map(|i| f64::from(i % 101) * 1.25).collect();
    let expected = qty.iter().zip(&price).map(|(q, p)| q * p).collect();
    let batch = Batch::new(qty.len())
        .with("qty", Column::new(Values::F64(qty)))?
        .with("price", Column::new(Values::F64(price)))?;
    Ok((batch, expected))
}

fn order_batch() -> Result<(Batch, Vec<f64>), Box<dyn Error>> {
    let lines = ROWS * LINES_PER_ORDER;
    let qty: Vec<f64> = (0..lines).map(|i| f64::from(i % 7) + 1.0).collect();
    let price: Vec<f64> = (0..lines).map(|i| f64::from(i % 13) * 0.75).collect();
    let per = usize::try_from(LINES_PER_ORDER)?;
    let expected = qty
        .chunks(per)
        .zip(price.chunks(per))
        .map(|(q, p)| q.iter().zip(p).map(|(a, b)| a * b).sum())
        .collect();
    let offsets: Vec<u32> = (0..=ROWS).map(|i| i * LINES_PER_ORDER).collect();
    let line_batch = Batch::new(qty.len())
        .with("qty", Column::new(Values::F64(qty)))?
        .with("price", Column::new(Values::F64(price)))?;
    let children = Children::new(offsets, line_batch)?;
    let batch = Batch::new(usize::try_from(ROWS)?)
        .with("lines", Column::new(Values::Children(children)))?;
    Ok((batch, expected))
}

fn check(output: &Output, name: &str, expected: &[f64]) -> Result<(), Box<dyn Error>> {
    let Output::Columns(batch) = output else {
        return Err("expected columns".into());
    };
    let Some(Values::F64(values)) = batch.column(name).map(Column::values) else {
        return Err(format!("no f64 column {name}").into());
    };
    let wrong = values
        .iter()
        .zip(expected)
        .filter(|(a, b)| (*a - *b).abs() > 1e-6)
        .count();
    if wrong == 0 && values.len() == expected.len() {
        Ok(())
    } else {
        Err(format!("{wrong} wrong values in {name}").into())
    }
}

fn spec(name: &str, ty: ColumnType) -> ColumnSpec {
    ColumnSpec {
        name: name.to_owned(),
        ty,
        nullable: false,
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let engine = QuickJs;
    let limits = Limits {
        cpu: Duration::from_secs(10),
        ..Limits::default()
    };
    let source = Source::new("logic/batch.ts", SOURCE);
    let (flat, flat_expected) = flat_batch()?;
    let amount = Call::new(
        "amount",
        flat.clone(),
        Expect::Columns(vec![spec("amount", ColumnType::F64)]),
    );

    let compile = time(50, || Ok(engine.compile(&source)?))?;
    let code = engine.compile(&source)?;
    let instantiate = time(50, || Ok(engine.instantiate(&code, &limits)?))?;
    let cold = time(20, || {
        let mut logic = engine.instantiate(&code, &limits)?;
        check(&logic.call(&amount)?, "amount", &flat_expected)
    })?;
    let fresh = engine.instantiate(&code, &limits)?;
    let idle_memory = fresh.memory_used();

    let mut logic = engine.instantiate(&code, &limits)?;
    let noop = Call::new("noop", Batch::new(0), Expect::Json);
    let calls = 100_000_u32;
    let started = Instant::now();
    for _ in 0..calls {
        logic.call(&noop)?;
    }
    let noop_each = started.elapsed() / calls;

    let flat_time = time(20, || {
        check(&logic.call(&amount)?, "amount", &flat_expected)
    })?;

    let (orders, order_expected) = order_batch()?;
    let order_code = engine.compile(&Source::new("logic/children.ts", ORDERS))?;
    let mut order_logic = engine.instantiate(&order_code, &limits)?;
    let totals = Call::new(
        "total",
        orders,
        Expect::Columns(vec![
            spec("total", ColumnType::F64),
            spec("line_count", ColumnType::I32),
        ]),
    );
    let order_time = time(20, || {
        check(&order_logic.call(&totals)?, "total", &order_expected)
    })?;

    let pool = Pool::new(
        engine,
        PoolConfig {
            threads: 1,
            limits,
            ..PoolConfig::default()
        },
    )?;
    let key = ModuleKey::new(1, "bench");
    pool.install(key.clone(), "1.0.0", &source)?;
    pool.call(key.clone(), noop.clone())?;
    let pool_calls = 20_000_u32;
    let started = Instant::now();
    for _ in 0..pool_calls {
        pool.call(key.clone(), noop.clone())?;
    }
    let pool_each = started.elapsed() / pool_calls;

    println!("QuickJS-ng via zn-runtime (medians; release build)");
    println!(
        "  compile source to bytecode     {compile:>10.2?}  ({} bytes)",
        code.len()
    );
    println!("  runtime from bytecode (cold)   {instantiate:>10.2?}");
    println!("  cold + first 10k-row batch     {cold:>10.2?}");
    println!(
        "  memory of an idle runtime      {:>7} KiB",
        idle_memory / 1024
    );
    println!("  no-op call, direct             {noop_each:>10.2?}");
    println!("  no-op call, through the pool   {pool_each:>10.2?}");
    println!("  10k rows qty * price           {flat_time:>10.2?}");
    println!("  10k orders x 5 lines (offsets) {order_time:>10.2?}");
    Ok(())
}
