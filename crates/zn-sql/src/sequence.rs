//! Gapless numbering (docs/decisions.md 7.17 parts 3 and 4, SQ1): the counter table
//! `zn_sequence_counter` in the framework migration `sql-0010-sequence-counter`, the one key builder
//! of a series (its `scope` array and `period` text, built only in SQL), the format renderer in SQL,
//! the tenant's today, and the draw: one statement per transaction that numbers every numbered
//! record of it, of every model, sequence and series.
//!
//! The draw ([`draw`]): (1) picks the records to number `FOR NO KEY UPDATE`, in (table, id) order,
//! with their number still null (and, for a `when` assignment, the enum at one of its values); (2)
//! builds each record's series key through [`scope_key`] and [`period_key`], its position in its
//! series (`row_number()` by id, so in insert order) and its series' size (`count(*)` over the
//! same window); groups the counts per series together with the counters kept values raise; (3)
//! moves every counter row in one `INSERT ... SELECT ... ORDER BY model, field, scope, period ...
//! ON CONFLICT DO UPDATE`, so every counter locks in the full key order after every record lock (no
//! counter-versus-counter cycle); (4) sets each record's number from its counter's new `next` less
//! its series' size plus its position, rendered by [`number`]. A conflicting counter and each record
//! find their series' values in a map built once from the series' key (`gm`, `cm`), never by a join
//! of one statement part with another: the planner estimates each part at one row and loops, which
//! grew with ids times series (#615: 1,000 records over 1,000 series took over a second, the map
//! 50 ms). A record whose declared
//! date is null raises `ZNV07` (`ZN-S353`), and so do a date whose year two digits cannot tell apart
//! ([`Numbered::windowed`]) and a kept value whose date parts disagree with
//! its record's date, and a record whose series the counter map misses (never skipped while its
//! counter moves, #657). Nothing else is written: `version`, `updated_at` and `updated_by` stay as the
//! transaction's first write set them.
//!
//! Format literals are bound as parameters, never pasted into SQL text; a counter is padded only
//! when shorter than its width (Postgres's `lpad` would cut a longer one, rule 18).

use std::collections::HashSet;
use std::fmt::Write as _;

use crate::IdentError;
use crate::db::Fixed;
use crate::ddl::{
    AppRole, Check, Column, ColumnType, CreateTable, DdlOp, FrameworkMigration, NamedCheck,
    PrimaryKey, TENANT_COLUMN, TableColumn,
};
use crate::error::RenderError;
use crate::ident::Ident;
use crate::query::{Statement, TenantId, Value};
use crate::render::writer::{TENANT, Writer};

/// The counter table.
pub const TABLE: &str = "zn_sequence_counter";
/// The migration that creates it (and lets `zn_guard` raise `ZNV07`).
pub const MIGRATION: &str = "sql-0010-sequence-counter";
/// The largest value a counter's `next` may hold (18 digits); a draw past it is refused
/// (`ZN-S351`), never wrapped.
pub const COUNTER_MAX: i64 = 999_999_999_999_999_999;
/// The widest counter padding.
pub const WIDTH_MAX: u8 = 18;
/// The counter table's fill factor: a hot row's updates stay HOT (no indexed column changes).
pub const FILL_FACTOR: u8 = 70;
/// The SQLSTATE the draw raises through `zn_guard` for a record it cannot number in its series
/// (`ZN-S353`): rule [`DATE_NULL`], [`KEPT_PERIOD`], [`SERIES_MISSED`], [`YEAR_OUTSIDE`] or
/// [`KEPT_PARTS`]. The draw judges them in the order 0, 3, 1, 4, 2: a wrong year often causes the
/// period mismatch, and rule 2 alone reads what the counter upsert returns.
pub const SERIES_STATE: &str = "ZNV07";
/// `ZNV07` rule 0: a record to number whose declared series date is null at the draw.
pub const DATE_NULL: u32 = 0;
/// `ZNV07` rule 1: a kept number whose date parts name another period than its record's date.
pub const KEPT_PERIOD: u32 = 1;
/// `ZNV07` rule 2: a dated record to number whose series key the counter map misses, so it would
/// stay unnumbered while its counter moved (#657). Unreachable while a scope holds only `int8` and
/// `text` values ([`ScopeKind`]): equal keys print the same text.
pub const SERIES_MISSED: u32 = 2;
/// `ZNV07` rule 3: a record to number, or keeping a number, whose date is outside the 100 years a
/// two-digit year tells apart ([`Numbered::windowed`]).
pub const YEAR_OUTSIDE: u32 = 3;
/// `ZNV07` rule 4: a kept number of a field without a date whose parts form no real date, or whose
/// `{year}` and `{yy}` disagree.
pub const KEPT_PARTS: u32 = 4;
/// The calendar years before the tenant's this year that a `{yy}` format numbers.
pub const YEARS_BACK: u8 = 50;
/// The calendar years after it: with [`YEARS_BACK`] and this year, exactly 100.
pub const YEARS_AHEAD: u8 = 49;
/// The name of the counter's range check, whose violation is `ZN-S351`.
pub const NEXT_CHECK: &str = "zn_sequence_counter__next__ck";

/// One part of a format (`zn_engine::manifest::sequence::Part`, carried over by the server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Literal text, bound as one parameter.
    Text(String),
    /// The counter, zero-padded to at least `width` digits (1 to [`WIDTH_MAX`]).
    Counter { width: u8 },
    /// 4 digits of the year.
    Year,
    /// The last 2 digits of the year.
    Yy,
    /// 2 digits.
    Month,
    /// 2 digits.
    Day,
}

/// When a series starts again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reset {
    Never,
    Year,
    Month,
    Day,
}

/// The type a scope value is bound with when it enters as a parameter rather than a column: a
/// `ref` or `int` field as `int8`, an `enum` or `string` field as `text`, so a number, a text and an
/// id give the same key whichever path made the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    Int,
    Text,
}

/// When a record of a numbered field gets its number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assign {
    /// In the write that creates it.
    Create,
    /// In the write that leaves the enum `column` at one of `values` while the number is null.
    When { column: Ident, values: Vec<String> },
}

/// A numbered field's kind (docs/decisions.md 7.17): `Gapless` draws every number inside the write
/// that keeps it; `Fast` may skip numbers (its reserved blocks, SQ2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Gapless,
    Fast,
}

/// A numbered field as the draw needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbered {
    /// The model's stable key (`<module>:<stable id>`), so a rename keeps its series.
    pub model: String,
    /// The field's stable key (`<declaring module>:<stable id>`).
    pub field: String,
    /// The numbered column.
    pub column: Ident,
    pub parts: Vec<Part>,
    pub reset: Reset,
    /// The scope columns, in declaration order (0 to 4).
    pub scope: Vec<Ident>,
    /// The series date column; `None`: the tenant's today, and a kept number's own date parts.
    pub date: Option<Ident>,
    pub assign: Assign,
    /// The first number of a new series (1 to [`COUNTER_MAX`]).
    pub start: i64,
    pub kind: Kind,
}

/// A number a write keeps (an explicit value matching the format): its record, its counter and the
/// date parts its text shows ([`kept`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kept {
    pub id: i64,
    pub n: i64,
    pub year: Option<i32>,
    pub yy: Option<i32>,
    pub month: Option<i32>,
    pub day: Option<i32>,
}

/// One numbered field's records in a draw: those that may draw (`ids`; the draw keeps only those
/// still unnumbered and, for `when`, at one of its values) and the numbers kept by this write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target<'a> {
    pub field: &'a Numbered,
    pub ids: Vec<i64>,
    pub kept: Vec<Kept>,
}

