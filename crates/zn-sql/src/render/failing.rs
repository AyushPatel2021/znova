//! The first failing written row of each caller check ([`Failing`], docs/decisions.md 2.2 "Caller
//! checks", "Statement"): a read that never raises.

use super::cond::{cond, fold};
use super::writer::Writer;
use crate::db::Row;
use crate::error::{DbError, RenderError};
use crate::param::id_array_text;
use crate::query::{Failing, FailingCheck, Statement, Value};

/// The alias of the listed rows; `$` cannot occur in an [`crate::Ident`], so it never collides
/// with a table alias.
const LISTED: &str = "\"zn$w\"";

/// The largest check number or op position (each read back as `int4`).
const INT4: u32 = i32::MAX.unsigned_abs();

/// `(SELECT 0, "zn$w"."pos" FROM unnest($2::int8[], $3::int4[]) AS "zn$w" ("id", "pos") JOIN "t" AS
/// "t0" ON "t0"."tenant_id" = $1::int8 AND "t0"."id" = "zn$w"."id" WHERE (<pass>) IS NOT TRUE ORDER
/// BY "zn$w"."pos" LIMIT 1) UNION ALL (SELECT 1, ...)`: a branch per check, numbered in order, each
/// at most one row, the lowest position of a listed row that does not pass. The rows are reached by
/// the table's key `(tenant_id, id)`; ids and positions bind as two arrays, so the statement's size
/// grows with the checks, never with the rows.
///
/// # Errors
/// `ZN-S317` no check, a check listing no row, or a check number or position above 2,147,483,647;
/// alias and condition errors (`ZN-S304`, `ZN-S306`, `ZN-S308`, `ZN-S309`).
pub fn failing(q: &Failing) -> Result<Statement, RenderError> {
    if q.checks.is_empty() {
        return Err(RenderError::Guard(
            "a caller check statement holds no check",
        ));
    }
    if usize::try_from(INT4).is_ok_and(|top| q.checks.len() > top) {
        return Err(RenderError::Guard(
            "a check number above 2147483647 (it is read as int4)",
        ));
    }
    let mut w = Writer::for_read(q.tenant.0);
    for (k, c) in q.checks.iter().enumerate() {
        if k > 0 {
            w.push(" UNION ALL ");
        }
        branch(&mut w, k, c)?;
    }
    w.finish()
}

fn branch(w: &mut Writer, k: usize, c: &FailingCheck) -> Result<(), RenderError> {
    if c.rows.is_empty() {
        return Err(RenderError::Guard("a caller check lists no row"));
    }
    if c.rows.iter().any(|&(_, at)| at > INT4) {
        return Err(RenderError::Guard(
            "an op position above 2147483647 (it is bound as int4)",
        ));
    }
    let ids: Vec<i64> = c.rows.iter().map(|&(id, _)| id).collect();
    let at: Vec<i64> = c.rows.iter().map(|&(_, at)| i64::from(at)).collect();
    w.push("(SELECT ");
    w.push(&k.to_string());
    w.push(", ");
    w.push(LISTED);
    w.push(".\"pos\" FROM unnest(");
    w.bound(Value::Text(id_array_text(&ids)), "int8", "[], ");
    w.bound(Value::Text(id_array_text(&at)), "int4", "[])");
    w.push(" AS ");
    w.push(LISTED);
    w.push(" (\"id\", \"pos\") JOIN ");
    w.ident(&c.from.table);
    w.push(" AS ");
    w.ident(&c.from.alias);
    w.push(" ON ");
    w.enter(&c.from.alias)?;
    w.tenant_filter(&c.from.alias);
    w.push(" AND ");
    w.ident(&c.from.alias);
    w.push(".\"id\" = ");
    w.push(LISTED);
    w.push(".\"id\" WHERE (");
    cond(w, &fold(&c.pass))?;
    w.leave();
    w.push(") IS NOT TRUE ORDER BY ");
    w.push(LISTED);
    w.push(".\"pos\" LIMIT 1)");
    Ok(())
}

/// The answer of [`failing`]: `(check number, op position)` of each check with a failing row, in
/// check order (Postgres does not promise the branches' order, so the rows are sorted here).
///
/// # Errors
/// `ZN-S322` for a row of another shape, a check number past `checks` or answered twice, or a
/// negative position.
pub(crate) fn failing_rows(rows: &[Row], checks: usize) -> Result<Vec<(usize, u32)>, DbError> {
    let shape = || DbError::Decode("a caller check row has another shape".to_owned());
    let mut out: Vec<(usize, u32)> = Vec::with_capacity(rows.len());
    for row in rows {
        let [Some(Value::Int(k)), Some(Value::Int(at))] = row.as_slice() else {
            return Err(shape());
        };
        let k = usize::try_from(*k).map_err(|_| shape())?;
        let at = u32::try_from(*at).map_err(|_| shape())?;
        if k >= checks {
            return Err(shape());
        }
        out.push((k, at));
    }
    out.sort_unstable();
    if out.windows(2).any(|p| p[0].0 == p[1].0) {
        return Err(shape());
    }
    Ok(out)
}
