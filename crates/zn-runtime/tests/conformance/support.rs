//! Helpers shared by the conformance cases. Everything here goes through the engine-neutral API only.

use std::time::Duration;

use zn_runtime::{
    Batch, Call, Column, ColumnSpec, ColumnType, Expect, Limits, LogicCode, LogicEngine,
    LogicError, LogicInstance, Output, Source, Values,
};

/// A fixture by file name.
pub fn source(file: &str) -> Source {
    let text = match file {
        "actions.js" => include_str!("actions.js"),
        "advisories.js" => include_str!("advisories.js"),
        "batch.js" => include_str!("batch.js"),
        "children.js" => include_str!("children.js"),
        "constraints.js" => include_str!("constraints.js"),
        "contract.js" => include_str!("contract.js"),
        "errors.js" => include_str!("errors.js"),
        "frozen.js" => include_str!("frozen.js"),
        "globals.js" => include_str!("globals.js"),
        "hostile.js" => include_str!("hostile.js"),
        "internal.js" => include_str!("internal.js"),
        "limits.js" => include_str!("limits.js"),
        "nulls.js" => include_str!("nulls.js"),
        "setters.js" => include_str!("setters.js"),
        "typed.js" => include_str!("typed.js"),
        // The sales example as zn-build bundles it, with @znova/sdk/decimal inlined.
        "sales.js" => include_str!("../../../../spec/examples/sales/dist/logic.js"),
        other => panic!("no fixture {other}"),
    };
    Source::new(format!("logic/{file}"), text)
}

/// Generous limits: debug builds of the engine are slow.
pub fn limits() -> Limits {
    Limits {
        cpu: Duration::from_secs(20),
        load_cpu: Duration::from_secs(20),
        ..Limits::default()
    }
}

pub fn load<E: LogicEngine>(engine: &E, file: &str) -> E::Instance {
    engine
        .load(&source(file), &limits())
        .unwrap_or_else(|e| panic!("{file} must load: {e}"))
}

pub fn f64s(values: Vec<f64>) -> Column {
    Column::new(Values::F64(values))
}

pub fn spec(name: &str, ty: ColumnType, nullable: bool) -> ColumnSpec {
    ColumnSpec {
        name: name.to_owned(),
        ty,
        nullable,
    }
}

pub fn columns(specs: &[ColumnSpec]) -> Expect {
    Expect::Columns(specs.to_vec())
}

/// A two-column batch of `qty` and `price`.
pub fn qty_price(qty: Vec<f64>, price: Vec<f64>) -> Batch {
    Batch::new(qty.len())
        .with("qty", f64s(qty))
        .and_then(|b| b.with("price", f64s(price)))
        .expect("valid batch")
}

pub fn ok<I: LogicInstance>(instance: &mut I, call: &Call) -> Output {
    instance
        .call(call)
        .unwrap_or_else(|e| panic!("{} must succeed: {e}", call.function))
}

pub fn fails<I: LogicInstance>(instance: &mut I, call: &Call, code: LogicCode) -> LogicError {
    match instance.call(call) {
        Err(e) if e.code == code => e,
        other => panic!(
            "{} must fail with {}: {other:?}",
            call.function,
            code.name()
        ),
    }
}

pub fn column_of(output: &Output, name: &str) -> Column {
    match output {
        Output::Columns(batch) => batch
            .column(name)
            .cloned()
            .unwrap_or_else(|| panic!("no column {name}")),
        other => panic!("expected columns, got {other:?}"),
    }
}

/// 1-based line and column of the first occurrence of `needle` in a fixture.
pub fn position(file: &str, needle: &str) -> (u32, u32) {
    let text = source(file).text;
    for (i, line) in text.lines().enumerate() {
        if let Some(col) = line.find(needle) {
            let to_u32 = |n: usize| u32::try_from(n + 1).expect("small fixture");
            return (to_u32(i), to_u32(col));
        }
    }
    panic!("{needle:?} not in {file}");
}