/// Every numbered record of one transaction, per table (a table's targets are its numbered fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draw<'a> {
    pub tenant: TenantId,
    pub tables: Vec<(Ident, Vec<Target<'a>>)>,
}

impl Draw<'_> {
    /// Whether there is nothing to draw or raise.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tables.iter().all(|(_, targets)| {
            targets
                .iter()
                .all(|t| t.ids.is_empty() && t.kept.is_empty())
        })
    }
}

fn refused(what: impl Into<String>) -> RenderError {
    RenderError::Sequence(what.into())
}

/// The tenant's today, read inside the writing statement (docs/decisions.md 7.17 part 2 "The
/// tenant's today"), `now()` being the transaction's start. UTC until the tenant's time zone exists
/// (decisions 7.20, MO5); that step replaces this one expression with the scalar subquery
/// `(now() AT TIME ZONE COALESCE((SELECT tz FROM zn_tenant_locale WHERE tenant_id = $1), 'UTC'))::date`
/// on the table's tenant-led key, so every statement that fills a date or draws follows it.
/// [`crate::Tx::today`] reads it alone and binds nothing today: with that subquery it binds the
/// tenant as its `$1`.
#[must_use]
pub fn today() -> &'static str {
    "(now() AT TIME ZONE 'UTC')::date"
}

/// The series' period key of the date expression `date`: `''` (never), `YYYY`, `YYYY-MM` or
/// `YYYY-MM-DD`; NULL for a NULL date.
#[must_use]
pub fn period_key(reset: Reset, date: &str) -> String {
    match reset {
        // A constant, so a NULL date still has one key; the draw refuses a NULL declared date
        // (`ZN-S353`) before it could matter.
        Reset::Never => "''::text".to_owned(),
        Reset::Year => format!("to_char({date}, 'YYYY')"),
        Reset::Month => format!("to_char({date}, 'YYYY-MM')"),
        Reset::Day => format!("to_char({date}, 'YYYY-MM-DD')"),
    }
}

/// The series' scope key: the `jsonb` array of the scope values in declaration order, each an SQL
/// expression of its declared type (a column, or a parameter cast to [`ScopeKind`]). The one key
/// builder: every statement that names a series builds its `scope` here.
#[must_use]
pub fn scope_key(values: &[String]) -> String {
    if values.is_empty() {
        return "'[]'::jsonb".to_owned();
    }
    format!("jsonb_build_array({})", values.join(", "))
}

/// `"alias"."column"`.
fn qualified(alias: &str, column: &Ident) -> String {
    format!("\"{alias}\".\"{}\"", column.as_str())
}

/// The text of counter `n` dated `date` (SQL expressions of `int8` and `date`) for `parts`, each
/// literal bound as a `text` parameter: the counter padded only when shorter than its width, never
/// cut. NULL when `n` or a shown date part is NULL.
///
/// # Errors
/// `ZN-S350`: no parts, not exactly one counter, a width outside 1 to [`WIDTH_MAX`], an empty
/// literal.
pub(crate) fn number(
    w: &mut Writer,
    parts: &[Part],
    n: &str,
    date: &str,
) -> Result<(), RenderError> {
    check_parts(parts)?;
    w.push("(");
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            w.push(" || ");
        }
        match part {
            Part::Text(t) => w.bound(Value::Text(t.clone()), "text", ""),
            Part::Counter { width: 1 } => {
                let _ = write!(w.sql, "({n})::text");
            }
            Part::Counter { width } => {
                let _ = write!(
                    w.sql,
                    "CASE WHEN length(({n})::text) < {width} THEN lpad(({n})::text, {width}, '0') \
                     ELSE ({n})::text END"
                );
            }
            Part::Year => {
                let _ = write!(w.sql, "to_char({date}, 'YYYY')");
            }
            Part::Yy => {
                let _ = write!(w.sql, "to_char({date}, 'YY')");
            }
            Part::Month => {
                let _ = write!(w.sql, "to_char({date}, 'MM')");
            }
            Part::Day => {
                let _ = write!(w.sql, "to_char({date}, 'DD')");
            }
        }
    }
    w.push(")");
    Ok(())
}

fn check_parts(parts: &[Part]) -> Result<(), RenderError> {
    let counters = parts
        .iter()
        .filter(|p| matches!(p, Part::Counter { .. }))
        .count();
    if counters != 1 {
        return Err(refused(format!(
            "a format holds {counters} counters, never exactly one"
        )));
    }
    for part in parts {
        match part {
            Part::Counter { width } if !(1..=WIDTH_MAX).contains(width) => {
                return Err(refused(format!(
                    "a counter width of {width}, outside 1 to {WIDTH_MAX}"
                )));
            }
            Part::Text(t) if t.is_empty() => return Err(refused("an empty literal part")),
            _ => {}
        }
    }
    Ok(())
}

/// The statement that renders counter `n` dated `date` (`YYYY-MM-DD`) for `parts` and builds the
/// scope key of `scope` (each value bound with its [`ScopeKind`], `None` as NULL) and the period key
/// of `reset`: one row `(text, scope, period)`, as a wave item. What the vectors (`spec/vectors/sequence.json`) are
/// checked against, through the same builders the draw uses.
///
/// # Errors
/// `ZN-S350` as [`number`].
pub fn probe(
    tenant: TenantId,
    parts: &[Part],
    n: i64,
    date: &str,
    scope: &[(ScopeKind, Option<String>)],
    reset: Reset,
) -> Result<Fixed, RenderError> {
    // Placeholders are numbered by the order they are bound, not by where they stand in the text.
    let mut w = Writer::new(tenant.0);
    w.push("SELECT ");
    number(&mut w, parts, "\"zn$v\".\"n\"", "\"zn$v\".\"d\"")?;
    w.push(" AS \"text\", ");
    let mut values = Vec::with_capacity(scope.len());
    for (kind, value) in scope {
        let cast = match kind {
            ScopeKind::Int => "int8",
            ScopeKind::Text => "text",
        };
        let before = w.sql.len();
        match value {
            Some(v) => w.bound(Value::Text(v.clone()), cast, ""),
            None => {
                let _ = write!(w.sql, "NULL::{cast}");
            }
        }
        values.push(w.sql.split_off(before));
    }
    w.push(&scope_key(&values));
    w.push("::text AS \"scope\", ");
    w.push(&period_key(reset, "\"zn$v\".\"d\""));
    w.push(" AS \"period\" FROM (SELECT ");
    w.bound(Value::Int(n), "int8", "");
    w.push(" AS \"n\", ");
    w.bound(Value::Date(date.to_owned()), "date", "");
    w.push(" AS \"d\") AS \"zn$v\"");
    Ok(Fixed {
        tenant,
        statement: w.finish()?,
        rows: true,
        what: "sequence probe",
        audit: None,
    })
}

/// The date parts and counter `text` shows when it matches `parts`: literals exactly, each date part
/// as its digits, the counter as it renders (padded to its width, no other leading zero, 1 to
/// [`COUNTER_MAX`]). `None` when it does not match: the value is kept and moves no counter
/// (docs/decisions.md 7.17 part 4 "Import"). The counter holds the next number, at most
/// [`COUNTER_MAX`], so the largest number a series issues or keeps is one below it: a kept
/// [`COUNTER_MAX`] matches here and is refused by the draw (`ZN-S351`), loudly, never taken for a
/// value outside the format.
#[must_use]
pub fn kept(id: i64, parts: &[Part], text: &str) -> Option<Kept> {
    let at = parts
        .iter()
        .position(|p| matches!(p, Part::Counter { .. }))?;
    let (before, rest) = parts.split_at(at);
    let (counter, after) = rest.split_first()?;
    let Part::Counter { width } = counter else {
        return None;
    };
    let mut out = Kept {
        id,
        n: 0,
        year: None,
        yy: None,
        month: None,
        day: None,
    };
    let mut middle = text;
    for part in before {
        middle = take_front(part, middle, &mut out)?;
    }
    for part in after.iter().rev() {
        middle = take_back(part, middle, &mut out)?;
    }
    if middle.is_empty() || !middle.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i64 = middle.parse().ok()?;
    if !(1..=COUNTER_MAX).contains(&n) {
        return None;
    }
    let canonical = format!("{n:0>width$}", width = usize::from(*width));
    (canonical == middle).then_some(Kept { n, ..out })
}

