//! The write check of money (docs/decisions.md 7.20 part 4): the one place every write path asks
//! which money columns its statement keeps fitting their currency's decimals ([`fits`]), and which
//! field a refusal's index names ([`fitted`]). zn-sql puts each [`Fit`] into the writing statement
//! (`zn_money_fit`), so the check costs no statement (rule 17).
//!
//! - An insert fits every money column it writes.
//! - An update fits every money column it writes and re-fits each money column it leaves out whose
//!   currency column it writes (a currency switch keeps every amount fitting, or refuses), except a
//!   computed one: the same transaction recomputes it and writes it through the fit (O5), and
//!   re-fitting its stale value first would refuse a switch the recompute makes right.
//! - An update naming the currency model's declared decimals field is refused here, before any
//!   statement (`ZN-H873`): decimals change through their own route, which re-cuts what they hold.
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
        let fitted = written.contains(column)
            || (write == Write::Update
                && field.compute.is_none()
                && written.contains(currency_column));
        if !fitted {
            continue;
        }
        let at = u16::try_from(i)
            .map_err(|_| Refusal::Internal(format!("{:?} has too many fields", model.id)))?;
        if table.is_none() {
            table = Some(currency_table(reg)?);
        }
        let Some(table) = table.clone() else {
            continue;
        };
        out.push(Fit {
            column: column.clone(),
            currency: currency_column.clone(),
            table,
            at,
        });
    }
    Ok(out)
}

/// The field a fit's `at` names (a refused write's pointer), when it is one.
#[must_use]
pub fn fitted(model: &Model, at: u16) -> Option<&Field> {
    model.fields().get(usize::from(at))
}

/// The currency model's table and the column of its decimals.
fn currency_table(reg: &Registry) -> Result<CurrencyTable, Refusal> {
    reg.currency()
        .and_then(|c| {
            let model = reg.get(c.model)?;
            let decimals = model.field(&c.decimals).and_then(Field::column)?.clone();
            Some(CurrencyTable {
                table: model.table.clone(),
                decimals,
            })
        })
        .ok_or_else(|| Refusal::Internal("money without a model holding currencies".to_owned()))
}

/// The currency model's decimals field when a write of `model` gives it a value outside 0 to
/// `zn_sql::money::MAX_DECIMALS` among `columns` (`row` in the same order): `ZN-H872`, refused
/// before any statement. `None` for any other model, column or value (a null is the required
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

#[cfg(test)]
mod tests;
