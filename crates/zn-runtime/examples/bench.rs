//! Logic engine benchmarks: `cargo run -p zn-runtime --release --example bench`.
//!
//! Cold start (compile, runtime from bytecode, first batch), warm no-op calls direct and through the
//! pool, the 10k-row batches of the conformance suite, and the authored sales example (model files and
//! their generated glue, decisions 4 "Module authoring"): a formula compute, a sum over lines, a check
//! per record and an action per record, each over 10k records. Every result is checked.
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
/// The sales example as zn-build bundles it: model files, the records runtime and the generated glue.
const SALES: &str = include_str!("../../../spec/examples/sales/dist/logic.js");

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
    pool.install("bench", "1.0.0", &source)?;
    pool.call(key.clone(), noop.clone())?;
    let pool_calls = 20_000_u32;
    let started = Instant::now();
    for _ in 0..pool_calls {
        pool.call(key.clone(), noop.clone())?;
    }
    let pool_each = started.elapsed() / pool_calls;

    // First calls of new tenants: each builds its own runtime from the one installed bytecode, and
    // none repeats the module's trial load.
    let tenants = 200_i64;
    let started = Instant::now();
    for tenant in 2..2 + tenants {
        pool.call(ModuleKey::new(tenant, "bench"), noop.clone())?;
    }
    let first_each = started.elapsed() / u32::try_from(tenants)?;
    let loads = pool.stats();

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
    println!(
        "  first call of a new tenant     {first_each:>10.2?}  ({} tenants: {} builds, {} trial)",
        tenants + 1,
        loads.builds,
        loads.trials
    );
    println!("  10k rows qty * price           {flat_time:>10.2?}");
    println!("  10k orders x 5 lines (offsets) {order_time:>10.2?}");
    authoring(engine, &limits)?;
    Ok(())
}

// ── The authored sales example (model files and generated glue) ──

fn text(values: impl IntoIterator<Item = String>) -> Column {
    Column::new(Values::Str(values.into_iter().collect()))
}

fn ids(n: u32) -> Column {
    Column::new(Values::I64((1..=i64::from(n)).collect()))
}

/// `{ now, today, tz, user, company, companies, args }` of a call by user 7 in company 3.
fn params() -> serde_json::Value {
    serde_json::json!({ "now": 0, "today": 0, "tz": "UTC", "user": "7", "company": "3", "companies": ["3"], "args": {} })
}

