//! The one statement of a bulk insert page ([`crate::bulk::Bulk`], docs/decisions.md 7.26 part 6,
//! "As built (DD3)"): per model a `MERGE` over `unnest(<one array per column>) WITH ORDINALITY`
//! inside one data-modifying `WITH`, a child joining its parent's CTE by position, each model's id
//! runs computed from what it returned and, on request, written into a runs table, all in one
//! statement. The shape is in `crate::bulk`'s module doc.

use std::fmt::Write as _;

use super::writer::{TENANT, Writer};
use super::{INSERT_ORDER, ROWS, check_columns, formulas, insert_columns, money, source_values};
use crate::bulk::{Bulk, BulkModel, Kind, MAX_PAGE_BYTES, RunsInto};
use crate::error::RenderError;
use crate::ident::Ident;
use crate::param::id_array_text;
use crate::query::{Statement, Value};

/// The unnest's alias: the arrays' raw columns, before the fills and guards make the cells.
const RAW: &str = "\"zn$u\"";
/// The parent's CTE, joined by position.
const PARENT: &str = "\"zn$p\"";

/// The statement of `q`: `$1` the tenant, then per model its arrays (one per column, one `bool[]`
/// per filled or guarded column, the parent positions), its guards' targets, its runs sink's keys
/// and first item. The text depends only on the shape: the same for 1 row and 50,000.
///
/// # Errors
/// `ZN-S302` no model, a root without rows, or a model with neither a column nor a parent;
/// `ZN-S303` a row or a kinds list of another width; `ZN-S304`, `ZN-S305`; `ZN-S306` more
/// parameters than the protocol allows (columns times models, never rows); `ZN-S308` a value of
/// another kind than its column's; `ZN-S318` a parent or a model out of shape; `ZN-S319` the page's
/// parameters above [`crate::bulk::MAX_PAGE_BYTES`]; `ZN-S350` a fill out of shape or of a column not
/// declared a date, `ZN-S317` a guard out of shape; the formula and money refusals of
/// [`super::insert`].
pub fn bulk_insert(q: &Bulk) -> Result<Statement, RenderError> {
    bulk_insert_within(q, MAX_PAGE_BYTES)
}

/// [`bulk_insert`] with parameters of at most `max_bytes` in all ([`bind_bytes`]): the tests reach
/// `ZN-S319` without allocating a message's worth.
pub(crate) fn bulk_insert_within(q: &Bulk, max_bytes: usize) -> Result<Statement, RenderError> {
    let Some(root) = q.models.first() else {
        return Err(RenderError::Empty("bulk models"));
    };
    if root.insert.rows.is_empty() {
        return Err(RenderError::Empty("bulk root rows"));
    }
    let mut w = Writer::new(q.tenant.0);
    w.push("WITH ");
    for (k, m) in q.models.iter().enumerate() {
        if k > 0 {
            w.push(", ");
        }
        model(&mut w, q, k, m)?;
    }
    for (k, m) in q.models.iter().enumerate() {
        w.push(", ");
        runs(&mut w, k);
        if let Some(sink) = &m.runs {
            w.push(", ");
            runs_into(&mut w, k, sink)?;
        }
    }
    for k in 0..q.models.len() {
        w.push(if k == 0 {
            " SELECT "
        } else {
            " UNION ALL SELECT "
        });
        w.push("\"m\", \"first\", \"first_id\", \"length\" FROM ");
        cte(&mut w, "r", k);
    }
    w.push(" ORDER BY 1, 2");
    let statement = w.finish()?;
    // One running total over every parameter of every model, the tenant and the sinks' keys too:
    // Postgres bounds the whole message, not each array.
    let bytes = bind_bytes(&statement.params);
    if bytes > max_bytes {
        return Err(RenderError::PageTooLarge {
            bytes,
            max: max_bytes,
        });
    }
    Ok(statement)
}

/// `"zn$<tag><k>"`.
fn cte(w: &mut Writer, tag: &str, k: usize) {
    w.push("\"zn$");
    w.push(tag);
    w.push(&k.to_string());
    w.push("\"");
}

