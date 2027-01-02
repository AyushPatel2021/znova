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

mod adjust;
mod cond;
mod expr;
mod read;
pub(crate) mod writer;

pub use adjust::{MAX_ADJUST_OWNERS, adjust};
use cond::and_filter;
pub use expr::{MAX_EXPR_FENCES, MAX_EXPR_NODES, MAX_LITERAL_DIGITS, MAX_STATEMENT_NODES};
use expr::{Subst, expr};
pub use read::{MAX_ARM_NODES, arms_fit, guarded_read, read, scoped_read};
pub use writer::MAX_PARAMS;
use writer::{TENANT, Writer, one_kind, unique};

// Appended: the principal read (SV-2).
mod principal;
pub use principal::scoped_principal;

use crate::db::{Row, Tx};
use crate::error::{DbError, RenderError};
use crate::ident::Ident;
use crate::param::{Kind, id_array_text};
use crate::query::{
    Agg, Aggregate, Col, Delete, DeleteLinks, Dir, Expr, Fit, Insert, OrderBy, Recompute, RowLock,
    Select, Statement, TenantId, Update, Value,
};

/// Highest `limit` a read may ask for.
pub const MAX_LIMIT: u32 = 10_000;

/// Most rows one row membership ([`crate::query::Cond::RowIn`]) may hold: a page's worth, the same
/// as [`MAX_LIMIT`]. More is refused (`ZN-S314`), never cut; a caller with more rows sends pages.
pub const MAX_ROW_IN_ROWS: usize = MAX_LIMIT as usize;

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
    select_in(q, false, Lock::None)
}

