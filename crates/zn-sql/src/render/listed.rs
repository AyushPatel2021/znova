//! The readable ones of listed ids of several tables ([`Listed`], #955): one scoped `SELECT` that
//! sets the tenant itself, a `UNION ALL` branch per table.
//!
//! ```text
//! SELECT "zn$q".* FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS "t") AS "zn$t"
//! CROSS JOIN LATERAL ((SELECT 0::int8 AS "c0", "r"."id" AS "c1", "r"."decimals"::int8 AS "c2"
//!   FROM "base_currency" AS "r" WHERE "zn$t"."t" IS NOT NULL AND "r"."tenant_id" = $1::int8
//!   AND "r"."id" = ANY($2::int8[]) AND <scope>)
//! UNION ALL (SELECT 1::int8, "r"."id", NULL::int8 FROM ... AND "r"."id" = ANY($3::int8[]) ...)
//! OFFSET 0) AS "zn$q"
//! ```
//!
//! Each branch reaches its rows by the table's key `(tenant_id, id)` and binds its ids as one array,
//! so the text and the parameters grow with the tables, never with the ids.

use super::cond::and_filter;
use super::writer::Writer;
use super::{close, from_where, open_scope};
use crate::db::Row;
use crate::error::{DbError, RenderError};
use crate::param::id_array_text;
use crate::query::{Listed, ListedRow, ListedTable, Statement, Value};

/// The statement of `q`, for a reader outside a transaction.
///
/// # Errors
/// `ZN-S302` no table or a table listing no id; `ZN-S306` past the parameters one statement may
/// bind; alias and condition errors (`ZN-S304`, `ZN-S308`, `ZN-S309`).
pub fn listed(q: &Listed) -> Result<Statement, RenderError> {
    if q.tables.is_empty() {
        return Err(RenderError::Empty("the tables of a listed read"));
    }
    let mut w = Writer::for_read(q.tenant.0);
    open_scope(&mut w);
    for (k, t) in q.tables.iter().enumerate() {
        if k > 0 {
            w.push(" UNION ALL ");
        }
        branch(&mut w, k, t)?;
    }
    // The optimisation fence of every scoped read: without it a lone branch is pulled up, and the
    // policy's tenant term, made equal to the branch's own tenant term, becomes a one-time filter
    // run before `set_config`, so the read answers nothing.
    w.push(" OFFSET 0");
    close(&mut w, true);
    w.finish()
}

fn branch(w: &mut Writer, k: usize, t: &ListedTable) -> Result<(), RenderError> {
    if t.ids.is_empty() {
        return Err(RenderError::Empty("the ids of a listed read's table"));
    }
    let alias = &t.from.alias;
    w.enter(alias)?;
    w.push("(SELECT ");
    w.push(&k.to_string());
    w.push("::int8 AS \"c0\", ");
    w.ident(alias);
    w.push(".\"id\" AS \"c1\", ");
    match &t.number {
        Some(c) => {
            w.col(c)?;
            w.push("::int8");
        }
        None => w.push("NULL::int8"),
    }
    w.push(" AS \"c2\"");
    from_where(w, &t.from.table, alias, true);
    w.push(" AND ");
    w.ident(alias);
    w.push(".\"id\" = ANY(");
    w.bound(Value::Text(id_array_text(&t.ids)), "int8", "[])");
    and_filter(w, &t.filter)?;
    w.push(")");
    w.leave();
    Ok(())
}

/// The answer of [`listed`], in the order Postgres returns it.
///
/// # Errors
/// `ZN-S322` for a row of another shape or a table number past `tables`.
pub(crate) fn listed_rows(rows: &[Row], tables: usize) -> Result<Vec<ListedRow>, DbError> {
    let shape = || DbError::Decode("a listed read's row has another shape".to_owned());
    rows.iter()
        .map(|row| {
            let (k, id, number) = match row.as_slice() {
                [Some(Value::Int(k)), Some(Value::Int(id)), None] => (*k, *id, None),
                [
                    Some(Value::Int(k)),
                    Some(Value::Int(id)),
                    Some(Value::Int(n)),
                ] => (*k, *id, Some(*n)),
                _ => return Err(shape()),
            };
            let table = usize::try_from(k)
                .ok()
                .filter(|k| *k < tables)
                .ok_or_else(shape)?;
            Ok(ListedRow { table, id, number })
        })
        .collect()
}
