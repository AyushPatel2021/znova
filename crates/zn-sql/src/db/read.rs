//! The answer to a [`Read`]: decoded by the read's own layout, so every value comes back as the same
//! [`Value`] a flat select gives, nested rows included.
//!
//! Answers arrive row by row ([`Sink::read`], `docs/decisions.md` section 3 "Bytes and memory in
//! flight"): each row's wire bytes count against the pool's [`super::DbConfig::answer_bytes`], and a
//! row that would pass it ends the page before it ([`ReadRows::cut`]; the caller continues after the
//! last row kept). The first row is never left out: when it alone is over the budget, its related
//! lists are cut to the largest equal number of rows that fits (they read as `more`), and then its
//! largest values that are not sort keys are left out as [`Deferred`] (their size only), so no record
//! is refused for being big. Each row is charged to the pool's answer memory before it is decoded
//! ([`super::memory`]).
//!
//! The budget counts the answer as the JSON the server writes from it ([`size`]): every value as
//! its JSON text with its key and punctuation, every record's braces, and the side tables and
//! cursors around them. The page's wire bytes stay within the budget too, so the memory a page
//! holds is bounded by it either way. Before a row is decoded only its wire bytes are known, so a
//! row whose wire bytes pass the budget ends the page there; once decoded, a row whose JSON passes
//! it leaves the page after all (never the first), and the JSON is charged to answer memory too,
//! so neither the budget nor the memory counts less than the answer becomes.

use std::future::poll_fn;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures_core::Stream;
use tokio_postgres::{Row as PgRow, RowStream};
use zn_fair::Busy;

use super::memory::{Held, charge, memory_busy};
use super::{Row, chain, decode_row};
use crate::decode::{self, Cell, Raw, Records};
use crate::error::DbError;
use crate::query::{FILE_WIDTH, FileJoin, Nested, Read, RefJoin, Value};

mod size;

use size::Widths;

/// Everything one [`Read`] returns.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReadRows {
    /// The capped count, when the read asked for one.
    pub count: Option<Counted>,
    /// The page, in the root's order.
    pub rows: Vec<ReadRow>,
    /// The page ended before the rows the statement had: the answer budget (bytes, or answer
    /// memory) was reached. More rows may follow the last one.
    pub cut: bool,
    /// The answer's size as the JSON the server writes ([`size`]): its records with their keys,
    /// the side tables and cursors around them, and the envelope (a deferred value counts as its
    /// `null` and its `deferred` entry). At most the byte budget, unless the first row alone is
    /// over it.
    pub bytes: u64,
    /// The answer memory these rows hold; it goes back when the last clone is dropped.
    pub memory: Memory,
}

/// A count stopped at its cap: `n` is at most the cap, and `capped` says more rows match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    pub n: i64,
    pub capped: bool,
}

/// One root row.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadRow {
    /// The root columns, in `root.columns` order; a deferred value is `None` here.
    pub columns: Row,
    /// One per [`Read::refs`], in order.
    pub refs: Vec<Joined>,
    /// One per [`Read::files`], in order: `None` where the column names no file.
    pub files: Vec<Option<FileMeta>>,
    /// One per [`Read::nested`], in order.
    pub nested: Vec<NestedRows>,
    /// Columns left out because they alone were over the answer budget, in column order.
    pub deferred: Vec<Deferred>,
    /// The masks that hide their columns on this row, by index into [`Read::masks`]: those values
    /// are `None` here, and nothing tells whether the record has one.
    pub hidden: Vec<usize>,
}

/// A value left out of an answer for its size: its column (index into the columns it would be in)
/// and its own bytes (on the wire; as JSON it may take more, which is what left it out).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deferred {
    pub column: usize,
    pub bytes: u64,
}

/// The record a `ref` column names, as the caller may see it: no `id` when it names none or one the
/// caller cannot read.
#[derive(Debug, Clone, PartialEq)]
pub struct Joined {
    pub id: Option<i64>,
    /// The display column, when the join has one and the record is visible.
    pub display: Option<Value>,
}

/// The file a `file` column names, with its blob's size and state ([`crate::query::FileJoin`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    pub id: i64,
    /// The name its uploader gave.
    pub name: String,
    /// The type it is served as.
    pub media_type: String,
    /// Its bytes.
    pub size: i64,
    /// Its blob's state (`zn_sql::files::BLOB_STATES`).
    pub state: String,
}

/// The related rows of one root row, at most the nested cap; `more` says the cap (or the answer
/// budget) cut some off.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NestedRows {
    pub rows: Vec<NestedRow>,
    pub more: bool,
}

/// One related row.
#[derive(Debug, Clone, PartialEq)]
pub struct NestedRow {
    /// In `Nested::columns` order; a deferred value is `None` here.
    pub columns: Row,
    /// One per `Nested::refs`, in order.
    pub refs: Vec<Joined>,
    /// One per `Nested::files`, in order: `None` where the column names no file.
    pub files: Vec<Option<FileMeta>>,
    /// Columns left out for their size (only in a page of one list, [`Fit::List`]).
    pub deferred: Vec<Deferred>,
    /// The masks that hide their columns on this row ([`ReadRow::hidden`]), by index into
    /// `Nested::masks` (or `GroupRecords::masks`).
    pub hidden: Vec<usize>,
}

/// The answer memory an answer holds, shared by its clones; equal to any other, since it is not part
/// of the answer's value.
#[derive(Debug, Clone, Default)]
pub struct Memory(Option<Arc<Held>>);

impl PartialEq for Memory {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Memory {
    /// Bytes held now.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.0.as_ref().map_or(0, |h| h.bytes())
    }
}

/// The rows of one [`crate::query::Aggregate`] answered within the budget.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Groups {
    pub rows: Vec<Row>,
    /// The page ended before the groups the statement had (the answer budget).
    pub cut: bool,
    /// The page's size as JSON ([`size::group`]): its groups, envelope and `next` cursor.
    pub bytes: u64,
    pub memory: Memory,
}

/// How the first row of an answer is fitted when it alone is over the byte budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// Related lists may be cut to no rows (they then read as `more`).
    Page,
    /// A page of one related list: the list keeps at least its first row, whose own values are
    /// deferred when needed, so the next page always moves past it.
    List,
}

fn shape(what: &str) -> DbError {
    DbError::Decode(format!("a read answer has another shape: {what}"))
}

/// Result columns each join adds: its id, and its display when it has one.
fn join_width(refs: &[RefJoin]) -> usize {
    refs.iter()
        .map(|r| 1 + usize::from(r.display.is_some()))
        .sum()
}

