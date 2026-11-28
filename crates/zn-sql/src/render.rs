//! Rendering the query model into SQL text with bound parameters.
//!
//! Every statement binds its tenant as `$1` and every table reference (including tables inside
//! `Exists`) carries `<alias>.tenant_id = $1`. Values are always parameters with explicit casts
//! (`$2::numeric`), never text. Conditions are folded first, so constant parts bind nothing.
//!
//! Two forms exist for reads. [`select`] and [`aggregate`] are plain statements for use inside a
//! transaction that has already set the tenant. [`scoped_select`] and [`scoped_aggregate`] carry the
//! tenant setting themselves, so one statement is a complete, isolated read:
//!
//! ```text
//! SELECT "zn$q".* FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS "t") AS "zn$t"
//! CROSS JOIN LATERAL (SELECT ... WHERE "zn$t"."t" IS NOT NULL AND ... OFFSET 0) AS "zn$q"
//! ```
//!
//! The lateral reference and `OFFSET 0` keep the inner query a separate subquery on the inner side of a
//! nested loop, so `set_config` runs before any row-level security policy reads the setting. The
//! setting is transaction-local and the statement is its own implicit transaction: nothing survives it.

mod cond;
mod read;
mod writer;

use cond::and_filter;
pub use read::{read, scoped_read};
pub use writer::MAX_PARAMS;
use writer::{TENANT, Writer, one_kind, unique};

use crate::error::RenderError;
use crate::ident::Ident;
use crate::param::{Kind, id_array_text};
use crate::query::{
    Agg, Aggregate, Delete, DeleteLinks, Dir, Insert, OrderBy, Select, Statement, TenantId, Update,
    Value,
};

/// Highest `limit` a read may ask for.
pub const MAX_LIMIT: u32 = 10_000;

/// The session setting row-level security policies read the tenant from.
pub const TENANT_SETTING: &str = "zn.tenant_id";

/// The row-level security expression every tenant table uses for both `USING` and `WITH CHECK`.
/// A scalar subquery, so it is evaluated once per statement as an init plan; `missing_ok` and
/// `NULLIF` make an unset or empty setting match no row instead of raising an error.
pub const TENANT_POLICY_EXPR: &str =
    "\"tenant_id\" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)";

/// Alias of the `VALUES` list in a batched update; `$` cannot occur in an [`Ident`], so it never
/// collides with a model alias.
const ROWS: &str = "\"zn$rows\"";

/// The number (from 1) of each row of an insert with `returning`, its first returned column; `$`
/// cannot occur in an [`Ident`], so it never collides with a column.
pub const INSERT_ORDER: &str = "\"zn$n\"";

/// A plain `SELECT` for use inside a transaction that set the tenant.
///
/// # Errors
/// `ZN-S301` limit too high, `ZN-S302` no columns, `ZN-S304`/`ZN-S309` alias errors, `ZN-S306`,
/// `ZN-S308`.
pub fn select(q: &Select) -> Result<Statement, RenderError> {
    select_in(q, false)
}

/// A `SELECT` that sets the tenant itself: one statement, one implicit transaction.
///
/// # Errors
/// As [`select`].
pub fn scoped_select(q: &Select) -> Result<Statement, RenderError> {
    select_in(q, true)
}

/// A plain grouped aggregate for use inside a transaction that set the tenant. Groups come back
/// ordered by the group columns, so a `limit` is deterministic.
///
/// # Errors
/// `ZN-S301`, `ZN-S302` no groups and no measures, `ZN-S307` measure without a column, alias errors,
/// `ZN-S306`, `ZN-S308`.
pub fn aggregate(q: &Aggregate) -> Result<Statement, RenderError> {
    aggregate_in(q, false)
}

/// A grouped aggregate that sets the tenant itself.
///
/// # Errors
/// As [`aggregate`].
pub fn scoped_aggregate(q: &Aggregate) -> Result<Statement, RenderError> {
    aggregate_in(q, true)
}

/// The simple-protocol text that opens a write transaction for `tenant`. The tenant is an integer, so
/// writing it into the text cannot inject anything.
#[must_use]
pub fn begin(tenant: TenantId) -> String {
    format!(
        "BEGIN; SELECT set_config('{TENANT_SETTING}', '{}', true)",
        tenant.0
    )
}

