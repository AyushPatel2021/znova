//! Bulk inserts of one page: a tree of models (a root, its children, theirs), each model's rows sent
//! as one array per column and written by one statement whatever the row count, returning the
//! page's id runs (docs/decisions.md 7.26 part 6, "As built (DD3)", #524).
//!
//! The statement ([`crate::render::bulk_insert`]) is one data-modifying `WITH` per page:
//!
//! ```text
//! WITH "zn$m0" AS (MERGE INTO <root> USING (SELECT "zn$u"."zn$n" AS "zn$n", "zn$u"."c" AS "c", ...
//!     FROM unnest($2::int8[], $3::text[], ...) WITH ORDINALITY AS "zn$u" ("c", ..., "zn$n"))
//!     AS "zn$rows" ON FALSE WHEN NOT MATCHED THEN INSERT ("tenant_id", "c", ...)
//!     VALUES ($1::int8, "zn$rows"."c", ...) RETURNING "zn$rows"."zn$n", <root>."id"),
//!   "zn$m1" AS (MERGE INTO <child> USING (SELECT ..., "zn$p"."id" AS "zn$parent" FROM unnest(...,
//!     $k::int8[]) WITH ORDINALITY AS "zn$u" (..., "zn$pos", "zn$n") JOIN "zn$m0" AS "zn$p" ON
//!     "zn$p"."zn$n" = "zn$u"."zn$pos" ORDER BY "zn$u"."zn$n") AS "zn$rows" ON FALSE WHEN NOT
//!     MATCHED THEN INSERT (..., <parent column>) VALUES (..., "zn$rows"."zn$parent") RETURNING ...),
//!   "zn$r0" AS (<the runs of "zn$m0">), "zn$r1" AS (...),
//!   ["zn$w0" AS (INSERT INTO <runs table> ... SELECT ... FROM "zn$r0")]
//! SELECT "m", "first", "first_id", "length" FROM "zn$r0" UNION ALL ... ORDER BY 1, 2
//! ```
//!
//! Why `MERGE` (B1): `INSERT ... RETURNING` cannot name the source's ordinal, and Postgres promises
//! no order of the rows it returns; `MERGE ... RETURNING` names `"zn$rows"."zn$n"` (Postgres 17 and
//! later, also inside `WITH`), so each id is tied to its row's position. `ON FALSE` never probes an
//! index. The source alias stays `"zn$rows"` and its columns keep their names, so money fits,
//! same-row formulas, series date fills and cascade guards render as in [`crate::render::insert`].
//! Every column is one array parameter of its declared kind ([`BulkModel::kinds`]), so the text and
//! the number of parameters depend only on the shape, never on the rows: one text per shape, no
//! 65,535-parameter split. `Tx::rows` sends it with `query_typed`, an unnamed statement planned on
//! every call; a prepared statement cache added later must keep this statement on custom plans.
//!
//! Round trips (rule 17): one statement per page, whatever its rows and models; with the caller's
//! `BEGIN` and `COMMIT` pipelined, one round trip. Rows are never capped here: the caller pages, and
//! the page's statement runs under the caller's lane timeout. A page whose parameters would not fit
//! one protocol message is refused before anything is sent (`ZN-S319`, [`MAX_PAGE_BYTES`]).

use crate::cascade::InsertGuard;
use crate::error::DbError;
use crate::ident::Ident;
pub use crate::param::Kind;
use crate::query::{Insert, TenantId, Value};
use crate::sequence::InsertFill;

/// One page of a bulk insert: its models in order, each parent before its children.
#[derive(Debug, Clone, PartialEq)]
pub struct Bulk {
    pub tenant: TenantId,
    /// The first is the page's root and holds at least one row (`ZN-S302`); a later model may be
    /// empty (its CTE stays and inserts nothing, so the text never depends on the data).
    pub models: Vec<BulkModel>,
}

/// One model of a [`Bulk`]: its rows as an [`Insert`] (row-major, `tenant` the bulk's, `returning`
/// empty: the statement answers id runs), the kind of each of its columns, the series dates its
/// rows fill and the references its rows guard, as [`crate::Tx::insert_guarded`] takes them.
#[derive(Debug, Clone, PartialEq)]
pub struct BulkModel {
    pub insert: Insert,
    /// One per column of `insert.columns`: every value of that column is of this kind (`ZN-S308`
    /// otherwise), and a column NULL in every row is still sent as an array of it.
    pub kinds: Vec<Kind>,
    pub fill: Vec<InsertFill>,
    pub guard: Vec<InsertGuard>,
    pub parent: Option<Parent>,
    pub runs: Option<RunsInto>,
}