/// Result columns the joins of a row add: its references' ([`join_width`]), then its files'
/// ([`FILE_WIDTH`] each).
fn joins_width(refs: &[RefJoin], files: &[FileJoin]) -> usize {
    join_width(refs) + FILE_WIDTH * files.len()
}

fn cell(r: &PgRow, i: usize) -> Result<Option<Value>, DbError> {
    r.try_get::<_, Cell>(i)
        .map(|c| c.0)
        .map_err(|e| DbError::Decode(chain(&e)))
}

fn raw(r: &PgRow, i: usize) -> Result<Raw<'_>, DbError> {
    r.try_get::<_, Raw<'_>>(i)
        .map_err(|e| DbError::Decode(chain(&e)))
}

fn bytes(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn cap_of(n: &Nested) -> usize {
    usize::try_from(n.cap).unwrap_or(usize::MAX)
}

fn bad(e: &(dyn std::error::Error + Send + Sync)) -> DbError {
    DbError::Decode(chain(e))
}

/// Takes the joins' values off the front of `values`.
fn joined(
    refs: &[RefJoin],
    values: &mut impl Iterator<Item = Option<Value>>,
) -> Result<Vec<Joined>, DbError> {
    refs.iter()
        .map(|r| {
            let id = match values.next() {
                Some(Some(Value::Int(id))) => Some(id),
                Some(None) => None,
                _ => return Err(shape("a joined id is not an integer")),
            };
            let display = match (&r.display, id) {
                (Some(_), Some(_)) => values.next().flatten(),
                (Some(_), None) => {
                    values.next();
                    None
                }
                (None, _) => None,
            };
            Ok(Joined { id, display })
        })
        .collect()
}

/// One related row from its decoded values.
fn nested_row(
    n: &Nested,
    values: Vec<Option<Value>>,
    deferred: Vec<Deferred>,
) -> Result<NestedRow, DbError> {
    if values.len() != n.columns.len() + joins_width(&n.refs, &n.files) + n.masks.len() {
        return Err(shape("a nested row has another width"));
    }
    let mut values = values.into_iter();
    let columns = values.by_ref().take(n.columns.len()).collect();
    let refs = joined(&n.refs, &mut values)?;
    let files = filed(&n.files, &mut values)?;
    Ok(NestedRow {
        columns,
        refs,
        files,
        deferred,
        hidden: hidden(values),
    })
}

/// Which of `sizes` to leave out, largest first and never a `kept` one (nor one past `kept`), to
/// bring `total` down to `budget`; returns them in column order and the total left.
fn defer(sizes: &[u64], kept: &[bool], mut total: u64, budget: u64) -> (Vec<Deferred>, u64) {
    let mut order: Vec<usize> = (0..sizes.len())
        .filter(|&c| !kept.get(c).copied().unwrap_or(true) && sizes[c] > 0)
        .collect();
    order.sort_by(|a, b| sizes[*b].cmp(&sizes[*a]).then(a.cmp(b)));
    let mut out = Vec::new();
    for c in order {
        if total <= budget {
            break;
        }
        total = total.saturating_sub(sizes[c]);
        out.push(Deferred {
            column: c,
            bytes: sizes[c],
        });
    }
    out.sort_by_key(|d| d.column);
    (out, total)
}

/// The largest `r` from `least` up to `most` for which `total(r)` stays within `budget` (`total`
/// grows with `r`); `least` (or `most` when smaller) when none does.
fn uniform(least: usize, most: usize, budget: u64, total: impl Fn(usize) -> u64) -> usize {
    let mut r = least.min(most);
    while r < most && total(r + 1) <= budget {
        r += 1;
    }
    r
}

/// A row kept: its size as JSON and the values it holds beyond its top-level ones, charged to
/// answer memory once it is decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Kept {
    /// What it adds to the answer as JSON ([`size`]).
    pub(crate) json: u64,
    /// Values decoded inside its related lists (each a slot and a name in the output).
    pub(crate) cells: u64,
}

/// Rows of one answer, taken one at a time within the byte budget.
pub(crate) trait Take {
    /// Whether a row of `wire` bytes may join the page: the page's JSON or wire bytes, whichever
    /// is larger, and `wire` within the budget (the first row always does).
    fn fits(&self, wire: u64) -> bool;
    /// No row kept yet.
    fn is_empty(&self) -> bool;
    /// What decoding `r` takes beyond its wire bytes ([`size::spread`]: its decimals' text),
    /// worked out before it is decoded, so the memory a decode takes is charged and bounded first.
    ///
    /// # Errors
    /// `ZN-S322` for a related list that does not parse.
    fn spread(&mut self, r: &PgRow) -> Result<u64, DbError>;
    /// Decodes one row (`spread` its [`Take::spread`]) and keeps it, or leaves it out (`None`,
    /// never the first row) when its size as JSON passes the budget.
    fn take(&mut self, r: &PgRow, spread: u64) -> Result<Option<Kept>, DbError>;
    /// Gives the last row kept back (its memory was refused).
    fn pop(&mut self);
}

/// How a streamed answer failed: its error, and whether the statement itself failed (its connection
/// then read the statement to its end) or this side did (a row that does not decode, no memory for
/// the first row: the statement's other rows are still on their way).
#[derive(Debug)]
pub(crate) struct Failed {
    pub(crate) error: DbError,
    pub(crate) statement: bool,
}

impl From<Failed> for DbError {
    fn from(f: Failed) -> Self {
        f.error
    }
}

/// One answer being read: its rows, the answer memory it holds and how it waits for more.
pub(crate) struct Sink<T> {
    pub(crate) rows: T,
    held: Option<Held>,
    /// How long a grow waits: zero on a shared reader, whose other reads must not wait behind it.
    wait: Duration,
    /// The most one tenant may hold: a buffered first row is charged at most this.
    tenant_bytes: u64,
    charged: u64,
    /// The bound that refused a grow after the first row, which ended the page there.
    refused: Option<Busy>,
}

impl<T: Take> Sink<T> {
    pub(crate) fn new(rows: T, held: Option<Held>, wait: Duration, tenant_bytes: u64) -> Self {
        Self {
            rows,
            held,
            wait,
            tenant_bytes,
            charged: 0,
            refused: None,
        }
    }

