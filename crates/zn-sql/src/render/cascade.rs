//! Delete jobs inside a read (docs/decisions.md 2.2 "Deletes too big for one request", part 3b):
//! the hiding term `Visibility::Without(job)` and the `ZN-H446` probe ([`crate::query::CascadeTerm`],
//! composed into any condition), and the check pass's overlay read ([`overlay_select`]).
//!
//! Every probe reads a key prefix of a job table on the enclosing row's own columns and adds no
//! statement. The job states are constants written into the text as literals, never bound: the
//! planner proves a partial index's predicate (`zn_cascade__live__ix`, `state IN (...)`) only
//! from literals. The probes' aliases hold `$`, which no [`crate::Ident`] can, so they never meet
//! a caller's alias; each probe is its own subquery, so two of one statement never meet either.
//!
//! A correlated probe is a scalar subquery, `(SELECT 1 ... LIMIT 1) IS [NOT] NULL`, never
//! `EXISTS`: under an `OR` Postgres may run an `EXISTS` as a hashed subplan that reads every row
//! of the tenant's prefix once (every value row of a finished job beside the one probed, the
//! hole the design's index rule closes), while a scalar subquery stays one index probe per row.
//! The gates are uncorrelated `EXISTS`, run once per statement.

use super::cond::and_filter;
use super::writer::{TENANT, Writer};
use crate::cascade::{HIDING, JOB_TABLE, PHASE, VALUE_TABLE, WORK_TABLE};
use crate::ddl::ColumnType;
use crate::error::RenderError;
use crate::ident::Ident;
use crate::query::{
    CascadeTerm, Col, Cond, Jobs, NotRelied, Overlay, OverlaySelect, Reliance, RelianceRow,
    Statement, Value, Without,
};

/// The work table inside a hiding probe.
const WORK: &str = "\"zn$w\"";
/// The job table joined to a probe's row.
const JOB: &str = "\"zn$j\"";
/// The job table inside a gate.
const GATE: &str = "\"zn$g\"";
/// The value table inside the `ZN-H446` probe.
const VALUE: &str = "\"zn$v\"";
/// The value row joined to an overlay read's rows (a lateral subquery).
const OVERLAY: &str = "\"zn$o\"";
/// The value table inside that subquery.
const INNER: &str = "\"zn$x\"";

/// Renders a delete job term ([`Cond::Cascade`]).
pub(crate) fn term(w: &mut Writer, t: &CascadeTerm) -> Result<(), RenderError> {
    match t {
        CascadeTerm::Without(x) => without(w, x),
        CascadeTerm::NotRelied(p) => not_relied(w, p),
    }
}

/// `('a', 'b')`: constant states as SQL literals. Every state is lowercase ASCII letters (a test
/// over every list proves it), so writing them into the text cannot inject anything.
fn literals(w: &mut Writer, states: &[&str]) {
    w.push("(");
    for (i, s) in states.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        w.push("'");
        w.push(s);
        w.push("'");
    }
    w.push(")");
}

/// `EXISTS (a job of the tenant in one of states)`: uncorrelated, so Postgres evaluates it once
/// per statement (an init plan) over the job table's partial live index.
fn gate(w: &mut Writer, states: &[&str]) {
    w.push("EXISTS (SELECT FROM \"");
    w.push(JOB_TABLE);
    w.push("\" AS ");
    w.push(GATE);
    w.push(" WHERE ");
    w.push(GATE);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.push(GATE);
    w.push(".\"state\" IN ");
    literals(w, states);
    w.push(")");
}

/// `(the job <alias>."job" names is in one of states) IS NOT NULL`: one primary key probe.
fn job_in(w: &mut Writer, alias: &str, states: &[&str]) {
    w.push("(SELECT 1 FROM \"");
    w.push(JOB_TABLE);
    w.push("\" AS ");
    w.push(JOB);
    w.push(" WHERE ");
    w.push(JOB);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.push(JOB);
    w.push(".\"id\" = ");
    w.push(alias);
    w.push(".\"job\" AND ");
    w.push(JOB);
    w.push(".\"state\" IN ");
    literals(w, states);
    w.push(" LIMIT 1) IS NOT NULL");
}