/// The width of a date part, `None` for a literal or the counter.
fn digits(part: &Part) -> Option<usize> {
    match part {
        Part::Year => Some(4),
        Part::Yy | Part::Month | Part::Day => Some(2),
        Part::Text(_) | Part::Counter { .. } => None,
    }
}

fn set_part(part: &Part, value: &str, out: &mut Kept) -> Option<()> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: i32 = value.parse().ok()?;
    match part {
        Part::Year if v >= 1 => out.year = Some(v),
        Part::Yy => out.yy = Some(v),
        Part::Month if (1..=12).contains(&v) => out.month = Some(v),
        Part::Day if (1..=31).contains(&v) => out.day = Some(v),
        _ => return None,
    }
    Some(())
}

fn take_front<'t>(part: &Part, text: &'t str, out: &mut Kept) -> Option<&'t str> {
    if let Part::Text(t) = part {
        return text.strip_prefix(t.as_str());
    }
    let n = digits(part)?;
    let head = text.get(..n)?;
    set_part(part, head, out)?;
    text.get(n..)
}

fn take_back<'t>(part: &Part, text: &'t str, out: &mut Kept) -> Option<&'t str> {
    if let Part::Text(t) = part {
        return text.strip_suffix(t.as_str());
    }
    let n = digits(part)?;
    let split = text.len().checked_sub(n)?;
    let tail = text.get(split..)?;
    set_part(part, tail, out)?;
    text.get(..split)
}

/// `{1,NULL,3}`: an `int8[]` (or `int4[]`) literal of optional numbers.
fn optional_array(values: impl IntoIterator<Item = Option<i64>>) -> String {
    let mut out = String::from("{");
    for (i, v) in values.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match v {
            Some(v) => {
                let _ = write!(out, "{v}");
            }
            None => out.push_str("NULL"),
        }
    }
    out.push('}');
    out
}