    /// Reads `stream` into the rows until it ends (`false`) or the page ends early (`true`): a row
    /// past the byte budget, or answer memory refused after the first row. The stream is awaited
    /// for nothing else but answer memory, which a shared reader takes without waiting.
    ///
    /// # Errors
    /// The statement's own errors ([`Failed::statement`]), after which its connection is ready for
    /// the next; `ZN-S335` when the first row cannot get its memory and a row that does not decode,
    /// both with rows of the statement left unread.
    pub(crate) async fn read(&mut self, stream: RowStream) -> Result<bool, Failed> {
        self.drain(stream)
            .await
            .map_err(|error| Failed {
                error,
                statement: false,
            })?
            .map_err(|error| Failed {
                error,
                statement: true,
            })
    }

    /// [`Sink::read`]: the statement's errors inside, this side's outside.
    async fn drain(&mut self, stream: RowStream) -> Result<Result<bool, DbError>, DbError> {
        let mut stream = pin!(stream);
        while let Some(row) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let row = match row {
                Ok(row) => row,
                Err(e) => return Ok(Err(e.into())),
            };
            let wire = bytes(row.raw_size_bytes());
            if !self.rows.fits(wire) {
                return Ok(Ok(true));
            }
            // A row whose decimals' text alone passes the budget is never decoded (but the first).
            let spread = self.rows.spread(&row)?;
            if !self.rows.fits(spread) {
                return Ok(Ok(true));
            }
            let first = self.rows.is_empty();
            let (base, cells) = (self.charged, bytes(row.len()));
            if let Some(held) = &mut self.held {
                let decoded = wire.saturating_add(spread);
                let mut target = base.saturating_add(charge(wire, decoded, cells));
                if first {
                    // Already buffered by the driver: charged what the tenant may hold, never
                    // refused for its size.
                    target = target.min(self.tenant_bytes);
                }
                match held.cover(target, self.wait).await {
                    Ok(()) => self.charged = self.charged.max(target),
                    Err(busy) if !first => {
                        self.refused = Some(busy);
                        return Ok(Ok(true));
                    }
                    Err(busy) => return Err(memory_busy(busy, self.wait)),
                }
            }
            let Some(kept) = self.rows.take(&row, spread)? else {
                return Ok(Ok(true));
            };
            let full =
                base.saturating_add(charge(wire, kept.json, cells.saturating_add(kept.cells)));
            if !self.grow(full, first).await? {
                self.rows.pop();
                return Ok(Ok(true));
            }
        }
        Ok(Ok(false))
    }

    /// Raises the charge to `target` once a row is decoded (its JSON and its nested values
    /// known); `false` when a row after the first gets no memory for it.
    ///
    /// # Errors
    /// `ZN-S335` when the first row cannot get it.
    async fn grow(&mut self, mut target: u64, first: bool) -> Result<bool, DbError> {
        let Some(held) = &mut self.held else {
            return Ok(true);
        };
        if target <= self.charged {
            return Ok(true);
        }
        if first {
            target = target.min(self.tenant_bytes.max(self.charged));
        }
        match held.cover(target, self.wait).await {
            Ok(()) => {
                self.charged = self.charged.max(target);
                Ok(true)
            }
            Err(busy) if !first => {
                self.refused = Some(busy);
                Ok(false)
            }
            Err(busy) => Err(memory_busy(busy, self.wait)),
        }
    }

    /// The rows and the memory they hold.
    pub(crate) fn finish(self) -> (T, Memory) {
        (self.rows, Memory(self.held.map(Arc::new)))
    }

    // ── Reads of one budget over several statements (`super::bounded`) ──

    /// Like [`Sink::new`], for a statement after others of the same budget: `held` already
    /// covers `charged` bytes, which this statement's rows add to.
    pub(crate) fn resume(
        rows: T,
        held: Option<Held>,
        wait: Duration,
        tenant_bytes: u64,
        charged: u64,
    ) -> Self {
        Self {
            charged,
            ..Self::new(rows, held, wait, tenant_bytes)
        }
    }

    /// The rows, the memory held, the bytes charged to it, and the bound that refused a grow (the
    /// page then ended early for want of memory, not for its budget).
    pub(crate) fn into_parts(self) -> (T, Option<Held>, u64, Option<Busy>) {
        (self.rows, self.held, self.charged, self.refused)
    }
}

/// Flat rows (an aggregate's groups) within the byte budget, counted as the JSON they become.
pub(crate) struct Flat {
    rows: Vec<Row>,
    /// The envelope and the groups kept, without the `next` cursor.
    body: u64,
    /// The `next` cursor after the last group kept.
    tail: u64,
    /// The wire bytes of the groups kept (also within the budget).
    wire: u64,
    budget: u64,
    /// The size, the cursor before it and the wire bytes of the last group kept, given back by
    /// [`Take::pop`].
    last: (u64, u64, u64),
}

impl Flat {
    pub(crate) fn new(budget: u64) -> Self {
        Self {
            rows: Vec::new(),
            body: size::groups(),
            tail: 0,
            wire: 0,
            budget,
            last: (0, 0, 0),
        }
    }

    fn bytes(&self) -> u64 {
        self.body.saturating_add(self.tail)
    }

    pub(crate) fn groups(self, cut: bool, memory: Memory) -> Groups {
        let bytes = self.bytes();
        Groups {
            rows: self.rows,
            cut,
            bytes,
            memory,
        }
    }
}

impl Take for Flat {
    fn fits(&self, wire: u64) -> bool {
        self.rows.is_empty() || self.bytes().max(self.wire).saturating_add(wire) <= self.budget
    }

    fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn spread(&mut self, r: &PgRow) -> Result<u64, DbError> {
        row_spread(r)
    }

    fn take(&mut self, r: &PgRow, spread: u64) -> Result<Option<Kept>, DbError> {
        if !self.rows.is_empty() && self.body.saturating_add(spread) > self.budget {
            return Ok(None);
        }
        let row = decode_row(r)?;
        let (size, next) = size::group(&row);
        let total = self.body.saturating_add(size).saturating_add(next);
        if !self.rows.is_empty() && total > self.budget {
            return Ok(None);
        }
        let added = total.saturating_sub(self.bytes());
        let wire = bytes(r.raw_size_bytes());
        self.rows.push(row);
        self.last = (size, self.tail, wire);
        self.body = self.body.saturating_add(size);
        self.tail = next;
        self.wire = self.wire.saturating_add(wire);
        Ok(Some(Kept {
            json: added,
            cells: 0,
        }))
    }

    fn pop(&mut self) {
        if self.rows.pop().is_some() {
            self.body = self.body.saturating_sub(self.last.0);
            self.tail = self.last.1;
            self.wire = self.wire.saturating_sub(self.last.2);
        }
        self.last = (0, 0, 0);
    }
}

