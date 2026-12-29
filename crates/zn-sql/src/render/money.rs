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

// ── Stored values from before the fit check (docs/decisions.md 7.20) ──

/// The page's alias of the read rows, and of the target of its write.
const PAGE: &str = "\"zn$p\"";
const READ: &str = "\"zn$r\"";
const TARGET: &str = "\"zn$a\"";

/// The one statement of a [`RecutPage`]: reads the page in id order without a lock, with each money
/// value and its currency's decimals ([`crate::money::decimals`]); re-cuts in the same statement the
/// values whose digits past the decimals are all zeros, setting only the money columns; and answers
/// one row: the last id read, the rows read, the rows re-cut and, per fit, the values kept that do
/// not fit (`NaN`, an infinity, a non-zero digit past the decimals, no currency or decimals out of
/// range). `$1` the tenant, `$2` the id after which the page starts, `$3` its rows.
///
/// Only the rows the read finds to re-cut are locked, by the `UPDATE`, which re-tests each on the
/// target row and cuts the target's own value with its own currency's decimals (#939): a row held
/// by another transaction that needs no re-cut is never waited for, and a candidate row changed
/// meanwhile is judged again on its new version once the holder commits (READ COMMITTED re-checks
/// an `UPDATE`'s conditions on the latest row), so a concurrent write is never overwritten with a
/// cut of the value read. The counts of values kept come from the read (a log only).
///
/// # Errors
/// `ZN-S302` with no fit or no rows, `ZN-S301` above [`super::MAX_LIMIT`] rows, and the fits'
/// own refusals ([`check_fits`]).
pub fn recut_page(q: &crate::query::RecutPage) -> Result<crate::query::Statement, RenderError> {
    if q.fits.is_empty() {
        return Err(RenderError::Empty("recut page fits"));
    }
    if q.rows == 0 {
        return Err(RenderError::Empty("recut page rows"));
    }
    if q.rows > super::MAX_LIMIT {
        return Err(RenderError::LimitTooHigh {
            limit: q.rows,
            max: super::MAX_LIMIT,
        });
    }
    check_fits(&q.fits, None)?;
    let mut w = Writer::new(q.tenant.0);
    w.push("WITH ");
    w.push(PAGE);
    w.push(" AS MATERIALIZED (SELECT ");
    w.push(READ);
    w.push(".\"id\"");
    for (i, f) in q.fits.iter().enumerate() {
        w.push(", ");
        w.push(READ);
        w.push(".");
        w.ident(&f.column);
        w.push(&format!(" AS \"v{i}\", "));
        crate::money::decimals(&mut w, &f.table, Some(READ), |w| {
            w.push(READ);
            w.push(".");
            w.ident(&f.currency);
            Ok(())
        })?;
        w.push(&format!(" AS \"d{i}\""));
    }
    w.push(" FROM ");
    w.ident(&q.table);
    w.push(" AS ");
    w.push(READ);
    w.push(" WHERE ");
    w.push(READ);
    w.push(".\"tenant_id\" = ");
    w.push(super::TENANT);
    w.push(" AND ");
    w.push(READ);
    w.push(".\"id\" > ");
    w.bound(crate::query::Value::Int(q.after), "int8", "");
    w.push(" ORDER BY ");
    w.push(READ);
    w.push(".\"id\" LIMIT ");
    w.bound(crate::query::Value::Int(i64::from(q.rows)), "int8", "");
    w.push("), \"zn$u\" AS (UPDATE ");
    w.ident(&q.table);
    w.push(" AS ");
    w.push(TARGET);
    w.push(" SET ");
    for (i, f) in q.fits.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        w.ident(&f.column);
        w.push(" = coalesce(");
        target_cut(&mut w, f)?;
        w.push(", ");
        w.push(TARGET);
        w.push(".");
        w.ident(&f.column);
        w.push(")");
    }
    w.push(" FROM ");
    w.push(PAGE);
    w.push(" WHERE ");
    w.push(TARGET);
    w.push(".\"tenant_id\" = ");
    w.push(super::TENANT);
    w.push(" AND ");
    w.push(TARGET);
    w.push(".\"id\" = ");
    w.push(PAGE);
    w.push(".\"id\" AND (");
    let any: Vec<String> = (0..q.fits.len()).map(recut).collect();
    w.push(&any.join(" OR "));
    // Re-tested on the target row as it is now: the conjunct above filters the read before the
    // join, so this one runs for the candidates alone.
    w.push(") AND (");
    for (i, f) in q.fits.iter().enumerate() {
        if i > 0 {
            w.push(" OR ");
        }
        target_cut(&mut w, f)?;
        w.push(" IS NOT NULL");
    }
    w.push(") RETURNING 1) SELECT (SELECT max(\"id\") FROM ");
    w.push(PAGE);
    w.push("), (SELECT count(*) FROM ");
    w.push(PAGE);
    w.push("), (SELECT count(*) FROM \"zn$u\")");
    for i in 0..q.fits.len() {
        w.push(&format!(
            ", (SELECT count(*) FROM {PAGE} WHERE {PAGE}.\"v{i}\" IS NOT NULL AND NOT {})",
            fits(i)
        ));
    }
    w.finish()
}