/// A `text[]` literal, every element quoted and escaped.
fn text_array(values: &[String]) -> String {
    let mut out = String::from("{");
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        for c in v.chars() {
            if c == '"' || c == '\\' {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
    }
    out.push('}');
    out
}

/// The date expression a target's records are dated by, on `alias`.
fn date_of(field: &Numbered, alias: &str) -> String {
    match &field.date {
        Some(d) => qualified(alias, d),
        None => today().to_owned(),
    }
}

/// The scope key of a target's records on `alias`.
fn scope_of(field: &Numbered, alias: &str) -> String {
    let cols: Vec<String> = field.scope.iter().map(|c| qualified(alias, c)).collect();
    scope_key(&cols)
}

/// The draw statement: one row `(refused, numbered)`. See the module documentation.
///
/// # Errors
/// `ZN-S350` (a format that cannot render, a start outside 1 to [`COUNTER_MAX`], nothing to draw),
/// `ZN-S306` too many parameters.
#[allow(clippy::too_many_lines)]
pub fn draw(d: &Draw<'_>) -> Result<Statement, RenderError> {
    if d.is_empty() {
        return Err(refused("a draw with nothing to number"));
    }
    let mut tables: Vec<&(Ident, Vec<Target<'_>>)> = d
        .tables
        .iter()
        .filter(|(_, ts)| ts.iter().any(|t| !t.ids.is_empty() || !t.kept.is_empty()))
        .collect();
    tables.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    let mut w = Writer::new(d.tenant.0);
    w.push("WITH ");
    let mut first = true;
    let mut sep = |w: &mut Writer| {
        if !first {
            w.push(", ");
        }
        first = false;
    };
    // (i, table, target) in (table, field) order.
    let mut all: Vec<(usize, &Ident, &Target<'_>)> = Vec::new();
    for (table, targets) in &tables {
        for t in targets {
            if t.ids.is_empty() && t.kept.is_empty() {
                continue;
            }
            check_parts(&t.field.parts)?;
            if !(1..=COUNTER_MAX).contains(&t.field.start) {
                return Err(refused(format!(
                    "a start of {}, outside 1 to {COUNTER_MAX}",
                    t.field.start
                )));
            }
            all.push((all.len(), table, t));
        }
    }
    let mut keys = Vec::with_capacity(all.len());
    for (i, table, t) in &all {
        let f = t.field;
        let (m, fk) = (
            {
                let before = w.sql.len();
                w.bound(Value::Text(f.model.clone()), "text", "");
                w.sql.split_off(before)
            },
            {
                let before = w.sql.len();
                w.bound(Value::Text(f.field.clone()), "text", "");
                w.sql.split_off(before)
            },
        );
        keys.push((m.clone(), fk.clone()));
        // (1) the records that draw, locked in id order.
        sep(&mut w);
        let _ = write!(w.sql, "\"p{i}\" AS (SELECT \"t\".* FROM ");
        w.ident(table);
        w.push(" AS \"t\" WHERE \"t\".\"tenant_id\" = ");
        w.push(TENANT);
        w.push(" AND \"t\".\"id\" = ANY(");
        w.bound(
            Value::Text(crate::param::id_array_text(&t.ids)),
            "int8",
            "[])",
        );
        let _ = write!(w.sql, " AND {} IS NULL", qualified("t", &f.column));
        if let Assign::When { column, values } = &f.assign {
            let _ = write!(w.sql, " AND {} = ANY(", qualified("t", column));
            w.bound(Value::Text(text_array(values)), "text", "[])");
        }
        w.push(" ORDER BY \"t\".\"id\" FOR NO KEY UPDATE OF \"t\")");
        // (2) each record's series key, date and place in its series.
        let date = date_of(f, "p");
        sep(&mut w);
        let _ = write!(
            w.sql,
            "\"k{i}\" AS (SELECT \"x\".*, row_number() OVER \"w\" AS \"pos\", count(*) OVER \
             (PARTITION BY \"x\".\"scope\", \"x\".\"period\") AS \"cnt\" FROM (SELECT \"p\".\"id\", \
             {} AS \"scope\", COALESCE({}, '') AS \"period\", {date} AS \"d\" FROM \"p{i}\" AS \"p\") \
             AS \"x\" WINDOW \"w\" AS (PARTITION BY \"x\".\"scope\", \"x\".\"period\" ORDER BY \
             \"x\".\"id\"))",
            scope_of(f, "p"),
            period_key(f.reset, &date),
        );
        // The numbers this write keeps, with the date parts their text shows.
        sep(&mut w);
        let _ = write!(w.sql, "\"v{i}\" AS (SELECT \"v\".* FROM unnest(");
        let column = |pick: fn(&Kept) -> Option<i64>| optional_array(t.kept.iter().map(pick));
        w.bound(Value::Text(column(|k| Some(k.id))), "int8", "[], ");
        w.bound(Value::Text(column(|k| Some(k.n))), "int8", "[], ");
        w.bound(
            Value::Text(column(|k| k.year.map(i64::from))),
            "int4",
            "[], ",
        );
        w.bound(Value::Text(column(|k| k.yy.map(i64::from))), "int4", "[], ");
        w.bound(
            Value::Text(column(|k| k.month.map(i64::from))),
            "int4",
            "[], ",
        );
        w.bound(Value::Text(column(|k| k.day.map(i64::from))), "int4", "[]");
        w.push(") AS \"v\" (\"id\", \"n\", \"year\", \"yy\", \"month\", \"day\"))");
        sep(&mut w);
        let _ = write!(
            w.sql,
            "\"q{i}\" AS (SELECT \"t\".\"id\", {} AS \"scope\", ",
            scope_of(f, "t")
        );
        kept_series(&mut w, f, *i);
        w.ident(table);
        w.push(" AS \"t\" ON \"t\".\"tenant_id\" = ");
        w.push(TENANT);
        w.push(" AND \"t\".\"id\" = \"v\".\"id\")");
    }
    // The count and the highest kept number of every series, one row each.
    sep(&mut w);
    w.push(
        "\"g\" AS (SELECT \"a\".\"model\", \"a\".\"field\", \"a\".\"scope\", \"a\".\"period\", \
         sum(\"a\".\"n\")::int8 AS \"n\", max(\"a\".\"kept\")::int8 AS \"kept\", \
         max(\"a\".\"start\")::int8 AS \"start\" FROM (",
    );
    for (n, ((i, _, t), (m, fk))) in all.iter().zip(&keys).enumerate() {
        if n > 0 {
            w.push(" UNION ALL ");
        }
        let start = t.field.start;
        let _ = write!(
            w.sql,
            "SELECT {m} AS \"model\", {fk} AS \"field\", \"k\".\"scope\", \"k\".\"period\", 1 AS \
             \"n\", 0::int8 AS \"kept\", {start}::int8 AS \"start\" FROM \"k{i}\" AS \"k\" WHERE \
             \"k\".\"d\" IS NOT NULL UNION ALL SELECT {m}, {fk}, \"q\".\"scope\", \"q\".\"period\", \
             0, \"q\".\"n\", {start}::int8 FROM \"q{i}\" AS \"q\" WHERE \"q\".\"ok\""
        );
    }
    w.push(
        ") AS \"a\" GROUP BY \"a\".\"model\", \"a\".\"field\", \"a\".\"scope\", \"a\".\"period\")",
    );
    // The same counts as one map from each series' key to `[kept, n]`, built once, so the counter
    // upsert looks each conflicting row up in it instead of scanning `g` once per row (#615). A
    // key is the text of `[model, field, scope, period]`: equal keys print the same text, as a
    // scope holds only `int8` and `text` values ([`ScopeKind`]).
    sep(&mut w);
    w.push(
        "\"gm\" AS (SELECT jsonb_object_agg(jsonb_build_array(\"g\".\"model\", \"g\".\"field\", \
         \"g\".\"scope\", \"g\".\"period\")::text, jsonb_build_array(\"g\".\"kept\", \"g\".\"n\")) \
         AS \"m\" FROM \"g\")",
    );
    // (3) every counter row, in the full key order.
    sep(&mut w);
    let _ = write!(
        w.sql,
        "\"c\" AS (INSERT INTO \"{TABLE}\" AS \"c\" (\"tenant_id\", \"model\", \"field\", \"scope\", \
         \"period\", \"next\", \"drawn_at\") SELECT {TENANT}, \"g\".\"model\", \"g\".\"field\", \
         \"g\".\"scope\", \"g\".\"period\", GREATEST(\"g\".\"start\", \"g\".\"kept\" + 1) + \
         \"g\".\"n\", CASE WHEN \"g\".\"n\" > 0 THEN now() END FROM \"g\" ORDER BY \"g\".\"model\", \
         \"g\".\"field\", \"g\".\"scope\", \"g\".\"period\" ON CONFLICT (\"tenant_id\", \"model\", \
         \"field\", \"scope\", \"period\") DO UPDATE SET \"next\" = GREATEST(\"c\".\"next\", \
         ((SELECT \"m\" FROM \"gm\") -> {key} ->> 0)::int8 + 1) + ((SELECT \"m\" FROM \"gm\") -> \
         {key} ->> 1)::int8, \"drawn_at\" = COALESCE(EXCLUDED.\"drawn_at\", \"c\".\"drawn_at\") \
         RETURNING \"c\".\"model\", \
         \"c\".\"field\", \"c\".\"scope\", \"c\".\"period\", \"c\".\"next\")",
        key = "jsonb_build_array(EXCLUDED.\"model\", EXCLUDED.\"field\", EXCLUDED.\"scope\", \
               EXCLUDED.\"period\")::text",
    );
    // Every counter's `next` after the upsert, as one map from its key, built once (#615).
    sep(&mut w);
    w.push(
        "\"cm\" AS (SELECT jsonb_object_agg(jsonb_build_array(\"c\".\"model\", \"c\".\"field\", \
         \"c\".\"scope\", \"c\".\"period\")::text, \"c\".\"next\") AS \"m\" FROM \"c\")",
    );
    // Each drawing record's counter value. A dated record whose key the map misses keeps a null
    // `num`, which the verdict [`SERIES_MISSED`] refuses below: never skipped while its counter
    // moved (#657).
    for ((i, _, _), (m, fk)) in all.iter().zip(&keys) {
        sep(&mut w);
        let _ = write!(
            w.sql,
            "\"r{i}\" AS (SELECT \"k\".\"id\", \"k\".\"d\", ((SELECT \"m\" FROM \"cm\") ->> \
             jsonb_build_array({m}, {fk}, \"k\".\"scope\", \"k\".\"period\")::text)::int8 - \
             \"k\".\"cnt\" + \"k\".\"pos\" - 1 AS \"num\" FROM \"k{i}\" AS \"k\")"
        );
    }
    // (4) one update per table, setting each numbered column it draws.
    let mut updates = Vec::new();
    for (u, (table, _)) in tables.iter().enumerate() {
        let mine: Vec<&(usize, &Ident, &Target<'_>)> =
            all.iter().filter(|(_, t, _)| *t == table).collect();
        if mine.iter().all(|(_, _, t)| t.ids.is_empty()) {
            continue;
        }
        let drawing: Vec<&&(usize, &Ident, &Target<'_>)> =
            mine.iter().filter(|(_, _, t)| !t.ids.is_empty()).collect();
        // The values to set, one row per record: the field's own `r{i}` when the table draws one
        // field; with several, `s{u}`, their rows joined by id with `FULL JOIN`, which the planner
        // can only hash or merge. Materialized, so the update reads a plain id and probes the
        // table's key per record: a grouped or inlined source made it scan the table once per
        // record, and a nested loop over CTEs (estimated at one row) grows with the square of the
        // ids (#594).
        let source = if let [(i, _, _)] = drawing.as_slice() {
            format!("\"r{i}\"")
        } else {
            sep(&mut w);
            let _ = write!(w.sql, "\"s{u}\" AS MATERIALIZED (SELECT \"id\"");
            for n in 0..drawing.len() {
                let _ = write!(
                    w.sql,
                    ", \"a{n}\".\"num\" AS \"num{n}\", \"a{n}\".\"d\" AS \"d{n}\""
                );
            }
            w.push(" FROM ");
            for (n, (i, _, _)) in drawing.iter().enumerate() {
                if n > 0 {
                    w.push(" FULL JOIN ");
                }
                let _ = write!(w.sql, "\"r{i}\" AS \"a{n}\"");
                if n > 0 {
                    w.push(" USING (\"id\")");
                }
            }
            w.push(")");
            format!("\"s{u}\"")
        };
        sep(&mut w);
        let _ = write!(w.sql, "\"u{u}\" AS (UPDATE ");
        w.ident(table);
        w.push(" AS \"t\" SET ");
        let single = drawing.len() == 1;
        for (n, (_, _, t)) in drawing.iter().enumerate() {
            if n > 0 {
                w.push(", ");
            }
            w.ident(&t.field.column);
            w.push(" = COALESCE(");
            let (num, d) = if single {
                ("\"v\".\"num\"".to_owned(), "\"v\".\"d\"".to_owned())
            } else {
                (format!("\"v\".\"num{n}\""), format!("\"v\".\"d{n}\""))
            };
            number(&mut w, &t.field.parts, &num, &d)?;
            let _ = write!(w.sql, ", {})", qualified("t", &t.field.column));
        }
        let _ = write!(w.sql, " FROM {source} AS \"v\"");
        w.push(" WHERE \"t\".\"tenant_id\" = ");
        w.push(TENANT);
        w.push(" AND \"t\".\"id\" = \"v\".\"id\" RETURNING \"t\".\"id\")");
        updates.push(u);
    }
    // The verdicts and the count of numbered records.
    w.push(" SELECT ");
    verdicts(&mut w, &all);
    w.push(" AS \"refused\", (0");
    for u in updates {
        let _ = write!(w.sql, " + (SELECT count(*) FROM \"u{u}\")");
    }
    w.push(")::int8 AS \"numbered\"");
    // The numbers the statement gave, per kind (#557): every `r{i}` row got its number once the
    // verdicts passed, and holds only records still due.
    for (kind, name) in [(Kind::Gapless, "gapless"), (Kind::Fast, "fast")] {
        w.push(", (0");
        for (i, _, t) in &all {
            if t.field.kind == kind {
                let _ = write!(w.sql, " + (SELECT count(*) FROM \"r{i}\")");
            }
        }
        let _ = write!(w.sql, ")::int8 AS \"{name}\"");
    }
    w.finish()
}

/// The draw as a wave item, for the wave that carries `COMMIT` (0 round trips more).
///
/// # Errors
/// As [`draw`].
pub fn draw_item(d: &Draw<'_>) -> Result<Fixed, RenderError> {
    Ok(Fixed {
        tenant: d.tenant,
        statement: draw(d)?,
        rows: true,
        what: "sequence draw",
        audit: None,
    })
}

impl crate::Tx {
    /// Sends the draw `d` on its own, as the transaction's last statement before its end (a
    /// schedule page, shipped data); returns how many records it numbered.
    ///
    /// # Errors
    /// `ZN-S353` a record that cannot be numbered in its series, `ZN-S351` a counter past its
    /// maximum, `ZN-S350`, and the transaction's other errors (a lock wait past `lock_timeout`).
    pub async fn draw(&self, d: &Draw<'_>) -> Result<u64, crate::DbError> {
        let rows = self.rows(d.tenant, draw(d)).await?;
        match rows.first().and_then(|r| r.get(1)) {
            Some(Some(Value::Int(n))) => Ok(u64::try_from(*n).unwrap_or(0)),
            _ => Err(crate::DbError::Decode(
                "a sequence draw answered another shape".to_owned(),
            )),
        }
    }
}

// ── The counter table and its migration ──

fn id(name: &str) -> Result<Ident, IdentError> {
    Ident::new(name)
}

/// `zn_sequence_counter__<subject>__<kind>`, as `zn_engine::physical::object_name` names it.
fn object(subject: &str, kind: &str) -> Result<Ident, IdentError> {
    id(&format!("{TABLE}__{subject}__{kind}"))
}

fn column(name: &str, ty: ColumnType, not_null: bool) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty,
        not_null,
        default: None,
    }))
}

/// The counter table: tenant-led primary key `(tenant_id, model, field, scope, period)`, FORCE RLS
/// with the one tenant policy, `next` within 1 to [`COUNTER_MAX`], fill factor [`FILL_FACTOR`], and
/// the application role's `DELETE` revoked (a series is never forgotten, so a counter can never
/// restart under numbers already issued). No foreign key: a series belongs to the registry.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn table(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let create = CreateTable {
        table: id(TABLE)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint, true)?,
            column("model", ColumnType::Text, true)?,
            column("field", ColumnType::Text, true)?,
            column("scope", ColumnType::Jsonb, true)?,
            column("period", ColumnType::Text, true)?,
            column("next", ColumnType::Bigint, true)?,
            column("drawn_at", ColumnType::Timestamptz, false)?,
        ],
        primary_key: PrimaryKey {
            name: object("series", "pk")?,
            columns: vec![
                id(TENANT_COLUMN)?,
                id("model")?,
                id("field")?,
                id("scope")?,
                id("period")?,
            ],
        },
        checks: vec![
            NamedCheck {
                name: id(NEXT_CHECK)?,
                check: Check::Between {
                    column: id("next")?,
                    min: 1,
                    max: COUNTER_MAX,
                },
            },
            NamedCheck {
                name: object("period", "ck")?,
                check: Check::Octets {
                    column: id("period")?,
                    min: 0,
                    max: 10,
                },
            },
        ],
        app_role: app_role.clone(),
    };
    Ok(vec![
        DdlOp::CreateTable(create),
        DdlOp::FillFactor {
            table: id(TABLE)?,
            percent: FILL_FACTOR,
        },
        DdlOp::NoDelete {
            table: id(TABLE)?,
            app_role: app_role.clone(),
        },
    ])
}