fn check_limit(limit: Option<u32>) -> Result<(), RenderError> {
    match limit {
        Some(l) if l > MAX_LIMIT => Err(RenderError::LimitTooHigh {
            limit: l,
            max: MAX_LIMIT,
        }),
        _ => Ok(()),
    }
}

/// Opens the scoped wrapper; [`close`] ends it.
fn open_scope(w: &mut Writer) {
    w.push("SELECT \"zn$q\".* FROM (SELECT set_config('");
    w.push(TENANT_SETTING);
    w.push("', (");
    w.push(TENANT);
    w.push(")::text, true) AS \"t\") AS \"zn$t\" CROSS JOIN LATERAL (");
}

/// Output column `i` of a scoped inner query gets a positional name, so `"zn$q".*` is unambiguous.
fn out_alias(w: &mut Writer, scoped: bool, i: usize) {
    if scoped {
        w.push(" AS \"c");
        w.push(&i.to_string());
        w.push("\"");
    }
}

/// `FROM "t" AS "a" WHERE [lateral guard AND] "a"."tenant_id" = $1 [AND filter]`.
fn from_where(w: &mut Writer, table: &Ident, alias: &Ident, scoped: bool) {
    w.push(" FROM ");
    w.ident(table);
    w.push(" AS ");
    w.ident(alias);
    w.push(" WHERE ");
    if scoped {
        w.push("\"zn$t\".\"t\" IS NOT NULL AND ");
    }
    w.tenant_filter(alias);
}

fn order(w: &mut Writer, by: &[OrderBy]) -> Result<(), RenderError> {
    for (i, o) in by.iter().enumerate() {
        w.push(if i == 0 { " ORDER BY " } else { ", " });
        w.col(&o.col)?;
        w.push(match o.dir {
            Dir::Asc => " ASC",
            Dir::Desc => " DESC",
        });
        w.push(if o.nulls_first {
            " NULLS FIRST"
        } else {
            " NULLS LAST"
        });
    }
    Ok(())
}

fn limit_offset(w: &mut Writer, limit: Option<u32>, offset: Option<u32>, scoped: bool) {
    if let Some(l) = limit {
        w.push(" LIMIT ");
        w.value(&Value::Int(l.into()));
    }
    match offset {
        Some(o) => {
            w.push(" OFFSET ");
            w.value(&Value::Int(o.into()));
        }
        // The optimisation fence that keeps the scoped inner query from being pulled up.
        None if scoped => w.push(" OFFSET 0"),
        None => {}
    }
}

fn close(w: &mut Writer, scoped: bool) {
    if scoped {
        w.push(") AS \"zn$q\"");
    }
}

fn select_in(q: &Select, scoped: bool) -> Result<Statement, RenderError> {
    check_limit(q.limit)?;
    if q.columns.is_empty() {
        return Err(RenderError::Empty("select columns"));
    }
    let mut w = Writer::new(q.tenant.0);
    w.enter(&q.from.alias)?;
    if scoped {
        open_scope(&mut w);
    }
    w.push("SELECT ");
    for (i, c) in q.columns.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        w.col(c)?;
        out_alias(&mut w, scoped, i);
    }
    from_where(&mut w, &q.from.table, &q.from.alias, scoped);
    and_filter(&mut w, &q.filter)?;
    // Scoped: ORDER BY and LIMIT stay inside the lateral subquery, which is the inner side of a
    // nested loop under a single outer row (the set_config subquery), so its order is the output order
    // and LIMIT applies before the outer select. Outside it, the output columns are positional
    // aliases and the sort keys need not be selected at all.
    order(&mut w, &q.order)?;
    limit_offset(&mut w, q.limit, q.offset, scoped);
    close(&mut w, scoped);
    w.finish()
}

fn agg_name(a: Agg) -> &'static str {
    match a {
        Agg::Count => "count(",
        Agg::Sum => "sum(",
        Agg::Min => "min(",
        Agg::Max => "max(",
        Agg::Avg => "avg(",
    }
}

