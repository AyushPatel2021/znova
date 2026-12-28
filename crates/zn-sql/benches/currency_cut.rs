//! What a currency cut costs to render (docs/decisions.md 7.20 part 5, rule 20): one recompute of
//! a line's `price x rate` cut to the line's currency in each of the six rounding modes, and the
//! order's sum of its lines' money checked for their currencies and cut to the order's, rendered as
//! the statements a write sends. Rendering is all the framework adds: the decimals are read by the
//! statement itself, once per record (`zn_money_d` in the money fence, inlined by Postgres).
//!
//! `currency_cut <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations
//! and divides the difference by N, so start-up cancels out.

use std::hint::black_box;

use zn_sql::Ident;
use zn_sql::query::{
    Col, Cond, CurrencyTable, Expr, Mix, Money, Recompute, Rounding, Rows, Scale, Sum, TableRef,
    TenantId, Value,
};
use zn_sql::render::recompute;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn col(alias: &str, column: &str) -> Result<Col> {
    Ok(Col {
        alias: Ident::new(alias)?,
        column: Ident::new(column)?,
    })
}

fn table(name: &str, alias: &str) -> Result<TableRef> {
    Ok(TableRef {
        table: Ident::new(name)?,
        alias: Ident::new(alias)?,
    })
}

/// `value` with the currency `<alias>.currency`, read from `base_currency.decimals`.
fn money(alias: &str, value: Expr) -> Result<Expr> {
    Ok(Expr::Money(Box::new(Money {
        currency: col(alias, "currency")?,
        table: CurrencyTable {
            table: Ident::new("base_currency")?,
            decimals: Ident::new("decimals")?,
        },
        value,
    })))
}

fn cut(arg: Expr, mode: Rounding) -> Expr {
    Expr::Round {
        arg: Box::new(arg),
        scale: Scale::Currency,
        mode,
    }
}

fn by_id(alias: &str, ids: &[i64]) -> Result<Cond> {
    Ok(Cond::In {
        col: col(alias, "id")?,
        values: ids.iter().map(|i| Value::Int(*i)).collect(),
        negated: false,
    })
}

fn main() -> Result<()> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let product = Expr::Mul(
        Box::new(Expr::col(col("t0", "price")?)),
        Box::new(Expr::col(col("t0", "rate")?)),
    );
    let modes = [
        Rounding::HalfUp,
        Rounding::HalfEven,
        Rounding::Down,
        Rounding::Up,
        Rounding::Floor,
        Rounding::Ceiling,
    ];
    let lines = Recompute {
        tenant: TenantId(1),
        from: table("sales_line", "t0")?,
        set: modes
            .iter()
            .enumerate()
            .map(|(i, mode)| {
                Ok((
                    Ident::new(&format!("amount_{i}"))?,
                    money("t0", cut(product.clone(), *mode))?,
                ))
            })
            .collect::<Result<_>>()?,
        rows: by_id("t0", &[1, 2, 3])?,
    };
    let sum = Expr::Sum(Box::new(Sum {
        rows: Rows::Children {
            from: table("sales_line", "f1")?,
            inverse: Ident::new("order")?,
        },
        of: Expr::col(col("f1", "amount_0")?),
        mix: Some(Mix {
            term: Ident::new("currency")?,
            owner: Some(col("t0", "currency")?),
        }),
    }));
    let order = Recompute {
        tenant: TenantId(1),
        from: table("sales_order", "t0")?,
        set: vec![(
            Ident::new("total")?,
            money("t0", cut(sum, Rounding::HalfUp))?,
        )],
        rows: by_id("t0", &[1])?,
    };
    for _ in 0..n {
        black_box(recompute(black_box(&lines))?);
        black_box(recompute(black_box(&order))?);
    }
    Ok(())
}
