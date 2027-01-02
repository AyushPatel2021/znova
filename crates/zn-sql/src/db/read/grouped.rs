//! The answer to a [`GroupedRead`] (docs/decisions.md 4.2 part 3): one row per group, decoded by
//! the read's own layout (its keys, its measures with the count first, its `ref` keys and its
//! records' array), within the answer's byte budget like every read (section 3 "Bytes and memory in
//! flight").
//!
//! Groups are kept whole: a group whose answer would pass the budget ends the page before it
//! ([`GroupedRows::cut`]), and the caller continues after the last group kept. The first group is
//! never left out: when it alone is over the budget, it keeps the records that fit (none, when even
//! its first record does not) and says its records were cut, so its `next` continues from the
//! last one kept. The budget counts the answer as the JSON the server writes from it
//! ([`super::size::GroupWidths`]).

use tokio_postgres::Row as PgRow;

use super::size::GroupWidths;
use super::{
    Joined, Kept, Memory, NestedRow, NestedRows, Take, bad, bytes, cell, filed, hidden, join_width,
    joined, joins_width, raw, shape, size, uniform,
};
use crate::db::Row;
use crate::decode::{self, Records};
use crate::error::DbError;
use crate::query::{FILE_WIDTH, GroupRecords, GroupedRead, Value};

/// Every group one [`GroupedRead`] returns.
#[derive(Debug, Default)]
pub struct GroupedRows {
    pub groups: Vec<GroupRow>,
    /// The page ended early, at a group the byte budget or the answer memory had no room for:
    /// the page carries `next` like a full one.
    pub cut: bool,
    /// The answer as JSON, counted from above ([`super::size::GroupWidths`]).
    pub bytes: u64,
    pub memory: Memory,
}

/// One group: its keys, its measures (the count first), the records its `ref` keys name, and its
/// first records; `records.more` says the group holds more than it lists (past the cap, or cut by
/// the byte budget).
#[derive(Debug, Clone, PartialEq)]
pub struct GroupRow {
    pub keys: Row,
    pub values: Row,
    pub key_refs: Vec<Joined>,
    pub records: NestedRows,
}

/// Decodes the groups of `q`'s statement one at a time within `budget` bytes of JSON.
pub(crate) struct Grouped<'q> {
    q: &'q GroupedRead,
    widths: GroupWidths,
    /// Columns per row: keys, measures, `ref` key joins and the records' array.
    width: usize,
    budget: u64,
    /// The envelope and the groups kept, without the page's `next` cursor.
    body: u64,
    /// The page's `next` cursor after the last group kept.
    tail: u64,
    /// The wire bytes of the groups kept.
    wire: u64,
    out: GroupedRows,
    /// The size, the cursor before it and the wire bytes of the last group kept, given back by
    /// [`Take::pop`].
    last: (u64, u64, u64),
}

impl<'q> Grouped<'q> {
    pub(crate) fn new(q: &'q GroupedRead, budget: u64) -> Self {
        let widths = GroupWidths::new(q);
        let body = widths.envelope();
        Self {
            q,
            width: q.groups.group_by.len() + q.groups.measures.len() + join_width(&q.key_refs) + 1,
            widths,
            budget,
            body,
            tail: 0,
            wire: 0,
            out: GroupedRows {
                bytes: body,
                ..GroupedRows::default()
            },
            last: (0, 0, 0),
        }
    }

    /// The answer: `cut` when the page ended early, holding `memory`.
    pub(crate) fn finish(mut self, cut: bool, memory: Memory) -> GroupedRows {
        self.out.cut = cut;
        self.out.memory = memory;
        self.out
    }

    /// The index of the records' array among a row's columns.
    fn list_at(&self) -> usize {
        self.width - 1
    }