/// The shape checks of model `k`: its tenant, no `returning`, its columns, widths, kinds and
/// parent.
fn check(q: &Bulk, k: usize, m: &BulkModel) -> Result<(), RenderError> {
    let ins = &m.insert;
    let bad = |row, why| RenderError::BulkParent { model: k, row, why };
    if ins.tenant != q.tenant {
        return Err(bad(0, "a model of another tenant than the page's"));
    }
    if !ins.returning.is_empty() {
        return Err(bad(0, "returning given: the statement answers id runs"));
    }
    check_columns(&ins.columns)?;
    if m.kinds.len() != ins.columns.len() {
        return Err(RenderError::RowWidth {
            row: 0,
            expected: ins.columns.len(),
            got: m.kinds.len(),
        });
    }
    if ins.columns.is_empty() && m.parent.is_none() {
        return Err(RenderError::Empty("bulk model columns"));
    }
    for (n, row) in ins.rows.iter().enumerate() {
        if row.len() != ins.columns.len() {
            return Err(RenderError::RowWidth {
                row: n,
                expected: ins.columns.len(),
                got: row.len(),
            });
        }
        for ((v, kind), c) in row.iter().zip(&m.kinds).zip(&ins.columns) {
            if v.as_ref().is_some_and(|v| Kind::of(v) != *kind) {
                return Err(RenderError::MixedKinds(format!(
                    "bulk model {k}, column {}",
                    c.as_str()
                )));
            }
        }
    }
    let Some(p) = &m.parent else {
        return Ok(());
    };
    if p.model >= k {
        return Err(bad(0, "a parent that is not an earlier model"));
    }
    if p.positions.len() != ins.rows.len() {
        return Err(bad(0, "parent positions not one per row"));
    }
    if ins.columns.contains(&p.column) || ins.computed.iter().any(|(c, _)| *c == p.column) {
        return Err(bad(0, "the parent column also written by the insert"));
    }
    check_columns(std::slice::from_ref(&p.column))?;
    let parents = q.models[p.model].insert.rows.len();
    for (n, pos) in p.positions.iter().enumerate() {
        if usize::try_from(*pos).map_or(true, |pos| pos == 0 || pos > parents) {
            return Err(bad(n, "a parent position outside the parent's rows"));
        }
    }
    Ok(())
}

/// `"zn$m<k>" AS (MERGE INTO <table> USING (<the cells over the arrays>) AS "zn$rows" ON FALSE WHEN
/// NOT MATCHED THEN INSERT (...) VALUES (...) RETURNING "zn$rows"."zn$n", <table>."id")`.
fn model(w: &mut Writer, q: &Bulk, k: usize, m: &BulkModel) -> Result<(), RenderError> {
    check(q, k, m)?;
    let ins = &m.insert;
    let rows = ins.rows.len();
    let fills = crate::sequence::fill_rows(&ins.columns, rows, &m.fill)?;
    let guards = crate::cascade::guard_rows(&ins.columns, rows, &m.guard)?;
    for ((f, kind), c) in fills.iter().zip(&m.kinds).zip(&ins.columns) {
        if f.is_some() && *kind != Kind::Date {
            return Err(RenderError::Sequence(format!(
                "a date fill of {}, which is not declared a date",
                c.as_str()
            )));
        }
    }
    let kinds: Vec<Option<Kind>> = m.kinds.iter().copied().map(Some).collect();
    let subst = formulas(&ins.alias, &ins.columns, &kinds, &ins.computed, false)?;
    let written: Vec<&Ident> = ins
        .columns
        .iter()
        .chain(ins.computed.iter().map(|(c, _)| c))
        .collect();
    money::check_fits(&ins.money, Some(&written))?;
    cte(w, "m", k);
    w.push(" AS (MERGE INTO ");
    w.ident(&ins.table);
    w.push(" USING (SELECT ");
    w.push(RAW);
    w.push(".");
    w.push(INSERT_ORDER);
    w.push(" AS ");
    w.push(INSERT_ORDER);
    for (i, c) in ins.columns.iter().enumerate() {
        w.push(", ");
        cell(
            w,
            c,
            i,
            fills[i].is_some(),
            guards[i].map(|(target, _)| target),
        );
        w.push(" AS ");
        w.ident(c);
    }
    if m.parent.is_some() {
        w.push(", ");
        w.push(PARENT);
        w.push(".\"id\" AS \"zn$parent\"");
    }
    w.push(" FROM unnest(");
    arrays(w, m, &fills, &guards);
    w.push(") WITH ORDINALITY AS ");
    w.push(RAW);
    raw_names(w, m, &fills, &guards);
    if let Some(p) = &m.parent {
        // Joined by position; ordered by the row's position so the ids are drawn in it (the runs
        // stay long), which nothing depends on for being right.
        w.push(" JOIN ");
        cte(w, "m", p.model);
        w.push(" AS ");
        w.push(PARENT);
        w.push(" ON ");
        w.push(PARENT);
        w.push(".");
        w.push(INSERT_ORDER);
        w.push(" = ");
        w.push(RAW);
        w.push(".\"zn$pos\" ORDER BY ");
        w.push(RAW);
        w.push(".");
        w.push(INSERT_ORDER);
    }
    w.push(") AS ");
    w.push(ROWS);
    w.push(" ON FALSE WHEN NOT MATCHED THEN INSERT (");
    insert_columns(w, ins);
    if let Some(p) = &m.parent {
        w.push(", ");
        w.ident(&p.column);
    }
    w.push(") VALUES (");
    if subst.is_some() {
        w.enter(&ins.alias)?;
    }
    source_values(w, ins, &kinds, subst.as_ref())?;
    if subst.is_some() {
        w.leave();
    }
    if m.parent.is_some() {
        w.push(", ");
        w.push(ROWS);
        w.push(".\"zn$parent\"");
    }
    w.push(") RETURNING ");
    w.push(ROWS);
    w.push(".");
    w.push(INSERT_ORDER);
    w.push(", ");
    w.ident(&ins.table);
    w.push(".\"id\")");
    Ok(())
}