fn aggregate_in(q: &Aggregate, scoped: bool) -> Result<Statement, RenderError> {
    check_limit(q.limit)?;
    if q.group_by.is_empty() && q.measures.is_empty() {
        return Err(RenderError::Empty("aggregate groups and measures"));
    }
    let mut w = Writer::new(q.tenant.0);
    w.enter(&q.from.alias)?;
    if scoped {
        open_scope(&mut w);
    }
    w.push("SELECT ");
    let mut i = 0;
    for g in &q.group_by {
        if i > 0 {
            w.push(", ");
        }
        w.col(g)?;
        out_alias(&mut w, scoped, i);
        i += 1;
    }
    for (agg, col) in &q.measures {
        if i > 0 {
            w.push(", ");
        }
        w.push(agg_name(*agg));
        match (agg, col) {
            (_, Some(c)) => w.col(c)?,
            (Agg::Count, None) => w.push("*"),
            (a, None) => return Err(RenderError::MeasureWithoutColumn(*a)),
        }
        w.push(")");
        out_alias(&mut w, scoped, i);
        i += 1;
    }
    from_where(&mut w, &q.from.table, &q.from.alias, scoped);
    and_filter(&mut w, &q.filter)?;
    for (n, g) in q.group_by.iter().enumerate() {
        w.push(if n == 0 { " GROUP BY " } else { ", " });
        w.col(g)?;
    }
    for (n, g) in q.group_by.iter().enumerate() {
        w.push(if n == 0 { " ORDER BY " } else { ", " });
        w.col(g)?;
        w.push(" ASC NULLS LAST");
    }
    limit_offset(&mut w, q.limit, None, scoped);
    close(&mut w, scoped);
    w.finish()
}

/// Column list checks shared by insert and update.
fn check_columns(columns: &[Ident]) -> Result<(), RenderError> {
    if let Some(c) = columns
        .iter()
        .find(|c| matches!(c.as_str(), "tenant_id" | "id"))
    {
        return Err(RenderError::SystemColumn(c.as_str().to_owned()));
    }
    unique(columns)
}

/// Checks every row has `width` values and each column holds one kind; returns the kinds.
fn column_kinds(
    rows: &[&[Option<Value>]],
    columns: &[Ident],
) -> Result<Vec<Option<Kind>>, RenderError> {
    for (n, r) in rows.iter().enumerate() {
        if r.len() != columns.len() {
            return Err(RenderError::RowWidth {
                row: n,
                expected: columns.len(),
                got: r.len(),
            });
        }
    }
    columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let at = || format!("column {}", c.as_str());
            one_kind(rows.iter().filter_map(|r| r[i].as_ref()), &at)
        })
        .collect()
}

fn value_or_null(w: &mut Writer, v: Option<&Value>) {
    match v {
        Some(v) => w.value(v),
        None => w.push("NULL"),
    }
}