    /// A row's keys, measures and `ref` keys.
    fn head(&self, r: &PgRow) -> Result<(Row, Row, Vec<Joined>), DbError> {
        let g = &self.q.groups;
        let (k, m) = (g.group_by.len(), g.measures.len());
        let keys = (0..k).map(|i| cell(r, i)).collect::<Result<Row, _>>()?;
        let values = (k..k + m).map(|i| cell(r, i)).collect::<Result<Row, _>>()?;
        let joins = (k + m..self.list_at())
            .map(|i| cell(r, i))
            .collect::<Result<Vec<_>, _>>()?;
        let key_refs = joined(&self.q.key_refs, &mut joins.into_iter())?;
        Ok((keys, values, key_refs))
    }

    /// Every value of `r`, as the statement sent it.
    fn whole(&self, r: &PgRow) -> Result<GroupRow, DbError> {
        let (keys, values, key_refs) = self.head(r)?;
        let list: Records = r
            .try_get(self.list_at())
            .map_err(|e| DbError::Decode(super::chain(&e)))?;
        let mut rows = Vec::new();
        for values in list.0.unwrap_or_default() {
            rows.push(record(&self.q.records, values)?);
        }
        let cap = usize::try_from(self.q.records.cap).unwrap_or(usize::MAX);
        let more = rows.len() > cap;
        rows.truncate(cap);
        Ok(GroupRow {
            keys,
            values,
            key_refs,
            records: NestedRows { rows, more },
        })
    }

    /// A group's size as JSON, without the page's `next`.
    fn size(&self, g: &GroupRow) -> u64 {
        let rows = g
            .records
            .rows
            .iter()
            .map(|row| self.widths.element(row))
            .fold(0, u64::saturating_add);
        GroupWidths::fixed(&g.keys, &g.values, &g.key_refs)
            .saturating_add(rows)
            .saturating_add(self.widths.next(g.records.more, g.records.rows.last()))
    }

    /// The first group, over the budget alone: its records cut to the most that fit (maybe none),
    /// counted from their wire form before any is decoded. Returns it and its size.
    fn fitted(&self, r: &PgRow, next: u64) -> Result<(GroupRow, u64), DbError> {
        let (keys, values, key_refs) = self.head(r)?;
        let fixed = GroupWidths::fixed(&keys, &values, &key_refs);
        let cap = usize::try_from(self.q.records.cap).unwrap_or(usize::MAX);
        let mut elements = Vec::new();
        if let Some(b) = raw(r, self.list_at())?.0 {
            for element in decode::elements(b).map_err(|e| bad(e.as_ref()))? {
                let fields = decode::fields(element).map_err(|e| bad(e.as_ref()))?;
                let size = self.widths.element_raw(&self.q.records, &fields);
                elements.push((element, fields, size));
            }
        }
        let avail = elements.len().min(cap);
        let total_at = |n: usize| {
            let rows = elements[..n]
                .iter()
                .map(|e| e.2)
                .fold(0, u64::saturating_add);
            let more = n < elements.len();
            let last = n
                .checked_sub(1)
                .and_then(|j| elements.get(j))
                .map(|e| &e.1[..]);
            fixed
                .saturating_add(rows)
                .saturating_add(self.widths.next_raw(more, last))
        };
        let budget = self.budget.saturating_sub(self.body.saturating_add(next));
        let kept = uniform(0, avail, budget, total_at);
        let mut rows = Vec::with_capacity(kept);
        for (element, _, _) in &elements[..kept] {
            let values = decode::record(element).map_err(|e| bad(e.as_ref()))?;
            rows.push(record(&self.q.records, values)?);
        }
        let more = kept < elements.len();
        Ok((
            GroupRow {
                keys,
                values,
                key_refs,
                records: NestedRows { rows, more },
            },
            total_at(kept),
        ))
    }

    /// What the page holds against the budget: its JSON or its wire bytes, whichever is larger.
    fn spent(&self) -> u64 {
        self.out.bytes.max(self.wire)
    }