/// Job ids start at 1 (an identity column), so a lower one is the caller's bug.
fn job_id(job: i64) -> Result<(), RenderError> {
    if job < 1 {
        return Err(RenderError::Overlay("a job id below 1"));
    }
    Ok(())
}

/// `(NOT <gate> OR (<probe> IS NULL AND ...))`, the gate only for [`Jobs::Hiding`]: a job's own
/// term knows its job exists. A probe per named column, the row's own id first.
fn without(w: &mut Writer, x: &Without) -> Result<(), RenderError> {
    if x.row.is_none() && x.refs.is_empty() {
        return Err(RenderError::Overlay("a hiding term that names no column"));
    }
    if let Jobs::One(job) = x.jobs {
        job_id(job)?;
    }
    w.push("(");
    if x.jobs == Jobs::Hiding {
        w.push("NOT ");
        gate(w, &HIDING);
        w.push(" OR ");
    }
    w.push("(");
    let probes = x
        .row
        .iter()
        .map(|(table, id)| (table, id))
        .chain(x.refs.iter().map(|(col, table)| (table, col)));
    for (i, (table, col)) in probes.enumerate() {
        if i > 0 {
            w.push(" AND ");
        }
        work_probe(w, table, col, x.jobs)?;
        w.push(" IS NULL");
    }
    w.push("))");
    Ok(())
}

/// `(SELECT 1 FROM <a work row of jobs naming the record <col> of <table>> LIMIT 1)`, for the
/// caller to test for null: the work table's primary key
/// `(tenant_id, model, id, job)`, all four columns for one job, its prefix and the job's state for
/// [`Jobs::Hiding`].
fn work_probe(w: &mut Writer, table: &Ident, col: &Col, jobs: Jobs) -> Result<(), RenderError> {
    w.push("(SELECT 1 FROM \"");
    w.push(WORK_TABLE);
    w.push("\" AS ");
    w.push(WORK);
    w.push(" WHERE ");
    w.push(WORK);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.push(WORK);
    w.push(".\"model\" = ");
    w.value(&Value::Text(table.as_str().to_owned()));
    w.push(" AND ");
    w.push(WORK);
    w.push(".\"id\" = ");
    w.col(col)?;
    w.push(" AND ");
    match jobs {
        Jobs::One(job) => {
            w.push(WORK);
            w.push(".\"job\" = ");
            w.value(&Value::Int(job));
        }
        Jobs::Hiding => job_in(w, WORK, &HIDING),
    }
    w.push(" LIMIT 1)");
    Ok(())
}

/// `(NOT <gate> OR <the value probe> IS NULL)`: no job in the phase but `own_job` holds a value of
/// the row ([`value_probe`]).
fn not_relied(w: &mut Writer, p: &NotRelied) -> Result<(), RenderError> {
    w.push("(NOT ");
    gate(w, &PHASE);
    w.push(" OR ");
    value_probe(w, (&p.table, &p.id), p.own_job, "1")?;
    w.push(" IS NULL)");
    Ok(())
}

/// `(SELECT <pick> FROM <a value row of the record held by another job in the phase> LIMIT 1)`:
/// the value table's primary key prefix `(tenant_id, model, id)`, then the job's state by its key.
/// The one text of the `ZN-H446` probe, for [`not_relied`] (`pick` 1) and [`reliance`] (the job).
fn value_probe(
    w: &mut Writer,
    (table, id): (&Ident, &Col),
    own_job: Option<i64>,
    pick: &str,
) -> Result<(), RenderError> {
    if let Some(job) = own_job {
        job_id(job)?;
    }
    w.push("(SELECT ");
    if pick == "1" {
        w.push("1");
    } else {
        w.push(VALUE);
        w.push(".\"");
        w.push(pick);
        w.push("\"");
    }
    w.push(" FROM \"");
    w.push(VALUE_TABLE);
    w.push("\" AS ");
    w.push(VALUE);
    w.push(" WHERE ");
    w.push(VALUE);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.push(VALUE);
    w.push(".\"model\" = ");
    w.value(&Value::Text(table.as_str().to_owned()));
    w.push(" AND ");
    w.push(VALUE);
    w.push(".\"id\" = ");
    w.col(id)?;
    if let Some(job) = own_job {
        w.push(" AND ");
        w.push(VALUE);
        w.push(".\"job\" <> ");
        w.value(&Value::Int(job));
    }
    w.push(" AND ");
    job_in(w, VALUE, &PHASE);
    w.push(" LIMIT 1)");
    Ok(())
}

