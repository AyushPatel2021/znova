//! The write check of money (docs/decisions.md 7.20 part 4): the one place every write path asks
//! which money columns its statement keeps fitting their currency's decimals ([`fits`]), and which
//! field a refusal's index names ([`fitted`]). zn-sql puts each [`Fit`] into the writing statement
//! (`zn_money_fit`), so the check costs no statement (rule 17).
//!
//! - An insert fits every money column it writes.
//! - An update fits every money column it writes and re-fits each money column it leaves out whose
//!   currency column it writes (a currency switch keeps every amount fitting, or refuses). A stored
//!   one is re-fitted in the statement. A computed one's re-fit leaves the statement whenever the
//!   write may still recompute it ([`fits_deferring`]), and always when its `depends` reach that
//!   currency ([`follows_currency`]: a cut formula, a `get` compute past `ZN-E473`), since the switch
//!   itself sets its recompute off: the writer judges it after the recomputes, against the value
//!   they leave (#912, #937). A recompute that changes the value writes it through the fit (O5); one
//!   that leaves it unchanged writes nothing, so the deferred re-fit is what keeps it fitting.
//!   Re-fitting the stale value first would refuse a switch the recompute makes right; skipping it
//!   would keep `10.50` under a currency of 0 digits. [`fits`] is for inserts only, so no update
//!   path can drop the deferred list.
//! - An update naming the currency model's declared decimals field is refused here, before the
//!   write statement (`ZN-H873`): decimals change through their own route, which re-cuts what they
//!   hold.
//! - A write of the currency model giving decimals outside 0 to 18 is refused ([`decimals_outside`],
//!   `ZN-H872`), so every currency a cut or a fit reads holds decimals in range.
//!
//! Allocates nothing for a model without money.

use zn_sql::Ident;
use zn_sql::query::{CurrencyTable, Fit};

use crate::compile::money_read;
use crate::manifest::{FieldKind, Formula};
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

/// The money columns of `model` an insert of `written` (its columns) fits, each with its currency
/// column, the currency table and, as `at`, the field's index in [`Model::fields`] (the pointer
/// [`fitted`] reads back from a refusal). An update asks [`fits_deferring`], which also answers the
/// re-fits that wait for the recomputes.
///
/// # Errors
/// [`Refusal::Internal`] past a clean `zn check` never.
pub fn fits(reg: &Registry, model: &Model, written: &[Ident]) -> Result<Vec<Fit>, Refusal> {
    fits_deferring(reg, model, written, Write::Insert, |_| false).map(|(fits, _)| fits)
}

/// The fits of a write, with the computed re-fits that wait for the recomputes taken out of the
/// statement: an update writing a currency column defers each computed money field it leaves out
/// whose `depends` reach that currency, and asks `defer` for each other computed one, for that
/// field alone. Answers the fits of the statement, then the deferred ones, which the caller checks
/// once the write's recomputes are done, against the value they leave (#912, #937).
///
/// # Errors
/// [`Refusal::Decimals`] for an update naming the currency model's decimals field;
/// [`Refusal::Internal`] past a clean `zn check` never.
pub fn fits_deferring(
    reg: &Registry,
    model: &Model,
    written: &[Ident],
    write: Write,
    defer: impl Fn(&Field) -> bool,
) -> Result<(Vec<Fit>, Vec<Fit>), Refusal> {
    split(reg, model, written, write, |field, currency| {
        field
            .compute
            .as_ref()
            .is_some_and(|c| follows_currency(&c.depends, currency) || defer(field))
    })
}

/// [`fits_deferring`], `later` answering for each re-fitted field, plain ones included, with the
/// name of its currency field, whether its re-fit leaves the statement.
fn split(
    reg: &Registry,
    model: &Model,
    written: &[Ident],
    write: Write,
    later: impl Fn(&Field, &str) -> bool,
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
        if !written.contains(column) && !refitted {
            continue;
        }
        let later = refitted && later(field, currency);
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

/// The fits of an update that is not the last to touch its rows (a settle in the middle of a write
/// set, docs/decisions.md 2.3 "Writes in runs"): every money column it leaves out whose currency it
/// writes is deferred, plain or computed, since a later op may still write or recompute any of them
/// into a value that fits. The caller judges them all once the write is done, against what is
/// stored then. The columns it writes are fitted in the statement, as [`fits_deferring`] does.
///
/// # Errors
/// As [`fits_deferring`].
pub fn fits_deferring_every(
    reg: &Registry,
    model: &Model,
    written: &[Ident],
) -> Result<(Vec<Fit>, Vec<Fit>), Refusal> {
    split(reg, model, written, Write::Update, |_, _| true)
}

// ── What the run-time mix check compares (docs/decisions.md 7.20 part 5) | #996 ──

/// The currencies the mix check of a stored formula compares: for each relation whose rows' money a
/// `sum` reads, their currency; into money each is compared with the record's own, into a decimal
/// the rows of one relation with each other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Compared<'a> {
    /// The target's currency reference; `None` for a decimal target.
    pub own: Option<&'a str>,
    /// Each relation's path and the currency reference on its rows (`("lines", "currency")`), in
    /// the order the sums are read; empty when nothing is compared.
    pub rows: Vec<(&'a str, &'a str)>,
}

/// What the mix check of `formula`, stored in `field` of `model`, compares. Each relation gives its
/// first currency field only (`ZN-E472` refuses a second). Allocates nothing for a formula without
/// a sum of money.
#[must_use]
pub fn compared<'a>(
    reg: &'a Registry,
    model: &'a Model,
    field: &'a Field,
    formula: &'a Formula,
) -> Compared<'a> {
    let own = match &field.kind {
        FieldKind::Money { currency } => Some(currency.as_str()),
        FieldKind::Decimal { .. } => None,
        _ => return Compared::default(),
    };
    let mut rows = Vec::new();
    rows_compared(reg, model, formula, &mut rows);
    Compared { own, rows }
}

/// The rows' part of [`compared`].
fn rows_compared<'a>(
    reg: &'a Registry,
    model: &'a Model,
    f: &'a Formula,
    rows: &mut Vec<(&'a str, &'a str)>,
) {
    match f {
        Formula::Field(_) | Formula::Value(_) => {}
        Formula::Op(o) => {
            for arg in &o.args {
                rows_compared(reg, model, arg, rows);
            }
        }
        Formula::Sum(s) => {
            if rows.iter().any(|(path, _)| *path == s.path) {
                return;
            }
            let currency = resolve(reg, model, &s.path)
                .and_then(|relation| reg.get(relation.target?))
                .and_then(|target| money_read(target, &s.of));
            if let Some(currency) = currency {
                rows.push((&s.path, currency));
            }
        }
    }
}

/// The field a dotted path ends at, through `ref`, `ref_many` and `children` fields.
pub(crate) fn resolve<'a>(reg: &'a Registry, model: &'a Model, path: &str) -> Option<&'a Field> {
    let mut at = model;
    let mut segments = path.split('.').peekable();
    while let Some(name) = segments.next() {
        let field = at.field(name)?;
        if segments.peek().is_none() {
            return Some(field);
        }
        at = field.target.and_then(|t| reg.get(t))?;
    }
    None
}

#[cfg(test)]
mod tests;