/// Decodes the rows of `q`'s statement one at a time within `budget` bytes of JSON.
pub(crate) struct Decoder<'q> {
    q: &'q Read,
    /// The count and page marker columns before the root's (two with a count).
    lead: usize,
    width: usize,
    budget: u64,
    fit: Fit,
    /// Per root column: a sort key, never deferred (the next page's cursor is built from it).
    keys: Vec<bool>,
    /// The same per nested column of each nested read.
    nested_keys: Vec<Vec<bool>>,
    /// Per nested read, whether its rows hold a decimal, once a row has shown it
    /// ([`Take::spread`]).
    nested_decimals: Vec<Option<bool>>,
    /// The key widths and bounds the answer's JSON is counted with.
    widths: Widths,
    /// The envelope and the rows kept, without the `next` cursor.
    body: u64,
    /// The `next` cursor after the last row kept.
    tail: u64,
    /// The wire bytes of the rows kept (also within the budget).
    wire: u64,
    out: ReadRows,
    /// The size, the cursor before it and the wire bytes of the last row kept, given back by
    /// [`Take::pop`].
    last: (u64, u64, u64),
}

impl<'q> Decoder<'q> {
    pub(crate) fn new(q: &'q Read, budget: u64, fit: Fit) -> Self {
        let lead = if q.count.is_some() { 2 } else { 0 };
        let keys = q
            .root
            .columns
            .iter()
            .map(|c| q.root.order.iter().any(|o| o.col == *c))
            .collect();
        let nested_keys = q
            .nested
            .iter()
            .map(|n| {
                n.columns
                    .iter()
                    .map(|c| n.order.iter().any(|o| o.col == *c))
                    .collect()
            })
            .collect();
        let widths = Widths::new(q);
        let body = widths.envelope();
        Self {
            q,
            lead,
            width: lead
                + q.root.columns.len()
                + joins_width(&q.refs, &q.files)
                + q.nested.len()
                + q.masks.len(),
            budget,
            fit,
            keys,
            nested_keys,
            nested_decimals: vec![None; q.nested.len()],
            widths,
            body,
            tail: 0,
            wire: 0,
            out: ReadRows {
                bytes: body,
                ..ReadRows::default()
            },
            last: (0, 0, 0),
        }
    }

    /// The answer: `cut` when the page ended early, holding `memory`.
    ///
    /// # Errors
    /// `ZN-S322` when a count was asked and no row carried it.
    pub(crate) fn finish(mut self, cut: bool, memory: Memory) -> Result<ReadRows, DbError> {
        if self.q.count.is_some() && self.out.count.is_none() {
            return Err(shape("no count row"));
        }
        self.out.cut = cut;
        self.out.memory = memory;
        Ok(self.out)
    }

    /// Every value of `r`, as the statement sent it.
    fn whole(&self, r: &PgRow) -> Result<ReadRow, DbError> {
        let q = self.q;
        let mut i = self.lead;
        let mut take = |n: usize| -> Result<Row, DbError> {
            let values = (i..i + n).map(|k| cell(r, k)).collect();
            i += n;
            values
        };
        let columns = take(q.root.columns.len())?;
        let refs = joined(&q.refs, &mut take(join_width(&q.refs))?.into_iter())?;
        let files = filed(&q.files, &mut take(FILE_WIDTH * q.files.len())?.into_iter())?;
        let mut nested = Vec::with_capacity(q.nested.len());
        for (k, n) in q.nested.iter().enumerate() {
            let cell: Records = r.try_get(i + k).map_err(|e| DbError::Decode(chain(&e)))?;
            let mut list = Vec::new();
            for values in cell.0.unwrap_or_default() {
                list.push(nested_row(n, values, Vec::new())?);
            }
            let cap = cap_of(n);
            let more = list.len() > cap;
            list.truncate(cap);
            nested.push(NestedRows { rows: list, more });
        }
        Ok(ReadRow {
            columns,
            refs,
            files,
            nested,
            deferred: Vec::new(),
            hidden: self.hidden(r)?,
        })
    }

    /// The first row of a page, over the budget alone: related lists cut to the largest equal
    /// number of rows that fits, then the largest values that are not sort keys deferred. Returns
    /// the row, its size as JSON and its `next` cursor (above the budget only when its sort keys,
    /// joins and ids alone are).
    fn fitted(&self, r: &PgRow) -> Result<(ReadRow, u64, u64), DbError> {
        let q = self.q;
        let (lead, roots) = (self.lead, q.root.columns.len());
        let joins = joins_width(&q.refs, &q.files);
        let Measured {
            sizes,
            wire,
            fixed,
            lists,
        } = self.measure(r)?;
        let next = self.widths.next_of(&sizes);
        // What the row may take: the budget less the envelope and its cursor.
        let budget = self.budget.saturating_sub(self.body.saturating_add(next));
        let avail: Vec<usize> = lists
            .iter()
            .zip(&q.nested)
            .map(|(l, n)| l.rows.len().min(cap_of(n)))
            .collect();
        let least = usize::from(self.fit == Fit::List);
        let (rows, mut total) = measured_fit(fixed, &lists, &avail, least, budget);
        // A page of one list keeps its first related row: that row's own values go first, the
        // record's (which the page does not show) only if it is still over.
        let mut first_row = None;
        if total > budget
            && self.fit == Fit::List
            && rows > 0
            && let (Some(n), Some(e)) =
                (q.nested.first(), lists.first().and_then(|l| l.rows.first()))
        {
            let (row, left) = self.fitted_nested(n, 0, e.bytes, total, budget)?;
            total = left;
            first_row = Some(row);
        }
        let deferred = if total > budget {
            let savings: Vec<u64> = sizes
                .iter()
                .enumerate()
                .map(|(c, &s)| Widths::saving(self.widths.root(c), s))
                .collect();
            let (deferred, left) = defer(&savings, &self.keys, total, budget);
            total = left;
            own_bytes(deferred, &wire)
        } else {
            Vec::new()
        };
        let mut columns = Vec::with_capacity(roots);
        for c in 0..roots {
            columns.push(if deferred.iter().any(|d| d.column == c) {
                None
            } else {
                cell(r, lead + c)?
            });
        }
        let values = (lead + roots..lead + roots + joins)
            .map(|i| cell(r, i))
            .collect::<Result<Vec<_>, _>>()?;
        let mut values = values.into_iter();
        let refs = joined(&q.refs, &mut values)?;
        let files = filed(&q.files, &mut values)?;
        let mut nested = Vec::with_capacity(q.nested.len());
        for (k, (n, list)) in q.nested.iter().zip(&lists).enumerate() {
            let kept = rows.min(avail[k]);
            let mut out = Vec::with_capacity(kept);
            for (j, e) in list.rows[..kept].iter().enumerate() {
                if k == 0
                    && j == 0
                    && let Some(row) = first_row.take()
                {
                    out.push(row);
                } else {
                    let values = decode::record(e.bytes).map_err(|e| bad(e.as_ref()))?;
                    out.push(nested_row(n, values, Vec::new())?);
                }
            }
            nested.push(NestedRows {
                rows: out,
                more: list.rows.len() > kept,
            });
        }
        Ok((
            ReadRow {
                columns,
                refs,
                files,
                nested,
                deferred,
                hidden: self.hidden(r)?,
            },
            total,
            next,
        ))
    }