    /// Keeps `group` of `size` as JSON and `wire` bytes, followed by a page cursor of `next`;
    /// returns what the answer grew by.
    fn keep(&mut self, group: GroupRow, size: u64, next: u64, wire: u64) -> u64 {
        let before = self.out.bytes;
        self.wire = self.wire.saturating_add(wire);
        self.last = (size, self.tail, wire);
        self.body = self.body.saturating_add(size);
        self.tail = next;
        self.out.bytes = self.body.saturating_add(self.tail);
        self.out.groups.push(group);
        self.out.bytes.saturating_sub(before)
    }
}

impl Take for Grouped<'_> {
    fn fits(&self, wire: u64) -> bool {
        self.out.groups.is_empty() || self.spent().saturating_add(wire) <= self.budget
    }

    fn is_empty(&self) -> bool {
        self.out.groups.is_empty()
    }

    fn spread(&mut self, r: &PgRow) -> Result<u64, DbError> {
        if r.len() != self.width {
            return Err(shape(&format!("{} columns for {}", r.len(), self.width)));
        }
        let list = self.list_at();
        let mut n = 0u64;
        for (i, column) in r.columns().iter().enumerate().take(list) {
            n = n.saturating_add(size::spread(column.type_(), raw(r, i)?.0));
        }
        if let Some(b) = raw(r, list)?.0 {
            for element in decode::elements(b).map_err(|e| bad(e.as_ref()))? {
                for (ty, b) in decode::fields(element).map_err(|e| bad(e.as_ref()))? {
                    n = n.saturating_add(size::spread(&ty, b));
                }
            }
        }
        Ok(n)
    }

    fn take(&mut self, r: &PgRow, spread: u64) -> Result<Option<Kept>, DbError> {
        if r.len() != self.width {
            return Err(shape(&format!("{} columns for {}", r.len(), self.width)));
        }
        let wire = bytes(r.raw_size_bytes());
        let first = self.out.groups.is_empty();
        let keys_next = |keys: &[Option<Value>]| GroupWidths::page_next(keys);
        if self.spent().saturating_add(wire).saturating_add(spread) <= self.budget {
            let group = self.whole(r)?;
            let size = self.size(&group);
            let next = keys_next(&group.keys);
            if self.body.saturating_add(size).saturating_add(next) <= self.budget {
                let cells = group_cells(&group);
                let json = self.keep(group, size, next, wire);
                return Ok(Some(Kept { json, cells }));
            }
        }
        if !first {
            return Ok(None);
        }
        let (keys, _, _) = self.head(r)?;
        let next = keys_next(&keys);
        let (group, size) = self.fitted(r, next)?;
        let cells = group_cells(&group);
        let json = self.keep(group, size, next, wire);
        Ok(Some(Kept { json, cells }))
    }

    fn pop(&mut self) {
        if self.out.groups.pop().is_some() {
            self.body = self.body.saturating_sub(self.last.0);
            self.tail = self.last.1;
            self.wire = self.wire.saturating_sub(self.last.2);
            self.out.bytes = self.body.saturating_add(self.tail);
        }
        self.last = (0, 0, 0);
    }
}

/// One record of a group from its decoded values.
fn record(r: &GroupRecords, values: Vec<Option<Value>>) -> Result<NestedRow, DbError> {
    if values.len() != r.columns.len() + joins_width(&r.refs, &r.files) + r.masks.len() {
        return Err(shape("a group's record has another width"));
    }
    let mut values = values.into_iter();
    let columns = values.by_ref().take(r.columns.len()).collect();
    let refs = joined(&r.refs, &mut values)?;
    let files = filed(&r.files, &mut values)?;
    Ok(NestedRow {
        columns,
        refs,
        files,
        deferred: Vec::new(),
        hidden: hidden(values),
    })
}

/// Values a group holds inside its records.
fn group_cells(g: &GroupRow) -> u64 {
    g.records
        .rows
        .iter()
        .map(|n| bytes(n.columns.len() + 2 * n.refs.len() + FILE_WIDTH * n.files.len()))
        .sum()
}