/// Whether the `i`th value is re-cut: its decimals in range and its digits past them all zeros,
/// with some past them.
fn recut(i: usize) -> String {
    let max = crate::money::MAX_DECIMALS;
    format!(
        "CASE WHEN {PAGE}.\"d{i}\" BETWEEN 0 AND {max} AND scale({PAGE}.\"v{i}\") > {PAGE}.\"d{i}\" \
         THEN round({PAGE}.\"v{i}\", {PAGE}.\"d{i}\"::int4) = {PAGE}.\"v{i}\" ELSE false END"
    )
}

/// Writes the target row's value of `f` cut to its own currency's decimals when it is re-cut (as
/// [`recut`] judges, over the target row and [`crate::money::decimals`] of its currency column),
/// else null: a scalar subquery over the decimals, written once. The `CASE` nesting keeps `round`
/// from ever seeing decimals out of range.
fn target_cut(w: &mut Writer, f: &crate::query::Fit) -> Result<(), RenderError> {
    let max = crate::money::MAX_DECIMALS;
    let k = format!("\"zn$k{}\"", w.fence());
    let value = |w: &mut Writer| {
        w.push(TARGET);
        w.push(".");
        w.ident(&f.column);
    };
    w.push(&format!(
        "(SELECT CASE WHEN {k}.\"d\" BETWEEN 0 AND {max} AND scale("
    ));
    value(w);
    w.push(&format!(") > {k}.\"d\" THEN CASE WHEN round("));
    value(w);
    w.push(&format!(", {k}.\"d\"::int4) = "));
    value(w);
    w.push(" THEN round(");
    value(w);
    w.push(&format!(", {k}.\"d\"::int4) END END FROM (SELECT "));
    crate::money::decimals(w, &f.table, Some(TARGET), |w| {
        w.push(TARGET);
        w.push(".");
        w.ident(&f.currency);
        Ok(())
    })?;
    w.push(&format!(" AS \"d\") AS {k})"));
    Ok(())
}

/// Whether the `i`th value fits its decimals as it is or once re-cut (`NaN` and the infinities,
/// whose `scale` is null, never do).
fn fits(i: usize) -> String {
    let max = crate::money::MAX_DECIMALS;
    format!(
        "CASE WHEN {PAGE}.\"d{i}\" BETWEEN 0 AND {max} AND scale({PAGE}.\"v{i}\") IS NOT NULL \
         THEN round({PAGE}.\"v{i}\", {PAGE}.\"d{i}\"::int4) = {PAGE}.\"v{i}\" ELSE false END"
    )
}

impl crate::db::Tx {
    /// Runs a [`crate::query::RecutPage`] ([`recut_page`]) in this transaction: one statement.
    ///
    /// # Errors
    /// As [`crate::db::Tx::select`] (a row lock past the lock timeout is `55P03`); `ZN-S322` when
    /// the answer is not one row of integers.
    pub async fn recut(
        &self,
        q: &crate::query::RecutPage,
    ) -> Result<crate::query::Recut, crate::error::DbError> {
        let rows = self.rows(q.tenant, recut_page(q)).await?;
        recut_answer(&rows, q.fits.len())
    }
}

/// The [`crate::query::Recut`] of a page's answer: one row, the last id (null when the page was
/// empty), then `2 + fits` counts.
pub(crate) fn recut_answer(
    rows: &[crate::db::Row],
    fits: usize,
) -> Result<crate::query::Recut, crate::error::DbError> {
    use crate::query::Value;
    let bad = || {
        crate::error::DbError::Decode(
            "a recut page answered other than one row of integers".to_owned(),
        )
    };
    let row = match rows {
        [row] if row.len() == 3 + fits => row,
        _ => return Err(bad()),
    };
    let count = |v: &Option<Value>| match v {
        Some(Value::Int(n)) => u64::try_from(*n).map_err(|_| bad()),
        _ => Err(bad()),
    };
    let last = match &row[0] {
        None => None,
        Some(Value::Int(n)) => Some(*n),
        Some(_) => return Err(bad()),
    };
    Ok(crate::query::Recut {
        last,
        rows: count(&row[1])?,
        recut: count(&row[2])?,
        unfit: row[3..].iter().map(count).collect::<Result<_, _>>()?,
    })
}