/// zn-sql's sequence migration: `sql-0010-sequence-counter`, the counter table, and `zn_guard`
/// replaced so it raises `ZNV07` too (after `sql-0002-guard`, [`crate::wave::framework_migrations`]).
///
/// # Errors
/// Never in practice (see [`table`]).
pub fn framework_migrations(app_role: &AppRole) -> Result<Vec<FrameworkMigration>, String> {
    let mut ops = table(app_role).map_err(|e| e.to_string())?;
    ops.push(crate::wave::function(app_role).map_err(|e| e.to_string())?);
    Ok(vec![FrameworkMigration { id: MIGRATION, ops }])
}

#[cfg(test)]
mod tests;

// ── The date fill in the assigning write (docs/decisions.md 7.17 part 2) ──

/// An insert's fill of a series date: `column` written as the tenant's today where its value is
/// NULL, in the rows `rows` flags (by index; those that draw at this insert).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertFill {
    pub column: Ident,
    pub rows: Vec<bool>,
}

/// An update's fill of a series date: `column` set to the tenant's today where it would be NULL
/// after the update, on the rows a `when` of `when` picks (its number still null and its enum,
/// after the update, at one of the values), in a `CASE` of the update's `SET`, so other rows keep
/// their date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateFill {
    pub column: Ident,
    pub when: Vec<FillWhen>,
}

/// One numbered field whose `when` assignment fills an [`UpdateFill`]'s date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillWhen {
    /// The numbered column, still null on a row that draws.
    pub number: Ident,
    /// The `when` enum column and its values.
    pub enum_column: Ident,
    pub values: Vec<String>,
}

/// Per column of `columns`, the rows a fill flags; `ZN-S350` for a fill of a column not written or
/// of another number of rows, or two fills of one column.
pub(crate) fn fill_rows<'f>(
    columns: &[Ident],
    rows: usize,
    fill: &'f [InsertFill],
) -> Result<Vec<Option<&'f [bool]>>, RenderError> {
    let mut out: Vec<Option<&[bool]>> = vec![None; columns.len()];
    for f in fill {
        let Some(i) = columns.iter().position(|c| *c == f.column) else {
            return Err(refused(format!(
                "a date fill of {}, which the insert does not write",
                f.column.as_str()
            )));
        };
        if f.rows.len() != rows || out[i].is_some() {
            return Err(refused(format!(
                "a date fill of {} for {} rows of {rows}, or twice",
                f.column.as_str(),
                f.rows.len()
            )));
        }
        out[i] = Some(f.rows.as_slice());
    }
    Ok(out)
}