/// `INSERT INTO t ("tenant_id", ...) VALUES ($1::int8, ...), ...` without `returning`; NULL values
/// are written as `NULL`. The tenant is written by the renderer on every row.
///
/// With `returning` and one row, the plain `INSERT` returns `1::int8 AS "zn$n"` first: one row has
/// only one order, and a `MERGE` costs more planning on every single-row create. With more rows, one
/// row comes back per inserted row and Postgres does not document their order, so the statement is a
/// `MERGE` that inserts every row of a numbered `VALUES` list and returns each
/// row's number first: `MERGE INTO t USING (VALUES (1::int8, ...), ...) AS "zn$rows" ("zn$n", ...)
/// ON FALSE WHEN NOT MATCHED THEN INSERT ("tenant_id", ...) VALUES ($1::int8, "zn$rows".c, ...)
/// RETURNING "zn$rows"."zn$n", t.r, ...` ([`INSERT_ORDER`]). A column that is NULL in every row is
/// inserted as `NULL` directly, since a `VALUES` column of only NULLs would have type `text`.
///
/// # Errors
/// `ZN-S302` no rows, `ZN-S303` row width, `ZN-S304` duplicate column, `ZN-S305` system column,
/// `ZN-S306`, `ZN-S308` mixed kinds in a column.
pub fn insert(q: &Insert) -> Result<Statement, RenderError> {
    if q.rows.is_empty() {
        return Err(RenderError::Empty("insert rows"));
    }
    check_columns(&q.columns)?;
    let rows: Vec<&[Option<Value>]> = q.rows.iter().map(Vec::as_slice).collect();
    let kinds = column_kinds(&rows, &q.columns)?;
    if !q.returning.is_empty() && q.rows.len() > 1 {
        return numbered_insert(q, &kinds);
    }
    let mut w = Writer::new(q.tenant.0);
    w.push("INSERT INTO ");
    w.ident(&q.table);
    w.push(" (\"tenant_id\"");
    for c in &q.columns {
        w.push(", ");
        w.ident(c);
    }
    w.push(") VALUES ");
    for (n, row) in q.rows.iter().enumerate() {
        w.push(if n == 0 { "(" } else { ", (" });
        w.push(TENANT);
        for v in row {
            w.push(", ");
            value_or_null(&mut w, v.as_ref());
        }
        w.push(")");
    }
    for (n, c) in q.returning.iter().enumerate() {
        if n == 0 {
            w.push(" RETURNING 1::int8 AS ");
            w.push(INSERT_ORDER);
        }
        w.push(", ");
        w.ident(c);
    }
    w.finish()
}

/// `UPDATE t AS a SET c = "zn$rows".c, ... FROM (VALUES ($2::int8, ...), ...) AS "zn$rows" ("id", ...)
/// WHERE a.tenant_id = $1 AND a.id = "zn$rows".id [AND filter]`. A column that is NULL in every row
/// is set to `NULL` directly, since a `VALUES` column of only NULLs would have type `text`.
///
/// # Errors
/// `ZN-S302` no rows or no columns, `ZN-S303`, `ZN-S304`, `ZN-S305`, `ZN-S306`, `ZN-S308`,
/// `ZN-S309`, `ZN-S310` duplicate id.
pub fn update(q: &Update) -> Result<Statement, RenderError> {
    if q.rows.is_empty() {
        return Err(RenderError::Empty("update rows"));
    }
    if q.columns.is_empty() {
        return Err(RenderError::Empty("update columns"));
    }
    check_columns(&q.columns)?;
    let rows: Vec<&[Option<Value>]> = q.rows.iter().map(|(_, r)| r.as_slice()).collect();
    let kinds = column_kinds(&rows, &q.columns)?;
    let mut ids: Vec<i64> = q.rows.iter().map(|(id, _)| *id).collect();
    ids.sort_unstable();
    if let Some(w) = ids.windows(2).find(|w| w[0] == w[1]) {
        return Err(RenderError::DuplicateId(w[0]));
    }
    let mut w = Writer::new(q.tenant.0);
    w.enter(&q.from.alias)?;
    w.push("UPDATE ");
    w.ident(&q.from.table);
    w.push(" AS ");
    w.ident(&q.from.alias);
    for (i, c) in q.columns.iter().enumerate() {
        w.push(if i == 0 { " SET " } else { ", " });
        w.ident(c);
        if kinds[i].is_some() {
            w.push(" = ");
            w.push(ROWS);
            w.push(".");
            w.ident(c);
        } else {
            w.push(" = NULL");
        }
    }
    w.push(" FROM (VALUES ");
    for (n, (id, row)) in q.rows.iter().enumerate() {
        w.push(if n == 0 { "(" } else { ", (" });
        w.value(&Value::Int(*id));
        for (i, v) in row.iter().enumerate() {
            if kinds[i].is_some() {
                w.push(", ");
                value_or_null(&mut w, v.as_ref());
            }
        }
        w.push(")");
    }
    w.push(") AS ");
    w.push(ROWS);
    w.push(" (\"id\"");
    for (i, c) in q.columns.iter().enumerate() {
        if kinds[i].is_some() {
            w.push(", ");
            w.ident(c);
        }
    }
    w.push(") WHERE ");
    w.tenant_filter(&q.from.alias);
    w.push(" AND ");
    w.ident(&q.from.alias);
    w.push(".\"id\" = ");
    w.push(ROWS);
    w.push(".\"id\"");
    and_filter(&mut w, &q.filter)?;
    w.finish()
}