    /// The first row of a page of one list, over `budget`: its largest values that are not sort
    /// keys deferred. Returns it and the row's size left.
    fn fitted_nested(
        &self,
        n: &Nested,
        k: usize,
        element: &[u8],
        total: u64,
        budget: u64,
    ) -> Result<(NestedRow, u64), DbError> {
        let fields = decode::fields(element).map_err(|e| bad(e.as_ref()))?;
        let savings: Vec<u64> = fields
            .iter()
            .take(n.columns.len())
            .enumerate()
            .map(|(c, (ty, b))| Widths::saving(self.widths.nested(k, c), size::raw(ty, *b)))
            .collect();
        let wire: Vec<u64> = fields
            .iter()
            .map(|(_, b)| bytes(b.map_or(0, <[u8]>::len)))
            .collect();
        let keys = self.nested_keys.get(k).map_or(&[][..], Vec::as_slice);
        let (deferred, left) = defer(&savings, keys, total, budget);
        let deferred = own_bytes(deferred, &wire);
        let mut values = Vec::with_capacity(fields.len());
        for (c, (ty, b)) in fields.iter().enumerate() {
            values.push(match b {
                Some(b) if !deferred.iter().any(|d| d.column == c) => {
                    Some(decode::decode(ty, b).map_err(|e| bad(e.as_ref()))?)
                }
                _ => None,
            });
        }
        Ok((nested_row(n, values, deferred)?, left))
    }

    /// The sizes `r` is made of as JSON, not decoded: each root column's value, the record
    /// outside its related lists (its values with their keys, its references' `refs` entries
    /// and each list's key), and each related list's rows.
    fn measure<'r>(&self, r: &'r PgRow) -> Result<Measured<'r>, DbError> {
        let q = self.q;
        let (lead, roots) = (self.lead, q.root.columns.len());
        let joins = joins_width(&q.refs, &q.files);
        let mut sizes = Vec::with_capacity(roots);
        let mut wire = Vec::with_capacity(roots);
        let mut fixed = Widths::record();
        for (c, column) in r.columns()[lead..lead + roots].iter().enumerate() {
            let value = raw(r, lead + c)?;
            let n = size::raw(column.type_(), value.0);
            fixed = fixed.saturating_add(self.widths.root(c)).saturating_add(n);
            sizes.push(n);
            wire.push(bytes(value.len()));
        }
        let mut joined = Vec::with_capacity(joins);
        for i in lead + roots..lead + roots + joins {
            joined.push((r.columns()[i].type_().clone(), raw(r, i)?.0));
        }
        fixed = fixed
            .saturating_add(Widths::joins_raw(&q.refs, &q.files, &joined))
            .saturating_add(self.widths.hidden(&self.hidden(r)?));
        let mut lists = Vec::with_capacity(q.nested.len());
        for (k, n) in q.nested.iter().enumerate() {
            fixed = fixed.saturating_add(self.widths.list_key(k));
            let mut rows = Vec::new();
            if let Some(b) = raw(r, lead + roots + joins + k)?.0 {
                for element in decode::elements(b).map_err(|e| bad(e.as_ref()))? {
                    let fields = decode::fields(element).map_err(|e| bad(e.as_ref()))?;
                    rows.push(Element {
                        bytes: element,
                        size: self.widths.element_raw(k, n, &fields),
                        more: self.widths.more_raw(k, &fields),
                    });
                }
            }
            lists.push(List {
                rows,
                more: self.widths.more_raw(k, &[]),
            });
        }
        Ok(Measured {
            sizes,
            wire,
            fixed,
            lists,
        })
    }
}

/// What a row is made of, before it is decoded ([`Decoder::measure`]).
struct Measured<'r> {
    /// Each root column's value as JSON.
    sizes: Vec<u64>,
    /// Each root column's own bytes (what a deferred value reports).
    wire: Vec<u64>,
    /// The record without its related lists' rows: its values with their keys, its references'
    /// entries and each list's key.
    fixed: u64,
    lists: Vec<List<'r>>,
}

/// One related list of a row, not decoded.
struct List<'r> {
    rows: Vec<Element<'r>>,
    /// Its `more` entry when it keeps no row.
    more: u64,
}

/// One related row, not decoded.
struct Element<'r> {
    bytes: &'r [u8],
    /// As a record ([`Widths::element_raw`]).
    size: u64,
    /// The list's `more` entry when the list is cut after this row.
    more: u64,
}