/// The generated batch functions over 10k records: per-record code run per batch, row classes from
/// the field shapes, exact decimals.
fn authoring(engine: QuickJs, limits: &Limits) -> Result<(), Box<dyn Error>> {
    let code = engine.compile(&Source::new("dist/logic.js", SALES))?;
    let build = time(50, || Ok(engine.instantiate(&code, limits)?))?;
    let mut logic = engine.instantiate(&code, limits)?;
    let n = usize::try_from(ROWS)?;
    let str_spec = |name: &str| ColumnSpec {
        name: name.to_owned(),
        ty: ColumnType::Str,
        nullable: true,
    };

    // A formula, `quantity * price` rounded to 2, on 10k lines.
    let lines = Batch::new(n)
        .with("quantity", text((0..ROWS).map(|i| format!("{}.5", i % 17))))?
        .with("price", text((0..ROWS).map(|i| format!("{}.25", i % 101))))?;
    let amount = Call::new(
        "sales$order_line$compute$amount",
        lines,
        Expect::Columns(vec![str_spec("amount")]),
    );
    let formula = time(20, || {
        let out = logic.call(&amount)?;
        expect_rows(&out, "amount", n, Some((0, "0.13")))
    })?;

    // A sum over the lines, cut to the order's currency: 10k orders of 5 lines.
    let total = Call::new(
        "sales$order$compute$total",
        orders_with_lines()?,
        Expect::Columns(vec![str_spec("total")]),
    );
    let sum = time(20, || {
        let out = logic.call(&total)?;
        expect_rows(&out, "total", n, Some((0, "10.50")))
    })?;

    // A check per record through a ref: total against the customer's credit limit; every other order
    // is above it.
    let customers = Batch::new(n)
        .with("id", ids(ROWS))?
        .with("credit_limit", text((0..ROWS).map(|_| "100.00".to_owned())))?;
    let checked = Batch::new(n)
        .with("id", ids(ROWS))?
        .with(
            "total",
            text((0..ROWS).map(|i| if i % 2 == 0 { "50.00" } else { "150.00" }.to_owned())),
        )?
        .with(
            "customer",
            Column::new(Values::Children(Children::new(
                (0..=ROWS).collect(),
                customers,
            )?)),
        )?;
    let within = Call::new(
        "sales$order$check$within_credit_limit",
        checked,
        Expect::Violations,
    )
    .params(params());
    let check_time = time(20, || {
        let Output::Violations(found) = logic.call(&within)? else {
            return Err("expected violations".into());
        };
        if found.len() == n / 2 {
            Ok(())
        } else {
            Err(format!("{} violations, not {}", found.len(), n / 2).into())
        }
    })?;

    // An action per record: confirm 10k quotations, one update each.
    let drafts = Batch::new(n)
        .with("id", ids(ROWS))?
        .with("state", text((0..ROWS).map(|_| "draft".to_owned())))?
        .with("number", text((0..ROWS).map(|i| format!("Q{i}"))))?;
    let confirm =
        Call::new("sales$order$action$confirm", drafts, Expect::WriteSet).params(params());
    let action = time(20, || {
        let Output::WriteSet(set) = logic.call(&confirm)? else {
            return Err("expected a write set".into());
        };
        if set.ops.len() == n {
            Ok(())
        } else {
            Err(format!("{} ops, not {n}", set.ops.len()).into())
        }
    })?;

    println!("Authored sales example (model files + generated glue, 10k records each)");
    println!(
        "  runtime from bytecode           {build:>10.2?}  ({} bytes)",
        code.len()
    );
    println!("  compute: formula q * p          {formula:>10.2?}");
    println!("  compute: sum over 5 lines       {sum:>10.2?}");
    println!("  check per record, through a ref {check_time:>10.2?}");
    println!("  action per record (10k updates) {action:>10.2?}");
    Ok(())
}

/// The string column `name` has `n` rows, and row `at` holds `value`.
fn expect_rows(
    output: &Output,
    name: &str,
    n: usize,
    at: Option<(usize, &str)>,
) -> Result<(), Box<dyn Error>> {
    let Output::Columns(batch) = output else {
        return Err("expected columns".into());
    };
    let Some(Values::Str(values)) = batch.column(name).map(Column::values) else {
        return Err(format!("no string column {name}").into());
    };
    if values.len() != n {
        return Err(format!("{name}: {} rows, not {n}", values.len()).into());
    }
    match at {
        Some((i, want)) if values.get(i).map(String::as_str) != Some(want) => {
            Err(format!("{name}[{i}] is {:?}, not {want}", values.get(i)).into())
        }
        _ => Ok(()),
    }
}

/// 10k orders of 5 lines, each with a currency of two decimals: what the order total reads.
fn orders_with_lines() -> Result<Batch, Box<dyn Error>> {
    let n = usize::try_from(ROWS)?;
    let total_lines = ROWS * LINES_PER_ORDER;
    let lines = Batch::new(usize::try_from(total_lines)?)
        .with("id", ids(total_lines))?
        .with(
            "amount",
            text((0..total_lines).map(|i| format!("{}.10", i % 9))),
        )?;
    let offsets: Vec<u32> = (0..=ROWS).map(|i| i * LINES_PER_ORDER).collect();
    let currencies = Batch::new(n)
        .with("id", ids(ROWS))?
        .with("decimals", Column::new(Values::I64(vec![2; n])))?;
    Ok(Batch::new(n)
        .with(
            "lines",
            Column::new(Values::Children(Children::new(offsets, lines)?)),
        )?
        .with(
            "currency",
            Column::new(Values::Children(Children::new(
                (0..=ROWS).collect(),
                currencies,
            )?)),
        )?)
}