/// The parent of each row of a model: `column` (not in the insert's columns) is written with the id
/// of row `positions[row]` (1-based) of the earlier model `model`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parent {
    pub model: usize,
    pub column: Ident,
    pub positions: Vec<i64>,
}

/// A tenant table the model's id runs are also written into, in the same statement: per run a row
/// `("tenant_id", <keys>, "first_item", "first_id", "length")`, `first_item` the item index of the
/// run's first row (`first_item` here is the index of the page's first row). DD5 points it at its
/// run's id map (docs/decisions.md 7.26 part 6, "Id runs, kept in the database").
#[derive(Debug, Clone, PartialEq)]
pub struct RunsInto {
    pub table: Ident,
    pub keys: Vec<(Ident, Value)>,
    pub first_item: i64,
}

/// A run of a model's rows whose ids are consecutive: rows `first .. first + length` (1-based
/// positions in the page) got ids `first_id .. first_id + length`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdRun {
    pub model: usize,
    pub first: i64,
    pub first_id: i64,
    pub length: i64,
}

impl IdRun {
    /// The id of the row at position `ord`, when this run holds it.
    #[must_use]
    pub fn id_of(&self, ord: i64) -> Option<i64> {
        let past = self.first.checked_add(self.length)?;
        if ord < self.first || ord >= past {
            return None;
        }
        self.first_id.checked_add(ord - self.first)
    }
}

/// The most bytes a bulk page's parameters may take in its `Bind` message (each value with its
/// length word, and its format code): Postgres reads no message above `MaxAllocSize` less one byte
/// (1 GiB less two bytes, `PQ_LARGE_MESSAGE_LIMIT`) and drops the connection instead, so a page
/// above this is refused before anything is sent (`ZN-S319`), whatever each array's own size. 64
/// bytes are kept for the message's own head (its length, the portal and statement names, the
/// counts and the result formats: 14 bytes as sent today). A hard limit of the server mirrored as
/// a constant, like [`crate::render::MAX_PARAMS`], not a protection setting.
pub const MAX_PAGE_BYTES: usize = 1_073_741_823 - 1 - 64;

impl crate::Tx {
    /// Inserts the page `q` in one statement and answers its id runs, by model then position;
    /// every model's runs cover its rows `1..=rows` exactly once.
    ///
    /// # Errors
    /// The render errors of [`crate::render::bulk_insert`] (nothing sent); `ZN-S323` another
    /// tenant than the transaction's; as [`crate::Tx::select`] (`ZN-S321` a refused row, the whole
    /// page rolled back with the transaction); `ZN-S322` runs that do not cover each model's rows
    /// once.
    pub async fn bulk_insert(&self, q: &Bulk) -> Result<Vec<IdRun>, DbError> {
        let rows = self.rows(q.tenant, crate::render::bulk_insert(q)).await?;
        runs_of(&rows, q)
    }
}

/// The runs a bulk insert answered, checked against the page's rows per model.
fn runs_of(rows: &[crate::Row], q: &Bulk) -> Result<Vec<IdRun>, DbError> {
    let bad = |why: &str| DbError::Decode(format!("a bulk insert answered {why}"));
    let mut runs = Vec::with_capacity(rows.len());
    for r in rows {
        let [
            Some(Value::Int(m)),
            Some(Value::Int(first)),
            Some(Value::Int(first_id)),
            Some(Value::Int(length)),
        ] = r.as_slice()
        else {
            return Err(bad("a run that is not four integers"));
        };
        let model = usize::try_from(*m).map_err(|_| bad("a negative model"))?;
        runs.push(IdRun {
            model,
            first: *first,
            first_id: *first_id,
            length: *length,
        });
    }
    let mut at = 0;
    for (k, m) in q.models.iter().enumerate() {
        let mut next: i64 = 1;
        while let Some(r) = runs.get(at).filter(|r| r.model == k) {
            if r.first != next || r.length < 1 {
                return Err(bad("runs that do not follow each other"));
            }
            next = next
                .checked_add(r.length)
                .ok_or_else(|| bad("a run past the integers"))?;
            at += 1;
        }
        let rows = i64::try_from(m.insert.rows.len()).map_err(|_| bad("too many rows"))?;
        if next - 1 != rows {
            return Err(bad("runs that do not cover the model's rows"));
        }
    }
    if at != runs.len() {
        return Err(bad("a run of no model of the page"));
    }
    Ok(runs)
}

#[cfg(test)]
mod tests;