/// The largest equal number of related rows that keeps a row of `fixed` and `lists` (each with
/// `avail` rows at most) within `budget`, at least `least`; with the row's size then. A list that
/// leaves rows out counts its `more` entry.
fn measured_fit(
    fixed: u64,
    lists: &[List<'_>],
    avail: &[usize],
    least: usize,
    budget: u64,
) -> (usize, u64) {
    // prefix[k][j]: the size of list k's first j rows.
    let prefix: Vec<Vec<u64>> = lists
        .iter()
        .zip(avail)
        .map(|(l, &a)| {
            let mut sums = Vec::with_capacity(a + 1);
            sums.push(0u64);
            for e in &l.rows[..a] {
                let upto = sums.last().copied().unwrap_or(0);
                sums.push(upto.saturating_add(e.size));
            }
            sums
        })
        .collect();
    let total_at = |n: usize| {
        prefix
            .iter()
            .zip(avail)
            .zip(lists)
            .fold(fixed, |t, ((p, &a), l)| {
                let kept = n.min(a);
                let more = if kept < l.rows.len() {
                    kept.checked_sub(1)
                        .and_then(|j| l.rows.get(j))
                        .map_or(l.more, |e| e.more)
                } else {
                    0
                };
                t.saturating_add(p[kept]).saturating_add(more)
            })
    };
    let most = avail.iter().copied().max().unwrap_or(0);
    let rows = uniform(least, most, budget, total_at);
    (rows, total_at(rows))
}

impl Take for Decoder<'_> {
    fn fits(&self, wire: u64) -> bool {
        self.out.rows.is_empty() || self.spent().saturating_add(wire) <= self.budget
    }

    fn is_empty(&self) -> bool {
        self.out.rows.is_empty()
    }

    fn spread(&mut self, r: &PgRow) -> Result<u64, DbError> {
        if r.len() != self.width {
            return Err(shape(&format!("{} columns for {}", r.len(), self.width)));
        }
        let lists = self.width - self.q.masks.len() - self.q.nested.len();
        let mut n = 0u64;
        for (i, column) in r.columns().iter().enumerate().take(lists) {
            n = n.saturating_add(size::spread(column.type_(), raw(r, i)?.0));
        }
        for k in 0..self.q.nested.len() {
            // A list whose rows hold no decimal (seen in its first row) is not read again.
            if self.nested_decimals.get(k).copied().flatten() == Some(false) {
                continue;
            }
            let Some(b) = raw(r, lists + k)?.0 else {
                continue;
            };
            let mut seen = None;
            for element in decode::elements(b).map_err(|e| bad(e.as_ref()))? {
                let fields = decode::fields(element).map_err(|e| bad(e.as_ref()))?;
                seen = Some(
                    fields
                        .iter()
                        .any(|(ty, _)| *ty == tokio_postgres::types::Type::NUMERIC),
                );
                for (ty, b) in &fields {
                    n = n.saturating_add(size::spread(ty, *b));
                }
            }
            if let (Some(seen), Some(slot)) = (seen, self.nested_decimals.get_mut(k)) {
                *slot = Some(seen);
            }
        }
        Ok(n)
    }

    fn take(&mut self, r: &PgRow, spread: u64) -> Result<Option<Kept>, DbError> {
        if r.len() != self.width {
            return Err(shape(&format!("{} columns for {}", r.len(), self.width)));
        }
        if let (Some(cap), None) = (self.q.count, self.out.count) {
            let Some(Value::Int(n)) = cell(r, 0)? else {
                return Err(shape("the count is not an integer"));
            };
            let cap = i64::from(cap);
            self.out.count = Some(Counted {
                n: n.min(cap),
                capped: n > cap,
            });
        }
        // With a count, an empty page is one row whose page marker is NULL: nothing to write.
        if self.lead > 0 && cell(r, 1)?.is_none() {
            return Ok(Some(Kept::default()));
        }
        let wire = bytes(r.raw_size_bytes());
        let first = self.out.rows.is_empty();
        // What decoding the row takes (its wire bytes and its decimals' text) must fit beside the
        // page, or it is fitted from its wire form (the first row) or left for the next page.
        if self.spent().saturating_add(wire).saturating_add(spread) <= self.budget {
            let row = self.whole(r)?;
            let size = self.widths.row(&row);
            let next = self.widths.next(&row);
            if self.body.saturating_add(size).saturating_add(next) <= self.budget {
                let cells = nested_cells(&row);
                let json = self.keep(row, size, next, wire);
                return Ok(Some(Kept { json, cells }));
            }
        }
        if !first {
            return Ok(None);
        }
        let (row, size, next) = self.fitted(r)?;
        let cells = nested_cells(&row);
        let json = self.keep(row, size, next, wire);
        Ok(Some(Kept { json, cells }))
    }

    fn pop(&mut self) {
        if self.out.rows.pop().is_some() {
            self.body = self.body.saturating_sub(self.last.0);
            self.tail = self.last.1;
            self.wire = self.wire.saturating_sub(self.last.2);
            self.out.bytes = self.body.saturating_add(self.tail);
        }
        self.last = (0, 0, 0);
    }
}

impl Decoder<'_> {
    /// The masks that hide their columns on the row `r`, read from its last values.
    fn hidden(&self, r: &PgRow) -> Result<Vec<usize>, DbError> {
        let flags = (self.width - self.q.masks.len()..self.width)
            .map(|i| cell(r, i))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(hidden(flags.into_iter()))
    }

    /// What the page holds against the budget: its JSON or its wire bytes, whichever is larger.
    fn spent(&self) -> u64 {
        self.out.bytes.max(self.wire)
    }

    /// Keeps `row` of `size` as JSON and `wire` bytes, followed by a `next` cursor of `next`;
    /// returns what the answer grew by.
    fn keep(&mut self, row: ReadRow, size: u64, next: u64, wire: u64) -> u64 {
        let before = self.out.bytes;
        self.wire = self.wire.saturating_add(wire);
        self.last = (size, self.tail, wire);
        self.body = self.body.saturating_add(size);
        self.tail = next;
        self.out.bytes = self.body.saturating_add(self.tail);
        self.out.rows.push(row);
        self.out.bytes.saturating_sub(before)
    }
}

/// Decodes every row of `q`'s statement, with no byte budget (a wave's read, already received).
pub(crate) fn decode(q: &Read, rows: &[PgRow]) -> Result<ReadRows, DbError> {
    let mut d = Decoder::new(q, u64::MAX, Fit::Page);
    for r in rows {
        d.take(r, 0)?;
    }
    d.finish(false, Memory::default())
}

/// Values a row holds inside its related lists.
fn nested_cells(row: &ReadRow) -> u64 {
    row.nested
        .iter()
        .flat_map(|n| &n.rows)
        .map(|n| bytes(n.columns.len() + 2 * n.refs.len() + FILE_WIDTH * n.files.len()))
        .sum()
}

/// `deferred` with each value's own bytes (`wire`, by column) in place of its size.
fn own_bytes(mut deferred: Vec<Deferred>, wire: &[u64]) -> Vec<Deferred> {
    for d in &mut deferred {
        d.bytes = wire.get(d.column).copied().unwrap_or(d.bytes);
    }
    deferred
}

/// What decoding the flat row `r` takes beyond its wire bytes ([`size::spread`] of each value).
///
/// # Errors
/// `ZN-S322` for a value that does not read.
pub(crate) fn row_spread(r: &PgRow) -> Result<u64, DbError> {
    let mut n = 0u64;
    for (i, column) in r.columns().iter().enumerate() {
        n = n.saturating_add(size::spread(column.type_(), raw(r, i)?.0));
    }
    Ok(n)
}

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