/// ` (<columns>, <flags>, "zn$pos", "zn$n")`: the unnest's column names, in the order of
/// [`arrays`], the ordinal last.
fn raw_names(
    w: &mut Writer,
    m: &BulkModel,
    fills: &[Option<&[bool]>],
    guards: &[crate::cascade::GuardAt<'_>],
) {
    w.push(" (");
    for c in &m.insert.columns {
        w.ident(c);
        w.push(", ");
    }
    for (i, (f, g)) in fills.iter().zip(guards).enumerate() {
        if f.is_some() {
            flag(w, "", 'f', i);
            w.push(", ");
        }
        if g.is_some() {
            flag(w, "", 'g', i);
            w.push(", ");
        }
    }
    if m.parent.is_some() {
        w.push("\"zn$pos\", ");
    }
    w.push(INSERT_ORDER);
    w.push(")");
}

/// `<sep>"zn$<tag><i>"`: a row flag's column of the unnest.
fn flag(w: &mut Writer, sep: &str, tag: char, i: usize) {
    w.push(sep);
    w.push("\"zn$");
    w.push(&tag.to_string());
    w.push(&i.to_string());
    w.push("\"");
}

/// `"zn$u"."<c>"`, or with a fill or a guard the same expression [`super::insert`] writes for a
/// flagged row behind the row's flag: a guarded reference to a record being deleted becomes `0`
/// (`cascade::guarded_cell`), a filled NULL date the tenant's today (`sequence::cell`).
fn cell(w: &mut Writer, c: &Ident, i: usize, fill: bool, guard: Option<&Ident>) {
    let raw = |w: &mut Writer| {
        w.push(RAW);
        w.push(".");
        w.ident(c);
    };
    if !fill && guard.is_none() {
        raw(w);
        return;
    }
    w.push("CASE");
    if let Some(target) = guard {
        w.push(" WHEN ");
        w.push(RAW);
        flag(w, ".", 'g', i);
        w.push(" AND ");
        raw(w);
        w.push(" IS NOT NULL AND EXISTS (SELECT FROM \"zn_cascade_work\" WHERE ");
        w.push("\"zn_cascade_work\".\"tenant_id\" = ");
        w.push(TENANT);
        w.push(" AND \"zn_cascade_work\".\"model\" = ");
        w.value(&Value::Text(target.as_str().to_owned()));
        w.push(" AND \"zn_cascade_work\".\"id\" = ");
        raw(w);
        w.push(") THEN 0::int8");
    }
    if fill {
        w.push(" WHEN ");
        w.push(RAW);
        flag(w, ".", 'f', i);
        w.push(" THEN COALESCE(");
        raw(w);
        w.push(", ");
        w.push(crate::sequence::today());
        w.push(")");
    }
    w.push(" ELSE ");
    raw(w);
    w.push(" END");
}

/// The unnest's arrays of a model: one per column of its declared kind, one `bool[]` per filled and
/// per guarded column, then the parent positions. Each is one text array literal, NULL unquoted and
/// every other element quoted, so the text `NULL` stays a string; their bytes count toward the
/// page's ([`bind_bytes`]).
fn arrays(
    w: &mut Writer,
    m: &BulkModel,
    fills: &[Option<&[bool]>],
    guards: &[crate::cascade::GuardAt<'_>],
) {
    let ins = &m.insert;
    let mut first = true;
    let mut bind = |w: &mut Writer, text: String, cast: &str| {
        if !first {
            w.push(", ");
        }
        first = false;
        w.bound(Value::Text(text), cast, "[]");
    };
    for (i, (_, kind)) in ins.columns.iter().zip(&m.kinds).enumerate() {
        bind(w, column_array(&ins.rows, i), kind.cast());
    }
    for (f, g) in fills.iter().zip(guards) {
        if let Some(rows) = f {
            bind(w, flags(rows), "bool");
        }
        if let Some((_, rows)) = g {
            bind(w, flags(rows), "bool");
        }
    }
    if let Some(p) = &m.parent {
        bind(w, id_array_text(&p.positions), "int8");
    }
}

/// A `bool[]` literal of row flags.
fn flags(rows: &[bool]) -> String {
    let mut out = String::with_capacity(rows.len() * 2 + 2);
    out.push('{');
    for (n, b) in rows.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        out.push(if *b { 't' } else { 'f' });
    }
    out.push('}');
    out
}

/// `"zn$r<k>" AS (...)`: model `k`'s runs, a run being consecutive positions given consecutive ids
/// (`id - position` constant and positions without a gap, the gaps-and-islands grouping), each its
/// first position, first id and length.
fn runs(w: &mut Writer, k: usize) {
    cte(w, "r", k);
    w.push(" AS (SELECT ");
    w.push(&k.to_string());
    w.push(
        "::int8 AS \"m\", min(\"n\") AS \"first\", min(\"id\") AS \"first_id\", count(*) AS \
         \"length\" FROM (SELECT \"zn$n\" AS \"n\", \"id\", \"id\" - \"zn$n\" AS \"d\", \"zn$n\" - \
         row_number() OVER (PARTITION BY \"id\" - \"zn$n\" ORDER BY \"zn$n\") AS \"g\" FROM ",
    );
    cte(w, "m", k);
    w.push(") AS \"zn$x\" GROUP BY \"d\", \"g\")");
}

/// `"zn$w<k>" AS (INSERT INTO <table> ("tenant_id", <keys>, "first_item", "first_id", "length")
/// SELECT $1::int8, <key values>, <first item> + "first" - 1, "first_id", "length" FROM "zn$r<k>")`.
fn runs_into(w: &mut Writer, k: usize, sink: &RunsInto) -> Result<(), RenderError> {
    let mut names: Vec<Ident> = sink.keys.iter().map(|(c, _)| c.clone()).collect();
    for fixed in ["first_item", "first_id", "length"] {
        names.push(Ident::new(fixed).map_err(|_| RenderError::Empty("runs sink columns"))?);
    }
    check_columns(&names).map_err(|_| RenderError::BulkParent {
        model: k,
        row: 0,
        why: "a runs sink naming a column twice or a system column",
    })?;
    cte(w, "w", k);
    w.push(" AS (INSERT INTO ");
    w.ident(&sink.table);
    w.push(" (\"tenant_id\"");
    for c in &names {
        w.push(", ");
        w.ident(c);
    }
    w.push(") SELECT ");
    w.push(TENANT);
    for (_, v) in &sink.keys {
        w.push(", ");
        w.value(v);
    }
    w.push(", ");
    w.value(&Value::Int(sink.first_item));
    w.push(" + \"first\" - 1, \"first_id\", \"length\" FROM ");
    cte(w, "r", k);
    w.push(")");
    Ok(())
}

/// The array literal of column `i` of `rows`, as `render::collisions::array_text` writes it
/// (`NULL` unquoted, every other element quoted, its quotes and backslashes escaped) but straight into one
/// buffer: no string per value, so a page's render allocates per column, not per cell.
pub(super) fn column_array(rows: &[Vec<Option<Value>>], i: usize) -> String {
    let mut out = String::with_capacity(2 + rows.len() * 8);
    out.push('{');
    for (n, row) in rows.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        match row.get(i).and_then(Option::as_ref) {
            None => out.push_str("NULL"),
            Some(v) => {
                out.push('"');
                element(&mut out, v);
                out.push('"');
            }
        }
    }
    out.push('}');
    out
}

