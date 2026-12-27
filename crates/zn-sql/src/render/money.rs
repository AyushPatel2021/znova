//! The write check of money ([`Fit`], docs/decisions.md 7.20 part 4) in an insert or an update:
//! every money value the statement writes goes through `zn_money_fit(<value>, <decimals>, <at>)`,
//! `<decimals>` the one expression of [`crate::money::decimals`] over the currency the row holds
//! after the write. An update that writes a currency column re-fits, in the same `SET` list, every
//! money column naming it that the update leaves out (`"amount" = zn_money_fit("a"."amount", ..)`),
//! so the invariant holds after every write: a value that does not fit the new currency refuses
//! the write (`ZNM01`) until it changes too.

use super::writer::Writer;
use crate::error::RenderError;
use crate::ident::Ident;
use crate::query::Fit;

/// What a column reads in the statement: the new value (`"zn$rows"."<c>"`), NULL (the column is
/// NULL in every row), or the stored value of the target row (an update's column it leaves out).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cell {
    Rows,
    Null,
    Stored,
}

/// Fails unless each fit names a column once, never its own currency nor a system column, and,
/// for an insert (`written` given), a column the insert writes (in `columns` or `computed`).
pub(crate) fn check_fits(fits: &[Fit], written: Option<&[&Ident]>) -> Result<(), RenderError> {
    let columns: Vec<Ident> = fits.iter().map(|f| f.column.clone()).collect();
    super::check_columns(&columns)?;
    for f in fits {
        let misuse = |why| RenderError::ComputedMisuse {
            column: f.column.as_str().to_owned(),
            why,
        };
        if f.currency == f.column {
            return Err(misuse("is fitted to itself as its currency"));
        }
        if matches!(f.currency.as_str(), "tenant_id" | "id") {
            return Err(misuse("is fitted to a system column as its currency"));
        }
        if let Some(written) = written
            && !written.contains(&&f.column)
        {
            return Err(misuse("is fitted but the insert does not write it"));
        }
    }
    Ok(())
}

/// The fit of `column`, if any.
pub(crate) fn fit_of<'a>(fits: &'a [Fit], column: &Ident) -> Option<&'a Fit> {
    fits.iter().find(|f| f.column == *column)
}

/// `zn_money_fit(<value>::numeric, <decimals of the row's currency>, <at>)`. `currency` says what
/// the currency column reads; `target` is the alias of a stored target row (an update's), whose
/// stored columns are read through it and whose tenant the currency row must share.
pub(crate) fn fit(
    w: &mut Writer,
    f: &Fit,
    value: impl FnOnce(&mut Writer) -> Result<(), RenderError>,
    currency: Cell,
    target: Option<&Ident>,
    rows: &str,
) -> Result<(), RenderError> {
    w.push(crate::money::FIT_FUNCTION);
    w.push("(");
    value(w)?;
    w.push("::numeric, ");
    let tenant = target.map(|t| format!("\"{}\"", t.as_str()));
    crate::money::decimals(w, &f.table, tenant.as_deref(), |w| {
        match currency {
            Cell::Rows => {
                w.push(rows);
                w.push(".");
                w.ident(&f.currency);
            }
            Cell::Null => w.push("NULL::int8"),
            Cell::Stored => {
                let Some(t) = target else {
                    return Err(RenderError::ComputedMisuse {
                        column: f.column.as_str().to_owned(),
                        why: "is fitted to a currency the insert does not write",
                    });
                };
                w.ident(t);
                w.push(".");
                w.ident(&f.currency);
            }
        }
        Ok(())
    })?;
    w.push(", ");
    w.push(&f.at.to_string());
    w.push(")");
    Ok(())
}