/// Takes the file joins' values off the front of `values` ([`FILE_WIDTH`] each): a file, or `None`
/// when all of them are `NULL` (the column names no file).
fn filed(
    files: &[FileJoin],
    values: &mut impl Iterator<Item = Option<Value>>,
) -> Result<Vec<Option<FileMeta>>, DbError> {
    let mut out = Vec::with_capacity(files.len());
    for _ in files {
        let mut next = || values.next().ok_or_else(|| shape("a joined file is short"));
        let (id, name, media_type, size, state) = (next()?, next()?, next()?, next()?, next()?);
        out.push(match (id, name, media_type, size, state) {
            (None, None, None, None, None) => None,
            (
                Some(Value::Int(id)),
                Some(Value::Text(name)),
                Some(Value::Text(media_type)),
                Some(Value::Int(size)),
                Some(Value::Text(state)),
            ) => Some(FileMeta {
                id,
                name,
                media_type,
                size,
                state,
            }),
            _ => return Err(shape("a joined file has another shape")),
        });
    }
    Ok(out)
}

// ── Masked columns (docs/decisions.md section 7 "Masked columns") ──

/// The masks that hide a row, from one value per mask: anything but `true` hides it.
fn hidden(flags: impl Iterator<Item = Option<Value>>) -> Vec<usize> {
    flags
        .enumerate()
        .filter(|(_, shown)| *shown != Some(Value::Bool(true)))
        .map(|(i, _)| i)
        .collect()
}

// ── Flat rows of a framework listing (the audit log's pages, docs/decisions.md 7.7 "Reading") ──

/// The rows of a framework listing answered within the budget, and the answer memory they hold.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    pub(crate) rows: Vec<Row>,
    /// The page ended before the rows the statement had (the byte budget, or answer memory).
    pub(crate) cut: bool,
    /// The page's size as JSON ([`Listed`]).
    pub(crate) bytes: u64,
    pub(crate) memory: Memory,
}

/// Flat rows of a framework listing within the byte budget, each counted as the JSON object it
/// becomes: `per_row` bytes of keys and punctuation, then every value of the row
/// ([`size::value`]; a value the answer leaves out counts too, so the count is never short). The
/// page starts at `envelope` bytes: its own keys and cursor.
pub(crate) struct Listed {
    rows: Vec<Row>,
    /// The envelope and the rows kept.
    body: u64,
    /// The wire bytes of the rows kept (also within the budget).
    wire: u64,
    budget: u64,
    per_row: u64,
    /// The size and the wire bytes of the last row kept, given back by [`Take::pop`].
    last: (u64, u64),
}

impl Listed {
    pub(crate) fn new(budget: u64, envelope: u64, per_row: u64) -> Self {
        Self {
            rows: Vec::new(),
            body: envelope,
            wire: 0,
            budget,
            per_row,
            last: (0, 0),
        }
    }

    pub(crate) fn listing(self, cut: bool, memory: Memory) -> Listing {
        Listing {
            rows: self.rows,
            cut,
            bytes: self.body,
            memory,
        }
    }
}

impl Take for Listed {
    fn fits(&self, wire: u64) -> bool {
        self.rows.is_empty() || self.body.max(self.wire).saturating_add(wire) <= self.budget
    }

    fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn spread(&mut self, r: &PgRow) -> Result<u64, DbError> {
        row_spread(r)
    }

    fn take(&mut self, r: &PgRow, spread: u64) -> Result<Option<Kept>, DbError> {
        if !self.rows.is_empty() && self.body.saturating_add(spread) > self.budget {
            return Ok(None);
        }
        let row = decode_row(r)?;
        let size = row
            .iter()
            .map(|v| size::value(v.as_ref()).saturating_add(1))
            .fold(self.per_row, u64::saturating_add);
        if !self.rows.is_empty() && self.body.saturating_add(size) > self.budget {
            return Ok(None);
        }
        let wire = bytes(r.raw_size_bytes());
        self.rows.push(row);
        self.last = (size, wire);
        self.body = self.body.saturating_add(size);
        self.wire = self.wire.saturating_add(wire);
        Ok(Some(Kept {
            json: size,
            cells: 0,
        }))
    }