/// Whether row `row` of column `col` is filled.
pub(crate) fn filled(fills: &[Option<&[bool]>], col: usize, row: usize) -> bool {
    fills
        .get(col)
        .copied()
        .flatten()
        .and_then(|rows| rows.get(row))
        .copied()
        .unwrap_or(false)
}

/// A value of an insert's row: `COALESCE(<value>, <today>)` when `fill`, else the value or `NULL`.
pub(crate) fn cell(w: &mut Writer, v: Option<&Value>, fill: bool) {
    if fill {
        w.push("COALESCE(");
    }
    match v {
        Some(v) => w.value(v),
        None if fill => w.push("NULL::date"),
        None => w.push("NULL"),
    }
    if fill {
        w.push(", ");
        w.push(today());
        w.push(")");
    }
}

/// `ZN-S350` for a fill without a `when`, or two fills of one column.
pub(crate) fn check_fills(fill: &[UpdateFill]) -> Result<(), RenderError> {
    for (i, f) in fill.iter().enumerate() {
        if f.when.is_empty() || f.when.iter().any(|w| w.values.is_empty()) {
            return Err(refused(format!(
                "a date fill of {} without its condition",
                f.column.as_str()
            )));
        }
        if fill[..i].iter().any(|g| g.column == f.column) {
            return Err(refused(format!("two date fills of {}", f.column.as_str())));
        }
    }
    Ok(())
}

/// The value column `c` holds after an update: the row's new value, NULL, or the stored one.
fn after_update(
    c: &Ident,
    alias: &Ident,
    columns: &[Ident],
    kinds: &[Option<crate::param::Kind>],
    rows: &str,
) -> String {
    match columns.iter().position(|x| x == c) {
        Some(i) if kinds.get(i).copied().flatten().is_some() => {
            format!("{rows}.\"{}\"", c.as_str())
        }
        Some(_) => "NULL".to_owned(),
        None => qualified(alias.as_str(), c),
    }
}

/// `CASE WHEN <a when picks the row> THEN COALESCE(<date after>, <today>) ELSE <date after> END`.
pub(crate) fn fill_set(
    w: &mut Writer,
    f: &UpdateFill,
    alias: &Ident,
    columns: &[Ident],
    kinds: &[Option<crate::param::Kind>],
    rows: &str,
) {
    let date = after_update(&f.column, alias, columns, kinds, rows);
    w.push("CASE WHEN ");
    for (i, when) in f.when.iter().enumerate() {
        if i > 0 {
            w.push(" OR ");
        }
        let _ = write!(
            w.sql,
            "({} IS NULL AND ({})::text = ANY(",
            qualified(alias.as_str(), &when.number),
            after_update(&when.enum_column, alias, columns, kinds, rows)
        );
        w.bound(Value::Text(text_array(&when.values)), "text", "[]))");
    }
    let _ = write!(w.sql, " THEN COALESCE({date}, {}) ELSE {date} END", today());
}

impl crate::Tx {
    /// [`crate::Tx::insert`] with the series dates `fill` names filled with the tenant's today.
    ///
    /// # Errors
    /// As [`crate::Tx::insert`]; `ZN-S350` a malformed fill.
    pub async fn insert_filling(
        &self,
        q: &crate::query::Insert,
        fill: &[InsertFill],
    ) -> Result<Vec<crate::Row>, crate::DbError> {
        if fill.is_empty() {
            return self.insert(q).await;
        }
        let rows = self
            .rows(q.tenant, crate::render::insert_with(q, fill, &[]))
            .await?;
        if q.returning.is_empty() {
            return Ok(rows);
        }
        crate::db::in_insert_order(rows, q.rows.len())
    }

    /// [`crate::Tx::insert_filling`] with the reference cells `guard` names checked against the records being
    /// deleted inside the insert ([`crate::cascade::InsertGuard`]).
    ///
    /// # Errors
    /// As [`crate::Tx::insert_filling`]; `ZN-S317` a malformed guard; `23503` (a database error) when a
    /// guarded reference names a record being deleted, as for a missing one.
    pub async fn insert_guarded(
        &self,
        q: &crate::query::Insert,
        fill: &[InsertFill],
        guard: &[crate::cascade::InsertGuard],
    ) -> Result<Vec<crate::Row>, crate::DbError> {
        if guard.is_empty() {
            return self.insert_filling(q, fill).await;
        }
        let rows = self
            .rows(q.tenant, crate::render::insert_with(q, fill, guard))
            .await?;
        if q.returning.is_empty() {
            return Ok(rows);
        }
        crate::db::in_insert_order(rows, q.rows.len())
    }

    /// [`crate::Tx::update`] with the series dates `fill` names filled with the tenant's today.
    ///
    /// # Errors
    /// As [`crate::Tx::update`]; `ZN-S350` a malformed fill.
    pub async fn update_filling(
        &self,
        q: &crate::query::Update,
        fill: &[UpdateFill],
    ) -> Result<u64, crate::DbError> {
        if fill.is_empty() {
            return self.update(q).await;
        }
        if !q.old.is_empty() {
            return Err(crate::DbError::Render(RenderError::WrongMethod(
                "an update returning its old values answers rows: use Tx::update_old",
            )));
        }
        self.count(q.tenant, crate::render::update_with(q, fill))
            .await
    }
}

// ── what a write numbers | docs/decisions.md 7.17 ──

/// One numbered field of one table with the records a write makes due and the numbers it keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Due {
    field: Numbered,
    ids: Vec<i64>,
    /// The ids already in `ids`, so noting a record again is O(1) on a run of any size.
    seen: HashSet<i64>,
    kept: Vec<Kept>,
}

/// What one write numbers at its end, gathered as it writes: per table, per numbered field, the
/// records due for a number (each once) and the numbers it keeps; [`Numbering::draw`] is the draw.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Numbering {
    tables: Vec<(Ident, Vec<Due>)>,
    /// The numbers a caller gave on a create, per model and field: the write's `sequence.explicit`
    /// audit record ([`Numbering::explicit`]).
    given: Vec<Given>,
    /// The user who gave them (none for an operator or a framework run).
    actor: Option<i64>,
}

impl Numbering {
    /// Notes `ids` of `table` for `field`'s draw and keeps `kept`; nothing for neither.
    pub fn add(&mut self, table: &Ident, field: Numbered, ids: &[i64], kept: Vec<Kept>) {
        if ids.is_empty() && kept.is_empty() {
            return;
        }
        let at = if let Some(at) = self.tables.iter().position(|(t, _)| t == table) {
            at
        } else {
            self.tables.push((table.clone(), Vec::new()));
            self.tables.len() - 1
        };
        let due = &mut self.tables[at].1;
        let at = if let Some(at) = due.iter().position(|d| d.field == field) {
            at
        } else {
            due.push(Due {
                field,
                ids: Vec::with_capacity(ids.len()),
                seen: HashSet::with_capacity(ids.len()),
                kept: Vec::new(),
            });
            due.len() - 1
        };
        let d = &mut due[at];
        for &id in ids {
            if d.seen.insert(id) {
                d.ids.push(id);
            }
        }
        d.kept.extend(kept);
    }

    /// Nothing to draw.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    /// The draw of `tenant`.
    #[must_use]
    pub fn draw(&self, tenant: TenantId) -> Draw<'_> {
        Draw {
            tenant,
            tables: self
                .tables
                .iter()
                .map(|(table, due)| {
                    let targets = due
                        .iter()
                        .map(|d| Target {
                            field: &d.field,
                            ids: d.ids.clone(),
                            kept: d.kept.clone(),
                        })
                        .collect();
                    (table.clone(), targets)
                })
                .collect(),
        }
    }
}