/// The cast an overlaid column's text reads back with, the column's own type (a `numeric` with its
/// precision and scale, so a value reads back at the column's scale as the live column does);
/// `None` for a type the overlay cannot hold (`jsonb` reads its wrapped value instead, see
/// [`overlay_select`]).
fn cast(ty: ColumnType) -> Option<String> {
    let plain = match ty {
        ColumnType::Numeric(Some((precision, scale))) => {
            return Some(format!("numeric({precision},{scale})"));
        }
        ColumnType::Text => "text",
        ColumnType::Boolean => "boolean",
        ColumnType::Bigint => "int8",
        ColumnType::Numeric(None) => "numeric",
        ColumnType::Date => "date",
        ColumnType::Timestamptz => "timestamptz",
        ColumnType::Jsonb => "jsonb",
        ColumnType::Bytea | ColumnType::Int4Array => return None,
    };
    Some(plain.to_owned())
}

/// Whether `c` reads one of `overlaid` on `alias`, at any depth.
fn reads(c: &Cond, alias: &Ident, overlaid: &[(Ident, ColumnType)]) -> bool {
    let hit = |col: &Col| col.alias == *alias && overlaid.iter().any(|(o, _)| *o == col.column);
    match c {
        Cond::True | Cond::False => false,
        Cond::Cmp { col, .. }
        | Cond::Local { col, .. }
        | Cond::In { col, .. }
        | Cond::IsNull { col, .. }
        | Cond::Like { col, .. } => hit(col),
        Cond::Row { terms, .. } => terms.iter().any(|(col, _)| hit(col)),
        Cond::RowIn { cols, .. } => cols.iter().any(hit),
        Cond::And(parts) | Cond::Or(parts) => parts.iter().any(|p| reads(p, alias, overlaid)),
        Cond::Not(inner) => reads(inner, alias, overlaid),
        Cond::Exists(e) => {
            e.join.iter().any(|(a, b)| hit(a) || hit(b)) || reads(&e.filter, alias, overlaid)
        }
        Cond::Cascade(t) => t.cols().into_iter().any(hit),
    }
}

/// Refuses an overlay out of shape (`ZN-S398`), before anything is written.
fn shape(q: &OverlaySelect) -> Result<(), RenderError> {
    let (s, o): (&crate::query::Select, &Overlay) = (&q.select, &q.overlay);
    job_id(o.job)?;
    if o.columns.is_empty() {
        return Err(RenderError::Overlay("no column to overlay"));
    }
    for (i, (column, ty)) in o.columns.iter().enumerate() {
        if o.columns[..i].iter().any(|(c, _)| c == column) {
            return Err(RenderError::Overlay("a column overlaid twice"));
        }
        if matches!(column.as_str(), "id" | "tenant_id") {
            return Err(RenderError::Overlay("a key column overlaid"));
        }
        if cast(*ty).is_none() {
            return Err(RenderError::Overlay("a type the overlay cannot hold"));
        }
        if !s
            .columns
            .iter()
            .any(|c| c.alias == s.from.alias && c.column == *column)
        {
            return Err(RenderError::Overlay(
                "an overlaid column the select does not read",
            ));
        }
    }
    let alias = &s.from.alias;
    if reads(&s.filter, alias, &o.columns)
        || s.order
            .iter()
            .any(|by| by.col.alias == *alias && o.columns.iter().any(|(c, _)| *c == by.col.column))
    {
        return Err(RenderError::Overlay(
            "a filter or order on an overlaid column",
        ));
    }
    Ok(())
}