    fn pop(&mut self) {
        if self.rows.pop().is_some() {
            self.body = self.body.saturating_sub(self.last.0);
            self.wire = self.wire.saturating_sub(self.last.1);
        }
        self.last = (0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Ident;
    use crate::query::{Col, Cond, TableRef};

    fn join(display: bool) -> RefJoin {
        let id = |s: &str| Ident::new(s).unwrap_or_else(|e| panic!("{e}"));
        RefJoin {
            column: Col {
                alias: id("t0"),
                column: id("group"),
            },
            from: TableRef {
                table: id("demo_group"),
                alias: id("r1"),
            },
            filter: Cond::True,
            display: display.then(|| id("name")),
            inner: false,
        }
    }

    #[test]
    fn joins_take_their_columns_in_order() {
        let refs = [join(true), join(false), join(true)];
        assert_eq!(join_width(&refs), 5);
        let values = vec![
            Some(Value::Int(4)),
            Some(Value::Text("red".into())),
            None,
            None,
            // A hidden record's display is dropped even if a value were there.
            Some(Value::Text("stray".into())),
        ];
        let got = joined(&refs, &mut values.into_iter());
        assert_eq!(
            got,
            Ok(vec![
                Joined {
                    id: Some(4),
                    display: Some(Value::Text("red".into()))
                },
                Joined {
                    id: None,
                    display: None
                },
                Joined {
                    id: None,
                    display: None
                },
            ])
        );
        let bad = joined(&refs[..1], &mut vec![Some(Value::Bool(true))].into_iter());
        assert_eq!(bad.err().map(|e| e.code()), Some("ZN-S322"));
        let short = joined(&refs[..1], &mut Vec::new().into_iter());
        assert_eq!(short.err().map(|e| e.code()), Some("ZN-S322"));
    }

    #[test]
    fn the_largest_values_that_are_not_keys_are_deferred_first() {
        let sizes = [8, 900, 500, 0, 700];
        let keys = [true, false, false, false, true];
        // 2,108 bytes against a budget of 1,000: the 900 goes, then the 500; the key stays.
        let (out, left) = defer(&sizes, &keys, 2108, 1000);
        assert_eq!(
            out,
            [
                Deferred {
                    column: 1,
                    bytes: 900
                },
                Deferred {
                    column: 2,
                    bytes: 500
                }
            ]
        );
        assert_eq!(left, 708);
        // Within the budget already: nothing goes. Keys alone over it: they stay over.
        assert_eq!(defer(&sizes, &keys, 1000, 1000), (vec![], 1000));
        assert_eq!(defer(&[5000], &[true], 5000, 10), (vec![], 5000));
        // A column past the key list is kept (never deferred blindly).
        assert_eq!(defer(&[5000], &[], 5000, 10), (vec![], 5000));
        // Equal sizes go in column order.
        let (ties, _) = defer(&[10, 10], &[false, false], 20, 10);
        assert_eq!(ties.first().map(|d| d.column), Some(0));
    }

    #[test]
    fn related_lists_keep_the_largest_equal_number_of_rows_that_fits() {
        let total = |r: usize| 100 + 30 * r as u64;
        assert_eq!(uniform(0, 10, 220, total), 4);
        assert_eq!(uniform(0, 10, 219, total), 3);
        assert_eq!(uniform(0, 10, 99, total), 0, "none fits: no rows");
        assert_eq!(uniform(1, 10, 99, total), 1, "a page of one list keeps one");
        assert_eq!(uniform(1, 0, 99, total), 0, "an empty list stays empty");
        assert_eq!(uniform(0, 3, 10_000, total), 3, "all of them when they fit");
    }

    #[test]
    fn memory_is_shared_by_clones_and_never_part_of_equality() {
        let a = ReadRows::default();
        let b = ReadRows {
            bytes: 0,
            ..ReadRows::default()
        };
        assert_eq!(a, b);
        assert_eq!(a.memory.bytes(), 0);
        let f = Flat::new(10);
        assert!(f.is_empty() && f.fits(1_000), "the first row always joins");
        let g = f.groups(true, Memory::default());
        assert!(g.cut && g.rows.is_empty());
    }

    #[test]
    fn a_row_counts_the_values_inside_its_related_lists() {
        let ctl = || Some(Value::Text("\u{1}".into()));
        let nested = NestedRow {
            columns: vec![ctl(), None],
            refs: vec![Joined {
                id: Some(1),
                display: ctl(),
            }],
            files: Vec::new(),
            deferred: Vec::new(),
            hidden: Vec::new(),
        };
        let row = ReadRow {
            columns: vec![Some(Value::Int(1)), ctl()],
            refs: vec![
                Joined {
                    id: Some(2),
                    display: ctl(),
                },
                Joined {
                    id: None,
                    display: None,
                },
            ],
            files: Vec::new(),
            nested: vec![NestedRows {
                rows: vec![nested.clone(), nested],
                more: false,
            }],
            deferred: Vec::new(),
            hidden: Vec::new(),
        };
        // Each related row: two columns and one ref (its id and display).
        assert_eq!(nested_cells(&row), 2 * (2 + 2));
    }

    #[test]
    fn giving_back_from_an_empty_page_changes_nothing() {
        let mut f = Flat::new(10);
        f.pop();
        assert!(f.is_empty());
        // An empty page is its envelope.
        assert_eq!(f.groups(false, Memory::default()).bytes, size::groups());
    }

    // ── File fields ──

    fn photo() -> FileJoin {
        let id = |s: &str| Ident::new(s).unwrap_or_else(|e| panic!("{e}"));
        FileJoin {
            column: Col {
                alias: id("t0"),
                column: id("photo__file"),
            },
            file: id("r2"),
            blob: id("r3"),
        }
    }

    fn meta() -> Vec<Option<Value>> {
        vec![
            Some(Value::Int(9)),
            Some(Value::Text("plan.pdf".into())),
            Some(Value::Text("application/pdf".into())),
            Some(Value::Int(1234)),
            Some(Value::Text("pending".into())),
        ]
    }

    #[test]
    fn files_take_five_values_each_and_none_when_all_are_null() {
        let files = [photo(), photo()];
        assert_eq!(joins_width(&[join(true)], &files), 2 + 2 * FILE_WIDTH);
        let mut values = meta();
        values.extend([None, None, None, None, None]);
        assert_eq!(
            filed(&files, &mut values.into_iter()),
            Ok(vec![
                Some(FileMeta {
                    id: 9,
                    name: "plan.pdf".into(),
                    media_type: "application/pdf".into(),
                    size: 1234,
                    state: "pending".into(),
                }),
                None
            ])
        );
        // A partly empty file, a value of another type and a short row are another shape.
        let mut partly = meta();
        partly[3] = None;
        let mut typed = meta();
        typed[1] = Some(Value::Int(1));
        for bad in [partly, typed, meta()[..4].to_vec()] {
            let got = filed(&files[..1], &mut bad.into_iter());
            assert_eq!(got.err().map(|e| e.code()), Some("ZN-S322"));
        }
    }

    #[test]
    fn a_nested_row_reads_its_files_after_its_references_and_counts_their_cells() {
        let id = |s: &str| Ident::new(s).unwrap_or_else(|e| panic!("{e}"));
        let n = Nested {
            from: TableRef {
                table: id("demo_line"),
                alias: id("n1"),
            },
            columns: vec![Col {
                alias: id("n1"),
                column: id("id"),
            }],
            join: (
                Col {
                    alias: id("n1"),
                    column: id("item"),
                },
                Col {
                    alias: id("t0"),
                    column: id("id"),
                },
            ),
            filter: Cond::True,
            refs: vec![join(false)],
            files: vec![photo()],
            order: Vec::new(),
            cap: 10,
            masks: Vec::new(),
        };
        let mut values = vec![Some(Value::Int(1)), Some(Value::Int(4))];
        values.extend(meta());
        let row = nested_row(&n, values, Vec::new());
        let Ok(row) = row else {
            panic!("{row:?}");
        };
        assert_eq!(row.refs[0].id, Some(4));
        assert_eq!(row.files[0].as_ref().map(|f| f.id), Some(9));
        let short = nested_row(
            &n,
            vec![Some(Value::Int(1)), Some(Value::Int(4))],
            Vec::new(),
        );
        assert_eq!(short.err().map(|e| e.code()), Some("ZN-S322"));
        let page = ReadRow {
            columns: vec![Some(Value::Int(1))],
            refs: Vec::new(),
            files: Vec::new(),
            nested: vec![NestedRows {
                rows: vec![row],
                more: false,
            }],
            deferred: Vec::new(),
            hidden: Vec::new(),
        };
        // One column, one ref (two values) and one file (five).
        assert_eq!(nested_cells(&page), 1 + 2 + 5);
    }
}

// ── The grouped records read (docs/decisions.md 4.2 part 3, #602) ──
mod grouped;
pub(crate) use grouped::Grouped;
pub use grouped::{GroupRow, GroupedRows};
