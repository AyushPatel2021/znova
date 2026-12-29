//! Money values checked in Rust (docs/decisions.md 7.20 part 4): where no writing statement can put
//! `zn_money_fit` around a value (an action's money argument, O9), [`fit`] gives the same answer,
//! the shared `fit` vectors prove it. Every value a statement writes is fitted in SQL instead
//! (`zn_engine::money::fits` for an insert, `zn_engine::money::fits_deferring` for an update).

use crate::decimal::{Dec, Rounding};
use crate::formula::MAX_CURRENCY_DECIMALS;

/// Why a value does not fit its currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unfit {
    /// A non-zero digit past the decimals (`ZN-H870`, as SQL's `ZN-S361`).
    Digits,
    /// The decimals are not a whole number from 0 to [`MAX_CURRENCY_DECIMALS`] (`ZN-S363`).
    Decimals,
}

/// `value` stored at exactly `decimals` decimals: padded (`1.5` at 3 is `1.500`), trailing zeros
/// past them dropped (`1.500` at 2 is `1.50`), refused for a non-zero digit past them. Never rounds.
///
/// # Errors
/// [`Unfit::Decimals`] for decimals outside 0 to 18, [`Unfit::Digits`] for a digit past them.
pub fn fit(value: &Dec, decimals: i64) -> Result<Dec, Unfit> {
    let d = u16::try_from(decimals)
        .ok()
        .filter(|d| *d <= MAX_CURRENCY_DECIMALS)
        .ok_or(Unfit::Decimals)?;
    let cut = value.round(d, Rounding::Down).map_err(|_| Unfit::Digits)?;
    if cut.compare(value) == std::cmp::Ordering::Equal {
        Ok(cut)
    } else {
        Err(Unfit::Digits)
    }
}

#[cfg(test)]
mod tests;