/// `CASE WHEN "zn$o"."vals" ? $k THEN ("zn$o"."vals" ->> $k)::<cast> ELSE <col> END`; for `jsonb`
/// the wrapped value, `nullif("zn$o"."vals" -> $k, 'null'::jsonb) -> 0`: SQL `NULL` is the bare
/// JSON `null` the encoding writes for it (`nullif` makes it `NULL`; `-> 0` of a bare scalar
/// would answer the scalar itself), and a JSON `null` value is `[null]`, whose element 0 is JSON
/// `null`, so the two stay apart ([`crate::cascade::encode`]).
fn overlaid(w: &mut Writer, col: &Col, ty: ColumnType) -> Result<(), RenderError> {
    // The column's key, bound once and written at both of its uses.
    let key = w.param(Value::Text(col.column.as_str().to_owned()));
    w.push("CASE WHEN ");
    w.push(OVERLAY);
    w.push(".\"vals\" ? ");
    w.placeholder(key, "text");
    w.push(" THEN ");
    if ty == ColumnType::Jsonb {
        w.push("nullif(");
    } else {
        w.push("(");
    }
    w.push(OVERLAY);
    if ty == ColumnType::Jsonb {
        w.push(".\"vals\" -> ");
        w.placeholder(key, "text");
        w.push(", 'null'::jsonb) -> 0");
    } else {
        w.push(".\"vals\" ->> ");
        w.placeholder(key, "text");
        w.push(")::");
        let cast = cast(ty).ok_or(RenderError::Overlay("a type the overlay cannot hold"))?;
        w.push(&cast);
    }
    w.push(" ELSE ");
    w.col(col)?;
    w.push(" END");
    Ok(())
}

/// A plain `SELECT`, for use inside a transaction that set the tenant, whose root table reads the
/// overlay's columns through the job's check-pass values: `LEFT JOIN LATERAL` a `LIMIT 1` read of
/// `zn_cascade_value` on all four columns of its key `(tenant_id, model, id, job)` (the primary key
/// or the job's index `(tenant_id, job, model, id)`, one row either way), one probe per loaded row,
/// composed into the read. Columns
/// of other aliases, the filter, order and limit render as [`super::select`] renders them.
///
/// # Errors
/// `ZN-S398` for an overlay out of shape (see [`Overlay`]); otherwise as [`super::select`].
pub fn overlay_select(q: &OverlaySelect) -> Result<Statement, RenderError> {
    let (s, o) = (&q.select, &q.overlay);
    super::check_limit(s.limit)?;
    if s.columns.is_empty() {
        return Err(RenderError::Empty("select columns"));
    }
    shape(q)?;
    let mut w = Writer::for_read(s.tenant.0);
    w.enter(&s.from.alias)?;
    w.push("SELECT ");
    for (i, c) in s.columns.iter().enumerate() {
        if i > 0 {
            w.push(", ");
        }
        let ty = (c.alias == s.from.alias)
            .then(|| o.columns.iter().find(|(name, _)| *name == c.column))
            .flatten();
        match ty {
            Some((_, ty)) => overlaid(&mut w, c, *ty)?,
            None => w.col(c)?,
        }
    }
    w.push(" FROM ");
    w.ident(&s.from.table);
    w.push(" AS ");
    w.ident(&s.from.alias);
    // A lateral subquery with `LIMIT 1`, so the value row is one probe per loaded row: a plain
    // join may take the job's rows of the model by an index prefix and match the id as a join
    // filter, reading every value row of the job for each row (seen with few rows in the stats).
    w.push(" LEFT JOIN LATERAL (SELECT ");
    w.push(INNER);
    w.push(".\"vals\" FROM \"");
    w.push(VALUE_TABLE);
    w.push("\" AS ");
    w.push(INNER);
    w.push(" WHERE ");
    w.push(INNER);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.push(INNER);
    w.push(".\"model\" = ");
    w.value(&Value::Text(s.from.table.as_str().to_owned()));
    w.push(" AND ");
    w.push(INNER);
    w.push(".\"id\" = ");
    w.ident(&s.from.alias);
    w.push(".\"id\" AND ");
    w.push(INNER);
    w.push(".\"job\" = ");
    w.value(&Value::Int(o.job));
    w.push(" LIMIT 1) AS ");
    w.push(OVERLAY);
    w.push(" ON TRUE");
    w.push(" WHERE ");
    w.tenant_filter(&s.from.alias);
    and_filter(&mut w, &s.filter)?;
    super::order(&mut w, &s.order)?;
    super::limit_offset(&mut w, s.limit, s.offset, false);
    w.finish()
}