/// The text form of `v` (`crate::param::text`), escaped for a quoted array element.
fn element(out: &mut String, v: &Value) {
    let mut e = Escaped(out);
    // Writing to a String cannot fail.
    let _ = match v {
        Value::Bool(b) => e.write_str(if *b { "true" } else { "false" }),
        Value::Int(i) => write!(e, "{i}"),
        Value::Float(x) if x.is_nan() => e.write_str("NaN"),
        Value::Float(x) if x.is_infinite() => {
            e.write_str(if *x > 0.0 { "Infinity" } else { "-Infinity" })
        }
        Value::Float(x) => write!(e, "{x}"),
        Value::Text(s) | Value::Decimal(s) | Value::Date(s) | Value::Timestamp(s) => e.write_str(s),
        Value::Json(j) => write!(e, "{j}"),
    };
}

/// A writer that escapes quotes and backslashes as an array element needs.
struct Escaped<'a>(&'a mut String);

impl std::fmt::Write for Escaped<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for ch in s.chars() {
            if ch == '"' || ch == '\\' {
                self.0.push('\\');
            }
            self.0.push(ch);
        }
        Ok(())
    }
}

/// The bytes `params` take in a `Bind` message: per parameter its format code (2) and length word
/// (4), then its value as sent, a NULL none. Every parameter goes out in the text format
/// ([`crate::param::Bound`]), so a value counts its text form's bytes ([`crate::param::text`]): the
/// count is what is sent, never less. Counted without allocating ([`text_len`]).
pub(crate) fn bind_bytes(params: &[Option<Value>]) -> usize {
    params
        .iter()
        .map(|p| 6 + p.as_ref().map_or(0, text_len))
        .fold(0, usize::saturating_add)
}

