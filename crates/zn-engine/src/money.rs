//! The write check of money (docs/decisions.md 7.20 part 4): the one place every write path asks
//! which money columns its statement keeps fitting their currency's decimals ([`fits`]), and which
//! field a refusal's index names ([`fitted`]). zn-sql puts each [`Fit`] into the writing statement
//! (`zn_money_fit`), so the check costs no statement (rule 17).
//!
//! - An insert fits every money column it writes.
//! - An update fits every money column it writes and re-fits each money column it leaves out whose
//!   currency column it writes (a currency switch keeps every amount fitting, or refuses), except a
//!   computed one whose `depends` reach that currency ([`follows_currency`]: a cut formula, a `get`
//!   compute past `ZN-E473`): the same transaction recomputes it and writes it through the fit
//!   (O5), and re-fitting its stale value first would refuse a switch the recompute makes right. A
//!   computed one whose `depends` do not reach it (a formula without a cut, `sum(lines.amount)`)
//!   is not recomputed by the switch itself, so it is re-fitted like a stored one and nothing mixed
//!   is kept. Its stale value is the final one only when nothing else in the write recomputes it:
//!   the writer defers each such re-fit the same write may still recompute ([`fits_deferring`]),
//!   so the fit judges the value the settle leaves, never the one the switch found (#912).
//! - An update naming the currency model's declared decimals field is refused here, before the
//!   write statement (`ZN-H873`): decimals change through their own route, which re-cuts what they
//!   hold.
//! - A write of the currency model giving decimals outside 0 to 18 is refused ([`decimals_outside`],
//!   `ZN-H872`), so every currency a cut or a fit reads holds decimals in range.
//!
//! Allocates nothing for a model without money.

use zn_sql::Ident;
use zn_sql::query::{CurrencyTable, Fit};

use crate::manifest::FieldKind;
use crate::registry::{Field, Model, Registry};

/// What a write does to its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
    Insert,
    Update,
}

/// Why a write's money cannot be fitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// `ZN-H873`: an update names `field`, the decimals the currency model declares.
    Decimals { field: String },
    /// `ZN-F299`: a money field whose currency is not a column, or no model holding currencies;
    /// `zn check` refuses both first (`ZN-E473`).
    Internal(String),
}

impl Refusal {
    /// The stable code of the refusal.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Decimals { .. } => "ZN-H873",
            Self::Internal(_) => crate::check::code::INTERNAL,
        }
    }
}

/// The money columns of `model` a write of `written` (its columns) keeps fitting, each with its
/// currency column, the currency table and, as `at`, the field's index in [`Model::fields`] (the
/// pointer [`fitted`] reads back from a refusal).
///
/// # Errors
/// [`Refusal::Decimals`] for an update naming the currency model's decimals field;
/// [`Refusal::Internal`] past a clean `zn check` never.
pub fn fits(
    reg: &Registry,
    model: &Model,
    written: &[Ident],
    write: Write,
) -> Result<Vec<Fit>, Refusal> {
    fits_deferring(reg, model, written, write, |_| false).map(|(fits, _)| fits)
}

/// [`fits`], with the re-fits `defer` picks taken out of the statement: an update writing a
/// currency column re-fits each computed money field whose `depends` miss that currency as stored,
/// and asks `defer` first, for that field alone. Answers the fits of the statement, then the
/// deferred ones, which the caller checks once the write's recomputes are done, against the value
/// they leave (#912).
///
/// # Errors
/// As [`fits`].
pub fn fits_deferring(
    reg: &Registry,
    model: &Model,
    written: &[Ident],
    write: Write,
    defer: impl Fn(&Field) -> bool,
) -> Result<(Vec<Fit>, Vec<Fit>), Refusal> {
    if write == Write::Update
        && let Some(currency) = reg.currency()
        && currency.model == model.handle()
        && let Some(decimals) = model.field(&currency.decimals)
        && decimals.column().is_some_and(|c| written.contains(c))
    {
        return Err(Refusal::Decimals {
            field: decimals.name.clone(),
        });
    }
    let mut out = Vec::new();
    let mut deferred = Vec::new();
    let mut table: Option<CurrencyTable> = None;
    for (i, field) in model.fields().iter().enumerate() {
        let FieldKind::Money { currency } = &field.kind else {
            continue;
        };
        let Some(column) = field.column() else {
            continue;
        };
        let Some(currency_column) = model.field(currency).and_then(Field::column) else {
            return Err(Refusal::Internal(format!(
                "the currency {currency:?} of {:?} is not a column",
                field.name
            )));
        };
        let refitted = !written.contains(column)
            && write == Write::Update
            && written.contains(currency_column);
        let fitted = written.contains(column)
            || (refitted
                && !field
                    .compute
                    .as_ref()
                    .is_some_and(|c| follows_currency(&c.depends, currency)));
        if !fitted {
            continue;
        }
        let later = refitted && field.compute.is_some() && defer(field);
        let at = u16::try_from(i)
            .map_err(|_| Refusal::Internal(format!("{:?} has too many fields", model.id)))?;
        if table.is_none() {
            table = Some(reg.currency_table().ok_or_else(|| {
                Refusal::Internal("money without a model holding currencies".to_owned())
            })?);
        }
        let Some(table) = table.clone() else {
            continue;
        };
        let fit = Fit {
            column: column.clone(),
            currency: currency_column.clone(),
            table,
            at,
        };
        if later {
            deferred.push(fit);
        } else {
            out.push(fit);
        }
    }
    Ok((out, deferred))
}

/// The field a fit's `at` names (a refused write's pointer), when it is one.
#[must_use]
pub fn fitted(model: &Model, at: u16) -> Option<&Field> {
    model.fields().get(usize::from(at))
}

/// The currency model's decimals field when a write of `model` gives it a value outside 0 to
/// `zn_sql::money::MAX_DECIMALS` among `columns` (`row` in the same order): `ZN-H872`, refused
/// before the write statement. `None` for any other model, column or value (a null is the required
/// check's).
#[must_use]
pub fn decimals_outside<'m>(
    reg: &Registry,
    model: &'m Model,
    columns: &[Ident],
    row: &[Option<zn_sql::query::Value>],
) -> Option<&'m Field> {
    let currency = reg.currency().filter(|c| c.model == model.handle())?;
    let field = model.field(&currency.decimals)?;
    let column = field.column()?;
    let i = columns.iter().position(|c| c == column)?;
    match row.get(i) {
        Some(Some(zn_sql::query::Value::Int(d)))
            if !(0..=i64::from(zn_sql::money::MAX_DECIMALS)).contains(d) =>
        {
            Some(field)
        }
        _ => None,
    }
}

/// Whether a compute's `depends` reach the money's `currency` field: the field itself or a path
/// through it, so a write of the currency recomputes the value in the same transaction.
#[must_use]
pub fn follows_currency(depends: &[String], currency: &str) -> bool {
    depends.iter().any(|d| {
        d == currency
            || d.strip_prefix(currency)
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

#[cfg(test)]
mod tests;
