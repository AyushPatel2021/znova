//! A cut to the currency in the Rust evaluator (docs/decisions.md 7.20 parts 5 and 14): one record's
//! `price x rate` cut to its currency's decimals, the decimals read and checked once before the
//! operands. The records take the six rounding modes at 2 and 3 decimals in turn.
//!
//! `currency_cut <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations
//! and divides the difference by N, so start-up cancels out.

use std::hint::black_box;

use serde_json::json;
use zn_engine::manifest::Formula;
use zn_logic::decimal::Dec;
use zn_logic::formula::{Money, MoneyTarget, RowSource, eval_money};

/// One order: its price, rate and currency decimals.
struct Order {
    price: Dec,
    rate: Dec,
    decimals: Dec,
}

impl RowSource for Order {
    fn value(&self, path: &str) -> Option<Dec> {
        match path {
            "price" => Some(self.price.clone()),
            "rate" => Some(self.rate.clone()),
            "currency.decimals" => Some(self.decimals.clone()),
            _ => None,
        }
    }

    fn rows(&self, _path: &str) -> &[Self] {
        &[]
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let mut formulas = Vec::new();
    for mode in ["half_up", "half_even", "down", "up", "floor", "ceiling"] {
        let f: Formula = serde_json::from_value(json!({
            "op": "mul", "args": [{"field": "price"}, {"field": "rate"}],
            "scale": "currency", "mode": mode
        }))?;
        formulas.push(f);
    }
    let orders = [
        Order {
            price: "12.34".parse()?,
            rate: "0.1250".parse()?,
            decimals: "2".parse()?,
        },
        Order {
            price: "-987.65".parse()?,
            rate: "1.0375".parse()?,
            decimals: "3".parse()?,
        },
    ];
    let money = Money {
        decimals: "currency.decimals",
        currency: None,
        terms: &[],
        money: &[],
        into: MoneyTarget::Money,
    };
    let mut cases = formulas
        .iter()
        .flat_map(|f| orders.iter().map(move |o| (f, o)))
        .cycle();
    for _ in 0..n {
        let Some((f, order)) = cases.next() else {
            break;
        };
        black_box(eval_money(black_box(f), black_box(order), &money)?);
    }
    Ok(())
}