// ── a value's text length without building it (rule 20: the page bound allocates nothing) ──

/// The length of [`crate::param::text`]`(v)`, counted without building it: a text-like value's own
/// text, a boolean's word, an integer's digits and sign by arithmetic, and a float or JSON value
/// written through [`Counted`], as `text` writes them.
pub(crate) fn text_len(v: &Value) -> usize {
    match v {
        Value::Text(s) | Value::Decimal(s) | Value::Date(s) | Value::Timestamp(s) => s.len(),
        Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Value::Int(i) => {
            let digits = i
                .unsigned_abs()
                .checked_ilog10()
                .map_or(1, |l| l as usize + 1);
            digits + usize::from(*i < 0)
        }
        Value::Float(x) if x.is_nan() => 3,
        Value::Float(x) if x.is_infinite() => {
            if x.is_sign_positive() {
                8
            } else {
                9
            }
        }
        Value::Float(x) => Counted::of(x),
        Value::Json(j) => Counted::of(j),
    }
}

/// A `fmt::Write` sink that only counts the bytes written to it.
#[derive(Default)]
struct Counted(usize);

impl Counted {
    /// The bytes `v`'s `Display` writes.
    fn of(v: &impl std::fmt::Display) -> usize {
        let mut c = Self::default();
        // Writing to a counter never fails: only a `Display` that errors on its own could.
        let _ = write!(c, "{v}");
        c.0
    }
}

impl std::fmt::Write for Counted {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0 = self.0.saturating_add(s.len());
        Ok(())
    }
}