/// Whether a record written with `value` in the `when` column (`None`: not written) is due.
fn picks(assign: &Assign, value: Option<&Option<Value>>) -> bool {
    match assign {
        Assign::Create => true,
        Assign::When { values, .. } => {
            matches!(value, Some(Some(Value::Text(v))) if values.contains(v))
        }
    }
}

/// The rows of a create due for `field`'s number: every row on create, or those at a `when` value,
/// but never one that gives its number. `when(row)` reads a row's value of the `when` field and
/// `given(row)` whether it gives a number.
pub fn due_rows<'v>(
    field: &Numbered,
    rows: usize,
    when: impl Fn(usize) -> Option<&'v Option<Value>>,
    given: impl Fn(usize) -> bool,
) -> Vec<bool> {
    (0..rows)
        .map(|r| !given(r) && picks(&field.assign, when(r)))
        .collect()
}

/// The fill of `field`'s series date on a create's `due` rows, when it has a date and any is due.
#[must_use]
pub fn insert_fill(field: &Numbered, due: &[bool]) -> Option<InsertFill> {
    let date = field.date.clone()?;
    due.contains(&true).then(|| InsertFill {
        column: date,
        rows: due.to_vec(),
    })
}

/// Adds `fill` to `fills`: a row is filled when either fills it.
pub fn merge_fill(fills: &mut Vec<InsertFill>, fill: InsertFill) {
    if let Some(f) = fills.iter_mut().find(|f| f.column == fill.column) {
        for (a, b) in f.rows.iter_mut().zip(&fill.rows) {
            *a |= *b;
        }
    } else {
        fills.push(fill);
    }
}

/// The fills of the series dates an update writing `columns` may make due: one per date column, its
/// condition every `when` field of that date the update writes.
pub fn update_fills<'n>(
    fields: impl IntoIterator<Item = &'n Numbered>,
    columns: &[Ident],
) -> Vec<UpdateFill> {
    let mut out: Vec<UpdateFill> = Vec::new();
    for f in fields {
        let (Some(date), Assign::When { column, values }) = (&f.date, &f.assign) else {
            continue;
        };
        if !columns.contains(column) {
            continue;
        }
        let when = FillWhen {
            number: f.column.clone(),
            enum_column: column.clone(),
            values: values.clone(),
        };
        if let Some(u) = out.iter_mut().find(|u| u.column == *date) {
            u.when.push(when);
        } else {
            out.push(UpdateFill {
                column: date.clone(),
                when: vec![when],
            });
        }
    }
    out
}

/// Whether an update of `columns` to `values` makes a record due for `field`'s number: it writes
/// one of the `when` values.
#[must_use]
pub fn update_picks(field: &Numbered, columns: &[Ident], values: &[Option<Value>]) -> bool {
    match &field.assign {
        Assign::Create => false,
        Assign::When { column, .. } => columns
            .iter()
            .position(|c| c == column)
            .is_some_and(|i| picks(&field.assign, values.get(i))),
    }
}

/// Whether an update of `columns` writes a scope field or the date of `field`'s series.
#[must_use]
pub fn moves_series(field: &Numbered, columns: &[Ident]) -> bool {
    columns
        .iter()
        .any(|c| field.scope.contains(c) || field.date.as_ref() == Some(c))
}

// ── a create's numbering and the numbers given | docs/decisions.md 7.17 parts 4 and 5 ──

/// The numbers a caller gave to one numbered field on a create ([`Numbering::give`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Given {
    model: String,
    field: String,
    ids: Vec<i64>,
    kept: usize,
}

/// The rows of a create due for `field`'s number ([`due_rows`]), with its series date's fill merged
/// into `fills` ([`insert_fill`], [`merge_fill`]); `true` beside them when the date is filled, so the
/// caller gives every row the date column. The one step every create path (the record API, shipped
/// data) runs per numbered field.
pub fn create_due<'v>(
    field: &Numbered,
    rows: usize,
    when: impl Fn(usize) -> Option<&'v Option<Value>>,
    given: impl Fn(usize) -> bool,
    fills: &mut Vec<InsertFill>,
) -> (Vec<bool>, bool) {
    let due = due_rows(field, rows, when, given);
    let filled = match insert_fill(field, &due) {
        Some(fill) => {
            merge_fill(fills, fill);
            true
        }
        None => false,
    };
    (due, filled)
}

impl Numbering {
    /// Notes a create of `table` for `field`: the inserted `ids` (in row order) that are `due`, and
    /// the numbers the rows gave (`given(row)`, the row's value of the field), kept when their text
    /// matches the format. Answers the ids of the rows that gave a number and how many of those
    /// matched ([`Numbering::give`]).
    pub fn created<'v>(
        &mut self,
        table: &Ident,
        field: Numbered,
        (due, ids): (&[bool], &[i64]),
        given: impl Fn(usize) -> Option<&'v Value>,
    ) -> (Vec<i64>, usize) {
        let picked: Vec<i64> = ids
            .iter()
            .zip(due)
            .filter(|(_, d)| **d)
            .map(|(id, _)| *id)
            .collect();
        let mut gave = Vec::new();
        let mut kept = Vec::new();
        for (row, &id) in ids.iter().enumerate() {
            let Some(value) = given(row) else {
                continue;
            };
            gave.push(id);
            if let Value::Text(text) = value
                && let Some(k) = self::kept(id, &field.parts, text)
            {
                kept.push(k);
            }
        }
        let matched = kept.len();
        self.add(table, field, &picked, kept);
        (gave, matched)
    }

    /// Notes the numbers the user `actor` gave to `model`'s `field` on records `ids`, `kept` of them
    /// matching the format, for the write's `sequence.explicit` record; nothing for no ids.
    pub fn give(&mut self, actor: Option<i64>, model: &str, field: &str, ids: &[i64], kept: usize) {
        if ids.is_empty() {
            return;
        }
        self.actor = actor;
        if let Some(g) = self
            .given
            .iter_mut()
            .find(|g| g.model == model && g.field == field)
        {
            g.ids.extend_from_slice(ids);
            g.kept += kept;
        } else {
            self.given.push(Given {
                model: model.to_owned(),
                field: field.to_owned(),
                ids: ids.to_vec(),
                kept,
            });
        }
    }

    /// The write's `sequence.explicit` record by the user who gave the numbers, through `via`
    /// (docs/decisions.md 7.17 part 5): `None` when no number was given. A write a tool made for
    /// an `operator` (`cli:<operator>`) names it as `via` and has no actor, as the user records of
    /// that write do (7.7 "Who and how").
    ///
    /// # Errors
    /// `ZN-A562` as [`crate::audit::Body::sequence_explicit`].
    #[must_use]
    pub fn explicit(
        &self,
        via: crate::audit::Via,
        operator: Option<&crate::audit::Via>,
    ) -> Option<Result<crate::audit::Body, crate::audit::AuditError>> {
        if self.given.is_empty() {
            return None;
        }
        let given: Vec<crate::audit::GivenNumbers<'_>> = self
            .given
            .iter()
            .map(|g| crate::audit::GivenNumbers {
                model: &g.model,
                field: &g.field,
                ids: &g.ids,
                kept: g.kept,
            })
            .collect();
        let (actor, via) = match operator {
            Some(operator) => (None, operator.clone()),
            None => (self.actor, via),
        };
        Some(crate::audit::Body::sequence_explicit(actor, via, &given))
    }
}

// ── the draw's answer | #557 ──

/// What a draw answered ([`draw`]'s one row): the records it numbered (a record with two numbered
/// fields once) and the numbers it gave per [`Kind`] (that record twice).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Drawn {
    pub numbered: u64,
    pub gapless: u64,
    pub fast: u64,
}