impl crate::db::Tx {
    /// Reads inside the transaction through a delete job's overlay ([`overlay_select`]): the job's
    /// own check-pass loads. One statement, as [`crate::db::Tx::select`].
    ///
    /// # Errors
    /// `ZN-S398` for an overlay out of shape; otherwise as [`crate::db::Tx::select`].
    pub async fn overlay_select(
        &self,
        q: &OverlaySelect,
    ) -> Result<Vec<crate::Row>, crate::DbError> {
        self.rows(q.select.tenant, overlay_select(q)).await
    }
}

// ── which rows a job relies on (#833 step 4) ──

/// `SELECT t."id", CASE WHEN <gate> THEN <the value probe's job> END[, <columns>] FROM <table> AS t
/// WHERE t."tenant_id" = $1 AND t."id" = ANY($ids) AND <filter> ORDER BY t."id"` ([`Reliance`]): the
/// [`not_relied`] probe's own text, answering the job instead of testing for none. With no job
/// in the phase the gate (one init plan) answers false and no row is probed.
///
/// # Errors
/// `ZN-S302` for no ids, `ZN-S314` for more than [`super::MAX_ROW_IN_ROWS`], `ZN-S398` for a
/// job id below 1; otherwise as the filter renders.
pub fn reliance(q: &Reliance) -> Result<Statement, RenderError> {
    if q.ids.is_empty() {
        return Err(RenderError::Empty("reliance ids"));
    }
    if q.ids.len() > super::MAX_ROW_IN_ROWS {
        return Err(RenderError::TooManyRows {
            got: q.ids.len(),
            max: super::MAX_ROW_IN_ROWS,
        });
    }
    let alias = &q.from.alias;
    let id = Col {
        alias: alias.clone(),
        column: Ident::id(),
    };
    let mut w = Writer::for_read(q.tenant.0);
    w.enter(alias)?;
    w.push("SELECT ");
    w.col(&id)?;
    w.push(", CASE WHEN ");
    gate(&mut w, &PHASE);
    w.push(" THEN ");
    value_probe(&mut w, (&q.from.table, &id), q.own_job, "job")?;
    w.push(" END");
    for c in &q.columns {
        w.push(", ");
        w.col(c)?;
    }
    w.push(" FROM ");
    w.ident(&q.from.table);
    w.push(" AS ");
    w.ident(alias);
    w.push(" WHERE ");
    w.tenant_filter(alias);
    let ids = Cond::In {
        col: id.clone(),
        values: q.ids.iter().map(|i| Value::Int(*i)).collect(),
        negated: false,
    };
    and_filter(&mut w, &ids)?;
    and_filter(&mut w, &q.filter)?;
    w.push(" ORDER BY ");
    w.col(&id)?;
    w.finish()
}

impl crate::db::Tx {
    /// Which of `q.ids` a delete job relies on ([`reliance`]), each with the job or none and its
    /// columns, in id order; the ids the filter leaves out (or gone) are not answered. One
    /// statement; none for no ids.
    ///
    /// # Errors
    /// As [`reliance`] renders; otherwise as [`crate::db::Tx::select`]; `ZN-S322` for a row of
    /// another shape.
    pub async fn reliance(&self, q: &Reliance) -> Result<Vec<RelianceRow>, crate::DbError> {
        if q.ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = self.rows(q.tenant, reliance(q)).await?;
        rows.into_iter()
            .map(|mut row| {
                let values = row.split_off(2.min(row.len()));
                let (id, job) = match row.as_slice() {
                    [Some(Value::Int(id)), None] => (*id, None),
                    [Some(Value::Int(id)), Some(Value::Int(job))] => (*id, Some(*job)),
                    _ => {
                        return Err(crate::DbError::Decode(
                            "a reliance row does not start with an id and a job".to_owned(),
                        ));
                    }
                };
                Ok(RelianceRow { id, job, values })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