/// A `SELECT` that sets the tenant itself: one statement, one implicit transaction.
///
/// # Errors
/// As [`select`].
pub fn scoped_select(q: &Select) -> Result<Statement, RenderError> {
    select_in(q, true, Lock::None)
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
/// writing it into the text cannot inject anything. The opening statement also takes the
/// transaction's id (`pg_current_xact_id()`), so every later statement of a writing transaction,
/// whose snapshot is taken after it, runs with an id: a delete job's fence waits for every
/// transaction that could have checked its records before they froze (docs/decisions.md 2.2
/// "Deletes too big for one request"), at no statement more.
#[must_use]
pub fn begin(tenant: TenantId) -> String {
    format!("{}, pg_current_xact_id()", begin_read(tenant))
}

/// [`begin`] without the transaction id: the opening of a read-only transaction, which never
/// writes and so never needs one.
#[must_use]
pub fn begin_read(tenant: TenantId) -> String {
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
    from_beside(w, table, alias, "", scoped);
}

/// [`from_where`] with `beside` right after the table: the lateral of its masks ([`masks`]).
fn from_beside(w: &mut Writer, table: &Ident, alias: &Ident, beside: &str, scoped: bool) {
    w.push(" FROM ");
    w.ident(table);
    w.push(" AS ");
    w.ident(alias);
    w.push(beside);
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

fn select_in(q: &Select, scoped: bool, lock: Lock) -> Result<Statement, RenderError> {
    check_limit(q.limit)?;
    if q.columns.is_empty() {
        return Err(RenderError::Empty("select columns"));
    }
    let mut w = if lock == Lock::None {
        Writer::for_read(q.tenant.0)
    } else {
        Writer::new(q.tenant.0)
    };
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
    if lock != Lock::None {
        w.push(if lock == Lock::SkipAll {
            " FOR UPDATE OF "
        } else {
            " FOR NO KEY UPDATE OF "
        });
        w.ident(&q.from.alias);
        if matches!(lock, Lock::Skip | Lock::SkipAll) {
            w.push(" SKIP LOCKED");
        }
    }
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
    let mut w = Writer::for_read(q.tenant.0);
    w.enter(&q.from.alias)?;
    let shown = Masked::new(&mut w, &q.masks, &q.from.alias)?;
    if scoped {
        open_scope(&mut w);
    }
    w.push("SELECT ");
    let mut i = 0;
    for g in &q.group_by {
        if i > 0 {
            w.push(", ");
        }
        shown.col(&mut w, g)?;
        out_alias(&mut w, scoped, i);
        i += 1;
    }
    for (agg, col) in &q.measures {
        if i > 0 {
            w.push(", ");
        }
        w.push(agg_name(*agg));
        match (agg, col) {
            (_, Some(c)) => shown.col(&mut w, c)?,
            (Agg::Count, None) => w.push("*"),
            (a, None) => return Err(RenderError::MeasureWithoutColumn(*a)),
        }
        w.push(")");
        out_alias(&mut w, scoped, i);
        i += 1;
    }
    let (table, alias) = (&q.from.table, &q.from.alias);
    from_beside(&mut w, table, alias, shown.lateral(), scoped);
    and_filter(&mut w, &q.filter)?;
    for (n, g) in q.group_by.iter().enumerate() {
        w.push(if n == 0 { " GROUP BY " } else { ", " });
        shown.col(&mut w, g)?;
    }
    for (n, g) in q.group_by.iter().enumerate() {
        w.push(if n == 0 { " ORDER BY " } else { ", " });
        shown.col(&mut w, g)?;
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
/// With `computed` (same-row formulas), each formula is computed in the statement from the row's
/// values: `INSERT INTO t ("tenant_id", <columns>, <computed>) SELECT $1::int8, "zn$rows"."c", ...,
/// <formulas> FROM (VALUES (1::int8, ...), ...) AS "zn$rows" ("zn$n", ...)`, or the `MERGE` form
/// above with the formulas in its `VALUES` list. A formula names the new row by `alias`.
///
/// With `money`, each fitted column is written through `zn_money_fit` in that same `SELECT` (or
/// `MERGE`) form (`render/money.rs`), which reads the row's currency from the new row.
///
/// # Errors
/// `ZN-S302` no rows, `ZN-S303` row width, `ZN-S304` duplicate column (also a computed column in
/// `columns` or twice), `ZN-S305` system column, `ZN-S306`, `ZN-S308` mixed kinds in a column,
/// `ZN-S309`, `ZN-S311`, `ZN-S312`, `ZN-S313` (see `render/expr.rs`).
pub fn insert(q: &Insert) -> Result<Statement, RenderError> {
    insert_with(q, &[], &[])
}

/// [`insert`] with `fill`: the columns whose NULL value in the rows each one names is written as the
/// tenant's today (a sequence's series date, docs/decisions.md 7.17 part 2).
///
/// # Errors
/// As [`insert`]; `ZN-S350` a fill of a column the insert does not write, or of another number of
/// rows.
pub(crate) fn insert_with(
    q: &Insert,
    fill: &[crate::sequence::InsertFill],
    guard: &[crate::cascade::InsertGuard],
) -> Result<Statement, RenderError> {
    if q.rows.is_empty() {
        return Err(RenderError::Empty("insert rows"));
    }
    check_columns(&q.columns)?;
    let rows: Vec<&[Option<Value>]> = q.rows.iter().map(Vec::as_slice).collect();
    let mut kinds = column_kinds(&rows, &q.columns)?;
    let fills = crate::sequence::fill_rows(&q.columns, q.rows.len(), fill)?;
    let guards = crate::cascade::guard_rows(&q.columns, q.rows.len(), guard)?;
    for (kind, f) in kinds.iter_mut().zip(&fills) {
        if f.is_some_and(|rows| rows.iter().any(|b| *b)) {
            *kind = Some(Kind::Date);
        }
    }
    let formulas = formulas(&q.alias, &q.columns, &kinds, &q.computed, false)?;
    let written: Vec<&Ident> = q
        .columns
        .iter()
        .chain(q.computed.iter().map(|(c, _)| c))
        .collect();
    money::check_fits(&q.money, Some(&written))?;
    if !q.returning.is_empty() && q.rows.len() > 1 {
        let cells = Cells { fills, guards };
        return numbered_insert(q, &kinds, formulas.as_ref(), &cells);
    }
    if formulas.is_some() || !q.money.is_empty() {
        let cells = Cells { fills, guards };
        return computed_insert(q, &kinds, formulas.as_ref(), &cells);
    }
    let cells = Cells { fills, guards };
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
        for (i, v) in row.iter().enumerate() {
            w.push(", ");
            cells.write(&mut w, v.as_ref(), i, n);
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
/// `computed` (same-row formulas) follow `columns` in the `SET` list: `"f" = <formula>`, where a
/// column of `from.alias` reads its new value (`"zn$rows"."c"`) when it is in `columns`, an earlier
/// computed column's formula, inlined, or else its stored value.
///
/// With `money`, a fitted column the update writes is set through `zn_money_fit` against the
/// row's currency after the update, and a fitted column it leaves out whose currency column it
/// writes is re-fitted to the new currency (`render/money.rs`).
///
/// With `old`, each updated row returns its id and those columns as they were before the update:
/// `RETURNING WITH (OLD AS "zn$old") "zn$old"."id", "zn$old"."c", ...` (Postgres 18), in the same
/// statement, so an import keeps what it overwrote for undo at no extra round trip. The output
/// alias is our own, so a table alias `old` cannot shadow it.
///
/// # Errors
/// `ZN-S302` no rows or no columns, `ZN-S303`, `ZN-S304` (a column twice in `old` too), `ZN-S305`,
/// `ZN-S306`, `ZN-S308`, `ZN-S309`, `ZN-S310` duplicate id, `ZN-S311`, `ZN-S312`, `ZN-S313`.
pub fn update(q: &Update) -> Result<Statement, RenderError> {
    update_with(q, &[])
}

/// [`update`] with `fill`: each named date column set to the tenant's today, where it would be NULL
/// after the update, on the rows the fill's condition picks (docs/decisions.md 7.17 part 2).
///
/// # Errors
/// As [`update`]; `ZN-S350` a fill without a condition, or two fills of one column.
pub(crate) fn update_with(
    q: &Update,
    fill: &[crate::sequence::UpdateFill],
) -> Result<Statement, RenderError> {
    if q.rows.is_empty() {
        return Err(RenderError::Empty("update rows"));
    }
    if q.columns.is_empty() {
        return Err(RenderError::Empty("update columns"));
    }
    check_columns(&q.columns)?;
    let rows: Vec<&[Option<Value>]> = q.rows.iter().map(|(_, r)| r.as_slice()).collect();
    let kinds = column_kinds(&rows, &q.columns)?;
    let formulas = formulas(&q.from.alias, &q.columns, &kinds, &q.computed, true)?;
    money::check_fits(&q.money, None)?;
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
    crate::sequence::check_fills(fill)?;
    for (i, c) in q.columns.iter().enumerate() {
        w.push(if i == 0 { " SET " } else { ", " });
        w.ident(c);
        if let Some(f) = fill.iter().find(|f| f.column == *c) {
            w.push(" = ");
            crate::sequence::fill_set(&mut w, f, &q.from.alias, &q.columns, &kinds, ROWS);
        } else if kinds[i].is_some() {
            w.push(" = ");
            if let Some(f) = money::fit_of(&q.money, c) {
                let cell = update_currency(q, &kinds, f);
                money::fit(
                    &mut w,
                    f,
                    |w| {
                        rows_col(w, c);
                        Ok(())
                    },
                    cell,
                    Some(&q.from.alias),
                    ROWS,
                )?;
            } else {
                rows_col(&mut w, c);
            }
        } else {
            w.push(" = NULL");
        }
    }
    for f in fill.iter().filter(|f| !q.columns.contains(&f.column)) {
        w.push(if q.columns.is_empty() { " SET " } else { ", " });
        w.ident(&f.column);
        w.push(" = ");
        crate::sequence::fill_set(&mut w, f, &q.from.alias, &q.columns, &kinds, ROWS);
    }
    if let Some(s) = &formulas {
        update_computed(&mut w, q, &kinds, s)?;
    }
    refit(&mut w, q, &kinds)?;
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
    returning_old(&mut w, &q.old)?;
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
fn numbered_insert(
    q: &Insert,
    kinds: &[Option<Kind>],
    formulas: Option<&Subst>,
    cells: &Cells<'_>,
) -> Result<Statement, RenderError> {
    let mut w = Writer::new(q.tenant.0);
    if formulas.is_some() {
        w.enter(&q.alias)?;
    }
    w.push("MERGE INTO ");
    w.ident(&q.table);
    w.push(" USING ");
    numbered_rows(&mut w, q, kinds, cells);
    w.push(" ON FALSE WHEN NOT MATCHED THEN INSERT (");
    insert_columns(&mut w, q);
    w.push(") VALUES (");
    source_values(&mut w, q, kinds, formulas)?;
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

/// The formulas of an insert or update, checked (`render/expr.rs`), with what each column of the
/// target row reads; `None` without formulas.
fn formulas<'a>(
    target: &'a Ident,
    columns: &'a [Ident],
    kinds: &[Option<Kind>],
    computed: &'a [(Ident, Expr)],
    stored: bool,
) -> Result<Option<Subst<'a>>, RenderError> {
    if computed.is_empty() {
        return Ok(None);
    }
    let mut names = columns.to_vec();
    names.extend(computed.iter().map(|(c, _)| c.clone()));
    check_columns(&names)?;
    let present: Vec<bool> = kinds.iter().map(Option::is_some).collect();
    let s = Subst::new(target, columns, &present, computed, stored);
    expr::check(computed, &s, false)?;
    Ok(Some(s))
}

/// How an insert writes each of its cells: a series date filled with the tenant's today
/// (`sequence::InsertFill`), a reference its create set itself checked against the records being
/// deleted (`cascade::InsertGuard`), else the value.
struct Cells<'a> {
    fills: Vec<Option<&'a [bool]>>,
    guards: Vec<crate::cascade::GuardAt<'a>>,
}

impl Cells<'_> {
    /// Writes the cell of column `col` in row `row`, value `v`.
    fn write(&self, w: &mut Writer, v: Option<&Value>, col: usize, row: usize) {
        let guard = self
            .guards
            .get(col)
            .copied()
            .flatten()
            .filter(|(_, rows)| rows.get(row).copied().unwrap_or(false));
        match (guard, v) {
            (Some((target, _)), Some(v)) => crate::cascade::guarded_cell(w, v, target),
            _ => crate::sequence::cell(w, v, crate::sequence::filled(&self.fills, col, row)),
        }
    }
}

/// `(VALUES (1::int8, ...), (2::int8, ...)) AS "zn$rows" ("zn$n", ...)`: the insert's rows, each
/// numbered from 1, without the columns that are NULL in every row.
fn numbered_rows(w: &mut Writer, q: &Insert, kinds: &[Option<Kind>], cells: &Cells<'_>) {
    w.push("(VALUES ");
    for (n, row) in q.rows.iter().enumerate() {
        w.push(if n == 0 { "(" } else { ", (" });
        w.push(&(n + 1).to_string());
        w.push("::int8");
        for (i, v) in row.iter().enumerate() {
            if kinds[i].is_some() {
                w.push(", ");
                cells.write(w, v.as_ref(), i, n);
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
    w.push(")");
}

/// `"tenant_id", <columns>, <computed>`.
fn insert_columns(w: &mut Writer, q: &Insert) {
    w.push("\"tenant_id\"");
    for c in q.columns.iter().chain(q.computed.iter().map(|(c, _)| c)) {
        w.push(", ");
        w.ident(c);
    }
}

/// `$1::int8, "zn$rows"."c", ..., <formulas>`: the values of one inserted row read from
/// [`numbered_rows`], `NULL` for a column that is NULL in every row.
fn source_values(
    w: &mut Writer,
    q: &Insert,
    kinds: &[Option<Kind>],
    formulas: Option<&Subst>,
) -> Result<(), RenderError> {
    w.push(TENANT);
    for (i, c) in q.columns.iter().enumerate() {
        w.push(", ");
        match (kinds[i].is_some(), money::fit_of(&q.money, c)) {
            (true, Some(f)) => {
                let cell = insert_currency(q, kinds, f);
                let value = |w: &mut Writer| {
                    rows_col(w, c);
                    Ok(())
                };
                money::fit(w, f, value, cell, None, ROWS)?;
            }
            (true, None) => rows_col(w, c),
            (false, _) => w.push("NULL"),
        }
    }
    if let Some(s) = formulas {
        for (i, (c, e)) in q.computed.iter().enumerate() {
            w.push(", ");
            if let Some(f) = money::fit_of(&q.money, c) {
                let cell = insert_currency(q, kinds, f);
                money::fit(w, f, |w| expr(w, e, s, i), cell, None, ROWS)?;
            } else {
                expr(w, e, s, i)?;
            }
        }
    }
    Ok(())
}

/// [`insert`] with formulas or money fits and without numbered `RETURNING` rows: `INSERT ...
/// SELECT` over the numbered rows, so each formula and each fit reads its row's values.
fn computed_insert(
    q: &Insert,
    kinds: &[Option<Kind>],
    s: Option<&Subst>,
    cells: &Cells<'_>,
) -> Result<Statement, RenderError> {
    let mut w = Writer::new(q.tenant.0);
    if s.is_some() {
        w.enter(&q.alias)?;
    }
    w.push("INSERT INTO ");
    w.ident(&q.table);
    w.push(" (");
    insert_columns(&mut w, q);
    w.push(") SELECT ");
    source_values(&mut w, q, kinds, s)?;
    w.push(" FROM ");
    numbered_rows(&mut w, q, kinds, cells);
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

/// A plain `SELECT` that also locks the rows it returns of its `from` table (`FOR NO KEY UPDATE OF
/// <alias>`) until the transaction ends, for use inside a write transaction: rows another transaction
/// is changing are waited for and then checked against the filter again (read committed), so a row
/// returned matches the filter and cannot change before commit. Tables of `Exists` subqueries are not
/// locked. Key-share locks (a foreign key check of an insert) do not conflict with it. Order the
/// select (by `id`) so two transactions lock shared rows in the same order.
///
/// # Errors
/// As [`select`].
pub fn select_for_update(q: &Select) -> Result<Statement, RenderError> {
    select_in(q, false, Lock::Wait)
}

/// The target alias of a [`Recompute`]. The new values are computed under the engine's alias inside
/// the statement, so `rows` and every formula render exactly as compiled, and written through this
/// one, which `$` keeps apart from any engine alias.
const RECOMPUTED: &str = "\"zn$a\"";

/// `UPDATE "t" AS "zn$a" SET "f1" = "zn$c"."v0", ... FROM (SELECT "a"."id", <f1> AS "v0", ...
/// FROM "t" AS "a" WHERE "a"."tenant_id" = $1::int8 AND <rows>) AS "zn$c" WHERE "zn$a"."tenant_id"
/// = $1::int8 AND "zn$a"."id" = "zn$c"."id" AND ("zn$a"."f1", ...) IS DISTINCT FROM ("zn$c"."v0",
/// ...) RETURNING "zn$a"."id"`, where `"a"` is `from.alias`.
///
/// The self-join on the primary key reads each row once. A later column that reads an earlier one
/// inlines the earlier expression, which is then evaluated again for it (its cost is for the C4
/// benchmarks to measure). Rows whose values do not change are not written: no dead tuple, no row
/// lock. `version`, `updated_at` and `updated_by` are left alone.
///
/// The caller locks the owner rows first (in the same transaction, before the child writes):
/// under READ COMMITTED two transactions recomputing one owner after each wrote a child would each
/// miss the other's child and one sum would be lost.
///
/// # Errors
/// `ZN-S302` no column to set, `ZN-S304` a column twice or an alias shadowed, `ZN-S305` a system
/// column, `ZN-S306`, `ZN-S308`, `ZN-S309`, `ZN-S311`, `ZN-S312`, `ZN-S313`.
pub fn recompute(q: &Recompute) -> Result<Statement, RenderError> {
    if q.set.is_empty() {
        return Err(RenderError::Empty("recompute columns"));
    }
    let names: Vec<Ident> = q.set.iter().map(|(c, _)| c.clone()).collect();
    check_columns(&names)?;
    let s = Subst::new(&q.from.alias, &[], &[], &q.set, true);
    expr::check(&q.set, &s, true)?;
    let mut w = Writer::new(q.tenant.0);
    w.push("UPDATE ");
    w.ident(&q.from.table);
    w.push(" AS ");
    w.push(RECOMPUTED);
    for (i, (c, _)) in q.set.iter().enumerate() {
        w.push(if i == 0 { " SET " } else { ", " });
        w.ident(c);
        w.push(" = ");
        computed_value(&mut w, i);
    }
    w.enter(&q.from.alias)?;
    w.push(" FROM (SELECT ");
    w.ident(&q.from.alias);
    w.push(".\"id\"");
    for (i, (_, e)) in q.set.iter().enumerate() {
        w.push(", ");
        expr(&mut w, e, &s, i)?;
        w.push(" AS \"v");
        w.push(&i.to_string());
        w.push("\"");
    }
    from_where(&mut w, &q.from.table, &q.from.alias, false);
    and_filter(&mut w, &q.rows)?;
    w.leave();
    w.push(") AS \"zn$c\" WHERE ");
    w.push(RECOMPUTED);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.push(RECOMPUTED);
    w.push(".\"id\" = \"zn$c\".\"id\" AND (");
    for (i, (c, _)) in q.set.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        w.push(RECOMPUTED);
        w.push(".");
        w.ident(c);
    }
    w.push(") IS DISTINCT FROM (");
    for i in 0..q.set.len() {
        if i > 0 {
            w.push(", ");
        }
        computed_value(&mut w, i);
    }
    w.push(") RETURNING ");
    w.push(RECOMPUTED);
    w.push(".\"id\"");
    w.finish()
}

/// `"zn$c"."v<i>"`: the new value of a recompute's column `i`.
fn computed_value(w: &mut Writer, i: usize) {
    w.push("\"zn$c\".\"v");
    w.push(&i.to_string());
    w.push("\"");
}

// Here while the connection-lane work owns `db/tx.rs`; it moves to the end of the `Tx` impl there
// once that has merged.
impl Tx {
    /// Runs a [`Recompute`] ([`recompute`]); returns the ids of the rows whose values changed.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S322` when a returned id is not an integer.
    pub async fn recompute(&self, q: &Recompute) -> Result<Vec<i64>, DbError> {
        returned_ids(&self.rows(q.tenant, recompute(q)).await?)
    }
}

/// The ids a [`Recompute`] returns, one per row.
pub(crate) fn returned_ids(rows: &[Row]) -> Result<Vec<i64>, DbError> {
    rows.iter()
        .map(|r| match r.as_slice() {
            [Some(Value::Int(id))] => Ok(*id),
            _ => Err(DbError::Decode(
                "a recompute returned a row that is not one integer id".to_owned(),
            )),
        })
        .collect()
}

#[cfg(test)]
mod tests;

// Appended: a wave's verdicts and locks (C4a).
mod guard;
pub use guard::{guard, keep_links, lock};

impl Tx {
    /// Runs a [`crate::query::KeepLinks`] ([`keep_links`]); returns how many links it removed.
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn keep_links(&self, q: &crate::query::KeepLinks) -> Result<u64, DbError> {
        self.count(q.tenant, keep_links(q)).await
    }
}

// Appended: unique conflicts per row (idempotency).
mod collisions;
pub use collisions::collisions;

// Appended: links of many records in one statement (SV-1).
mod links;
pub use links::{MAX_LINK_PAIRS, insert_links};

// ── Locks that never wait (the write path's runs, docs/decisions.md 2.3 "Writes in runs") ──

/// Whether a select locks the rows it returns, and whether it waits for rows another transaction
/// holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lock {
    None,
    Wait,
    Skip,
    /// [`Lock::Skip`] in the mode a `DELETE` needs (`FOR UPDATE`).
    SkipAll,
}

/// [`select_for_update`] that never waits: a row another transaction holds locked is left out
/// (`FOR NO KEY UPDATE OF <alias> SKIP LOCKED`), so the caller sees every row it could lock at once
/// and can tell a missing one from one taken. Rows it returns match the filter and stay locked until
/// the transaction ends. Key-share locks (a foreign key check of an insert) take no row out.
///
/// # Errors
/// As [`select`].
pub fn select_for_update_skip_locked(q: &Select) -> Result<Statement, RenderError> {
    select_in(q, false, Lock::Skip)
}

// ── The bind limit of a write run's update (docs/decisions.md 2.3 "Writes in runs") ──

/// The most rows an [`update`] with `q`'s table, columns, computed columns and filter binds within
/// [`MAX_PARAMS`] when every value of every row is bound: each row binds its id and one value per
/// column, the rest (the tenant, the filter's values, the formulas') once. A NULL value binds
/// nothing, so rows holding NULLs bind fewer and fit too. A caller with more rows splits them. The
/// rows of `q` are not counted; its first one shapes the statement measured.
///
/// # Errors
/// `ZN-S302` no rows, and the errors of [`update`] for `q`'s first row alone.
pub fn update_rows_max(q: &Update) -> Result<usize, RenderError> {
    let Some((id, first)) = q.rows.first() else {
        return Err(RenderError::Empty("update rows"));
    };
    let one = Update {
        rows: vec![(*id, first.clone())],
        ..q.clone()
    };
    let bound = update(&one)?.params.len();
    let per_row = 1 + first.iter().filter(|v| v.is_some()).count();
    let fixed = bound.saturating_sub(per_row);
    Ok(MAX_PARAMS.saturating_sub(fixed) / (1 + q.columns.len()))
}

// ── The lock mode of a read that never waits (docs/decisions.md 2.3 "Writes in runs") ──

/// [`select_for_update_skip_locked`] in the row lock mode `lock`: `FOR NO KEY UPDATE` for rows the
/// caller will update, `FOR UPDATE` for rows it will delete. A row another transaction holds in a
/// conflicting mode is left out; with [`RowLock::Update`] that includes a row a concurrent insert
/// holds `FOR KEY SHARE` (the foreign key check of a row pointing at it), which a `DELETE` would
/// wait for.
///
/// # Errors
/// As [`select`].
pub fn select_skip_locked(q: &Select, lock: RowLock) -> Result<Statement, RenderError> {
    select_in(
        q,
        false,
        match lock {
            RowLock::NoKeyUpdate => Lock::Skip,
            RowLock::Update => Lock::SkipAll,
        },
    )
}

// ── An update's old values (docs/decisions.md 3.1, build step 1) ──

/// The output alias of an update's old values ([`update`]).
const OLD: &str = "\"zn$old\"";

/// ` RETURNING WITH (OLD AS "zn$old") "zn$old"."id", "zn$old"."c", ...`, or nothing for no columns.
fn returning_old(w: &mut Writer, old: &[Ident]) -> Result<(), RenderError> {
    if old.is_empty() {
        return Ok(());
    }
    let mut seen = std::collections::BTreeSet::new();
    if let Some(twice) = old.iter().find(|c| !seen.insert(c.as_str())) {
        return Err(RenderError::DuplicateName(twice.as_str().to_owned()));
    }
    w.push(" RETURNING WITH (OLD AS ");
    w.push(OLD);
    w.push(") ");
    w.push(OLD);
    w.push(".\"id\"");
    for c in old {
        w.push(", ");
        w.push(OLD);
        w.push(".");
        w.ident(c);
    }
    Ok(())
}

// ── Counter bumps (docs/decisions.md 7.7 "Ending sessions") ──
mod bump;
pub use bump::bump;

// ── What a delete reaches (docs/decisions.md 2.2 "On the write path, as built") ──
mod reach;
pub use reach::{ReachCursor, close_reach, declare_reach, fetch_reach};
// Appended: the lock before a delete's walk (#741).
pub use reach::{Tally, lock_reach};

// Appended: the first failing written row of each caller check (docs/decisions.md 2.2 "Caller checks").
mod failing;
pub use failing::failing;
pub(crate) use failing::failing_rows;

// ── Local times and, with VK2, date buckets (docs/decisions.md 7.1, #810) ──
mod bucket;

// ── The grouped records read (docs/decisions.md 4.2 part 3, #602) ──
mod grouped;
pub use grouped::{
    GATED_NULL_TERMS, LATERAL_SHARE, grouped_read, guarded_grouped_read, scoped_grouped_read,
};

// ── Money: the write check in inserts and updates (docs/decisions.md 7.20 part 4) ──
mod money;
pub use money::recut_page;

/// `"zn$rows"."<c>"`: the new value of a column.
fn rows_col(w: &mut Writer, c: &Ident) {
    w.push(ROWS);
    w.push(".");
    w.ident(c);
}

/// What the currency column of fit `f` reads in an insert: the new value, or NULL when the insert
/// does not write it or it is NULL in every row (an inserted row has nothing stored).
fn insert_currency(q: &Insert, kinds: &[Option<Kind>], f: &Fit) -> money::Cell {
    match q.columns.iter().position(|c| *c == f.currency) {
        Some(i) if kinds[i].is_some() => money::Cell::Rows,
        _ => money::Cell::Null,
    }
}

/// What the currency column of fit `f` reads in an update: the new value when the update writes
/// it (NULL when it is NULL in every row), else the stored one.
fn update_currency(q: &Update, kinds: &[Option<Kind>], f: &Fit) -> money::Cell {
    match q.columns.iter().position(|c| *c == f.currency) {
        Some(i) if kinds[i].is_some() => money::Cell::Rows,
        Some(_) => money::Cell::Null,
        None => money::Cell::Stored,
    }
}

/// `, "f" = <formula>` for each computed column of an update, through the fit when it is money.
fn update_computed(
    w: &mut Writer,
    q: &Update,
    kinds: &[Option<Kind>],
    s: &Subst,
) -> Result<(), RenderError> {
    for (i, (c, e)) in q.computed.iter().enumerate() {
        w.push(", ");
        w.ident(c);
        w.push(" = ");
        if let Some(f) = money::fit_of(&q.money, c) {
            let cell = update_currency(q, kinds, f);
            money::fit(w, f, |w| expr(w, e, s, i), cell, Some(&q.from.alias), ROWS)?;
        } else {
            expr(w, e, s, i)?;
        }
    }
    Ok(())
}

/// `, "c" = zn_money_fit("<alias>"."c", <decimals of the new currency>, <at>)` for each money
/// column an update leaves out whose currency column it writes: the re-fit to the new currency.
fn refit(w: &mut Writer, q: &Update, kinds: &[Option<Kind>]) -> Result<(), RenderError> {
    for f in q.money.iter().filter(|f| {
        !q.columns.contains(&f.column)
            && !q.computed.iter().any(|(c, _)| *c == f.column)
            && q.columns.contains(&f.currency)
    }) {
        w.push(", ");
        w.ident(&f.column);
        w.push(" = ");
        let cell = update_currency(q, kinds, f);
        let stored = Col {
            alias: q.from.alias.clone(),
            column: f.column.clone(),
        };
        money::fit(w, f, |w| w.col(&stored), cell, Some(&q.from.alias), ROWS)?;
    }
    Ok(())
}

// ── Rows removed by a key column (docs/decisions.md 2.2 "Removing users", #833 step 3) ──

/// The [`crate::query::DeleteKeyed`] statement: `DELETE FROM <table> AS <alias> WHERE
/// <alias>."tenant_id" = $1::int8 AND <alias>.<key> = ANY($2::int8[]) RETURNING <alias>.<key>`, the
/// keys sorted and without repeats in one array parameter.
///
/// # Errors
/// `ZN-S302` no key.
pub fn delete_keyed(q: &crate::query::DeleteKeyed) -> Result<Statement, RenderError> {
    if q.keys.is_empty() {
        return Err(RenderError::Empty("keyed delete keys"));
    }
    let mut keys = q.keys.clone();
    keys.sort_unstable();
    keys.dedup();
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
    w.push(".");
    w.ident(&q.key);
    w.push(" = ANY(");
    w.bound(Value::Text(id_array_text(&keys)), "int8", "[])");
    w.push(" RETURNING ");
    w.ident(&q.from.alias);
    w.push(".");
    w.ident(&q.key);
    w.finish()
}

// Appended: delete jobs inside a read, the hiding term, the `ZN-H446` probe and the overlay (#833).
mod cascade;
pub use cascade::{overlay_select, reliance};

// Appended: bulk inserts (docs/decisions.md 7.26 part 6).
mod bulk;
pub use bulk::bulk_insert;

// Appended: the readable ones of listed ids of several tables (#955).
mod listed;
pub use listed::listed;
pub(crate) use listed::listed_rows;

// Appended: columns shown on some rows only (#1080).
mod masks;
use masks::Masked;