/// `DELETE FROM t AS a WHERE a.tenant_id = $1 AND a.id = ANY($2::int8[]) [AND filter]`; the ids are
/// one array parameter whatever their number.
///
/// # Errors
/// `ZN-S302` no ids, alias errors, `ZN-S306`, `ZN-S308`.
pub fn delete(q: &Delete) -> Result<Statement, RenderError> {
    if q.ids.is_empty() {
        return Err(RenderError::Empty("delete ids"));
    }
    let mut w = Writer::new(q.tenant.0);
    w.enter(&q.from.alias)?;
    w.push("DELETE FROM ");
    w.ident(&q.from.table);
    w.push(" AS ");
    w.ident(&q.from.alias);
    w.push(" WHERE ");
    w.tenant_filter(&q.from.alias);
    w.push(" AND ");
    w.ident(&q.from.alias);
    w.push(".\"id\" = ANY(");
    w.bound(Value::Text(id_array_text(&q.ids)), "int8", "[])");
    and_filter(&mut w, &q.filter)?;
    w.finish()
}

/// `DELETE FROM link WHERE "tenant_id" = $1 AND "source" = $2::int8 AND "target" = ANY($3::int8[])`;
/// the targets are one array parameter whatever their number.
///
/// # Errors
/// `ZN-S302` no target ids.
pub fn delete_links(q: &DeleteLinks) -> Result<Statement, RenderError> {
    if q.target_ids.is_empty() {
        return Err(RenderError::Empty("delete link targets"));
    }
    let mut w = Writer::new(q.tenant.0);
    w.push("DELETE FROM ");
    w.ident(&q.table);
    w.push(" WHERE \"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.ident(&q.source);
    w.push(" = ");
    w.value(&Value::Int(q.source_id));
    w.push(" AND ");
    w.ident(&q.target);
    w.push(" = ANY(");
    w.bound(Value::Text(id_array_text(&q.target_ids)), "int8", "[])");
    w.finish()
}

/// The `MERGE` form of [`insert`] with `returning` and more than one row, each row numbered from 1 in
/// the first returned column. `MERGE ... RETURNING` (naming the source's columns) needs Postgres 17 or
/// later.
fn numbered_insert(q: &Insert, kinds: &[Option<Kind>]) -> Result<Statement, RenderError> {
    let mut w = Writer::new(q.tenant.0);
    w.push("MERGE INTO ");
    w.ident(&q.table);
    w.push(" USING (VALUES ");
    for (n, row) in q.rows.iter().enumerate() {
        w.push(if n == 0 { "(" } else { ", (" });
        w.push(&(n + 1).to_string());
        w.push("::int8");
        for (i, v) in row.iter().enumerate() {
            if kinds[i].is_some() {
                w.push(", ");
                value_or_null(&mut w, v.as_ref());
            }
        }
        w.push(")");
    }
    w.push(") AS ");
    w.push(ROWS);
    w.push(" (");
    w.push(INSERT_ORDER);
    for (i, c) in q.columns.iter().enumerate() {
        if kinds[i].is_some() {
            w.push(", ");
            w.ident(c);
        }
    }
    w.push(") ON FALSE WHEN NOT MATCHED THEN INSERT (\"tenant_id\"");
    for c in &q.columns {
        w.push(", ");
        w.ident(c);
    }
    w.push(") VALUES (");
    w.push(TENANT);
    for (i, c) in q.columns.iter().enumerate() {
        w.push(", ");
        if kinds[i].is_some() {
            w.push(ROWS);
            w.push(".");
            w.ident(c);
        } else {
            w.push("NULL");
        }
    }
    w.push(") RETURNING ");
    w.push(ROWS);
    w.push(".");
    w.push(INSERT_ORDER);
    for c in &q.returning {
        w.push(", ");
        w.ident(&q.table);
        w.push(".");
        w.ident(c);
    }
    w.finish()
}

#[cfg(test)]
mod tests;