/// Decodes the rows a draw answered.
///
/// # Errors
/// `ZN-S322` (`DbError::Decode`) for anything but one row of `refused`, `numbered`, `gapless` and
/// `fast`, the three counts zero or more.
pub fn drawn(rows: &[crate::db::Row]) -> Result<Drawn, crate::DbError> {
    let bad = || crate::DbError::Decode("a sequence draw answered another shape".to_owned());
    let [row] = rows else {
        return Err(bad());
    };
    if row.len() != 4 {
        return Err(bad());
    }
    let count = |at: usize| match row.get(at) {
        Some(Some(Value::Int(n))) => u64::try_from(*n).map_err(|_| bad()),
        _ => Err(bad()),
    };
    Ok(Drawn {
        numbered: count(1)?,
        gapless: count(2)?,
        fast: count(3)?,
    })
}

// ── The day a create's computes read | docs/decisions.md 7.17 part 2 ──

impl crate::Tx {
    /// The tenant's today as the fills of this transaction write it ([`today`]: one expression,
    /// `now()` fixed at the transaction's start), for a create whose stored computes read a series
    /// date before the insert fills it.
    ///
    /// # Errors
    /// The transaction's errors.
    pub async fn today(&self) -> Result<Value, crate::DbError> {
        let read = Statement {
            sql: format!("SELECT {}", today()),
            params: Vec::new(),
        };
        let rows = self.rows(self.tenant(), Ok(read)).await?;
        match rows.into_iter().next().and_then(|r| r.into_iter().next()) {
            Some(Some(day @ Value::Date(_))) => Ok(day),
            _ => Err(crate::DbError::Decode(
                "the tenant's today answered another shape".to_owned(),
            )),
        }
    }
}

// ── The two-digit year and a kept number's own date | #1011 ──

impl Numbered {
    /// Whether the number shows only two digits of its period's year, taken from a declared date:
    /// two centuries then print one text while their counters run apart, so the draw takes only
    /// the years [`YEARS_BACK`] before to [`YEARS_AHEAD`] after the tenant's this year, and every
    /// `{yy}` names one of them. Without a reset one counter serves every year and no text repeats;
    /// without a date the year is today's.
    #[must_use]
    pub fn windowed(&self) -> bool {
        self.date.is_some()
            && self.reset != Reset::Never
            && self.parts.contains(&Part::Yy)
            && !self.parts.contains(&Part::Year)
    }
}

/// The rest of `q{i}` up to its join: the period, counter and agreement (`ok`) of each kept number
/// of `v{i}`, its record on `t`. With a declared date the period is the date's and every part the
/// number shows must match it. Without one the number names its own: today says nothing about a
/// number given later, and the record has no date to correct.
fn kept_series(w: &mut Writer, f: &Numbered, i: usize) {
    if f.date.is_some() {
        let date = date_of(f, "t");
        let _ = write!(
            w.sql,
            "COALESCE({}, '') AS \"period\", \"v\".\"n\", ((\"v\".\"year\" IS NULL OR \
             \"v\".\"year\" = extract(year FROM {date})) AND (\"v\".\"yy\" IS NULL OR \"v\".\"yy\" = \
             extract(year FROM {date})::int4 % 100) AND (\"v\".\"month\" IS NULL OR \"v\".\"month\" = \
             extract(month FROM {date})) AND (\"v\".\"day\" IS NULL OR \"v\".\"day\" = extract(day \
             FROM {date}))) IS TRUE AS \"ok\"",
            period_key(f.reset, &date),
        );
        if f.windowed() {
            let _ = write!(w.sql, ", {date} AS \"d\"");
        }
        let _ = write!(w.sql, " FROM \"v{i}\" AS \"v\" JOIN ");
        return;
    }
    let first = format!("(extract(year FROM {})::int4 - {YEARS_BACK})", today());
    // The day is compared with its month's last one, never built into a date: 31 February would
    // raise `22008`. A number that shows no year may name 29 February.
    let _ = write!(
        w.sql,
        "{} AS \"period\", \"v\".\"n\", ((\"v\".\"year\" IS NULL OR \"v\".\"yy\" IS NULL OR \
         \"v\".\"year\" % 100 = \"v\".\"yy\") AND (\"v\".\"month\" IS NULL OR \"v\".\"day\" IS NULL \
         OR \"v\".\"day\" <= extract(day FROM make_date(COALESCE(\"v\".\"y\", 2000), \"v\".\"month\", \
         1) + interval '1 month -1 day'))) IS TRUE AS \"ok\" FROM (SELECT \"v\".*, \
         COALESCE(\"v\".\"year\", {first} + (\"v\".\"yy\" - {first} % 100 + 100) % 100) AS \"y\" FROM \
         \"v{i}\" AS \"v\") AS \"v\" JOIN ",
        parts_key(f.reset),
    );
}

/// [`period_key`] of the date parts a number shows (its resolved year `y`, `month` and `day` on
/// `v`), the same text for the same period. Its parts are there: a format shows its period
/// (`ZN-E432`).
fn parts_key(reset: Reset) -> String {
    let part = |name: &str, width: u8| format!("lpad(\"v\".\"{name}\"::text, {width}, '0')");
    let (year, month, day) = (part("y", 4), part("month", 2), part("day", 2));
    match reset {
        Reset::Never => "''::text".to_owned(),
        Reset::Year => year,
        Reset::Month => format!("{year} || '-' || {month}"),
        Reset::Day => format!("{year} || '-' || {month} || '-' || {day}"),
    }
}

/// The verdicts of the draw over `all` targets (`(i, table, target)`), added in the order they are
/// judged: one rule answers, and each but the last is judged before the counter upsert runs, so a
/// refusal by it waits for no counter. A rule no target can break is left out.
fn verdicts(w: &mut Writer, all: &[(usize, &Ident, &Target<'_>)]) {
    let today = today();
    let outside = format!(
        "extract(year FROM \"d\") NOT BETWEEN extract(year FROM {today}) - {YEARS_BACK} AND \
         extract(year FROM {today}) + {YEARS_AHEAD}"
    );
    let windowed = |t: &Target<'_>| t.field.windowed();
    let dated = |t: &Target<'_>| t.field.date.is_some();
    let rows = |prefix: &str, cond: &str, of: &dyn Fn(&Target<'_>) -> bool| -> Vec<String> {
        all.iter()
            .filter(|(_, _, t)| of(t))
            .map(|(i, _, _)| format!("SELECT \"id\" FROM \"{prefix}{i}\" WHERE {cond}"))
            .collect()
    };
    let mut years = rows("k", &outside, &windowed);
    years.extend(rows("q", &outside, &|t| windowed(t) && !t.kept.is_empty()));
    let judged = [
        (DATE_NULL, rows("k", "\"d\" IS NULL", &|_| true)),
        (YEAR_OUTSIDE, years),
        (KEPT_PERIOD, rows("q", "NOT \"ok\"", &dated)),
        (
            KEPT_PARTS,
            rows("q", "NOT \"ok\"", &|t| !dated(t) && !t.kept.is_empty()),
        ),
        (
            SERIES_MISSED,
            rows("r", "\"num\" IS NULL AND \"d\" IS NOT NULL", &|_| true),
        ),
    ];
    let mut first = true;
    for (rule, ids) in judged {
        if ids.is_empty() {
            continue;
        }
        if !first {
            w.push(" + ");
        }
        first = false;
        let _ = write!(
            w.sql,
            "zn_guard(ARRAY(SELECT \"z\".\"id\" FROM ({}) AS \"z\" ORDER BY \"z\".\"id\" LIMIT 10), \
             '{SERIES_STATE}', 0, {rule})",
            ids.join(" UNION ALL "),
        );
    }
}
