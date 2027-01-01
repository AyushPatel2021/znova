//! Reads inside a transaction under one byte budget shared by several statements
//! ([`Tx::select_within`]; `docs/decisions.md` section 2.1 "Input budget"): the rows the logic
//! glue reads to build a batch, counted in the caller's own measure as each row is decoded, so a
//! batch past the logic engine's input limit is refused while it is read, never after it is held.
//!
//! The rows stream like a [`super::Db::read`]: each is charged to the pool's answer memory before it
//! is decoded ([`super::memory`]), the charge growing statement after statement while the budget
//! lives, and given back when it is dropped. A row whose cost takes the budget past its limit ends
//! the read there, its rows left unread on the connection (which reads and discards them before the
//! transaction's next statement): the answer is `None`, not an error, so the transaction stays
//! usable. A grow of answer memory never waits (the transaction holds its locks meanwhile); one
//! refused is `ZN-S335`, since a batch cannot be cut short like a page.

use super::memory::{Held, memory_busy};
use super::read::{Kept, Sink, Take, row_spread};
use super::tx::{Pending, ended};
use super::{Row, Tx, decode_row, stream_raw};
use crate::error::{DbError, RenderError};
use crate::query::{RowLock, Select, Statement, TenantId};
use crate::render;

/// The cost of one decoded row in the caller's measure.
pub type Cost<'c> = &'c (dyn Fn(&Row) -> u64 + Sync);

/// A byte budget over the statements of one read ([`Tx::select_within`]), and the answer memory its
/// rows hold until it is dropped. Built without I/O; its first statement takes the first permit.
#[derive(Debug)]
pub struct ReadBudget {
    limit: u64,
    spent: u64,
    rows: u64,
    held: Option<Held>,
    charged: u64,
}

impl ReadBudget {
    /// A budget of `limit` bytes, nothing spent.
    #[must_use]
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            spent: 0,
            rows: 0,
            held: None,
            charged: 0,
        }
    }

    /// The limit.
    #[must_use]
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// Bytes counted so far: past [`ReadBudget::limit`] once a read was refused.
    #[must_use]
    pub fn spent(&self) -> u64 {
        self.spent
    }

    /// Rows decoded so far, the one that passed the limit included.
    #[must_use]
    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// Answer memory held now (whole permits); 0 before the first statement or on a lane without
    /// an answer budget.
    #[must_use]
    pub fn memory(&self) -> u64 {
        self.held.as_ref().map_or(0, Held::bytes)
    }

    /// Counts `bytes` the caller holds besides the rows read (what it builds from them); `false`
    /// when that takes the budget past its limit.
    pub fn add(&mut self, bytes: u64) -> bool {
        self.spent = self.spent.saturating_add(bytes);
        self.spent <= self.limit
    }

    /// Whether the budget is past its limit.
    #[must_use]
    pub fn over(&self) -> bool {
        self.spent > self.limit
    }
}

/// The rows of one statement of a [`ReadBudget`].
struct Bounded<'c> {
    rows: Vec<Row>,
    /// Bytes spent with this statement's rows kept.
    spent: u64,
    limit: u64,
    /// Rows decoded by this statement.
    decoded: u64,
    /// An earlier statement of the budget decoded a row (so no row here is the first).
    before: bool,
    cost: Cost<'c>,
    /// The cost of the last row kept, given back by [`Take::pop`].
    last: u64,
}

impl Bounded<'_> {
    /// Counts a decoded row and keeps it, returning its cost; `None` (the row dropped) when it takes
    /// the budget past its limit.
    fn count(&mut self, row: Row) -> Option<u64> {
        self.decoded = self.decoded.saturating_add(1);
        let cost = (self.cost)(&row);
        self.spent = self.spent.saturating_add(cost);
        if self.spent > self.limit {
            return None;
        }
        self.rows.push(row);
        self.last = cost;
        Some(cost)
    }
}

impl Take for Bounded<'_> {
    fn fits(&self, _wire: u64) -> bool {
        self.spent <= self.limit
    }

    fn is_empty(&self) -> bool {
        self.rows.is_empty() && !self.before
    }

    fn spread(&mut self, r: &tokio_postgres::Row) -> Result<u64, DbError> {
        row_spread(r)
    }

    fn take(&mut self, r: &tokio_postgres::Row, _spread: u64) -> Result<Option<Kept>, DbError> {
        // Charged as held: the row once, at its wire bytes and values, whatever the caller's measure
        // counts for it (a row repeated in a batch is still held once).
        Ok(self.count(decode_row(r)?).map(|_| Kept::default()))
    }

    fn pop(&mut self) {
        if self.rows.pop().is_some() {
            self.spent = self.spent.saturating_sub(self.last);
        }
        self.last = 0;
    }
}

impl Tx {
    /// A [`Select`] inside the transaction under `budget`: each row is decoded, counted at
    /// `cost`, and kept while the budget's total stays within its limit; `None` as soon as one row
    /// takes it past (the rest of the statement's rows are never decoded). Sends one statement,
    /// none when the budget is already past its limit.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S335` when no answer memory comes: for the budget's first row within
    /// the pool's wait, for a later one at once.
    pub async fn select_within(
        &self,
        q: &Select,
        budget: &mut ReadBudget,
        cost: Cost<'_>,
    ) -> Result<Option<Vec<Row>>, DbError> {
        self.rows_within(q.tenant, render::select(q), budget, cost)
            .await
    }

    /// [`Tx::select_within`] that locks the rows it returns for an update, like [`Tx::select_for_update`]
    /// with [`RowLock::NoKeyUpdate`].
    ///
    /// # Errors
    /// As [`Tx::select_within`] and [`Tx::select_for_update`].
    pub async fn select_for_update_within(
        &self,
        q: &Select,
        budget: &mut ReadBudget,
        cost: Cost<'_>,
    ) -> Result<Option<Vec<Row>>, DbError> {
        let locking = render::select_for_update(q, RowLock::NoKeyUpdate);
        self.rows_within(q.tenant, locking, budget, cost).await
    }

    async fn rows_within(
        &self,
        tenant: TenantId,
        st: Result<Statement, RenderError>,
        budget: &mut ReadBudget,
        cost: Cost<'_>,
    ) -> Result<Option<Vec<Row>>, DbError> {
        if budget.over() {
            return Ok(None);
        }
        let client = self.client(tenant)?;
        let st = st?;
        let tenant_bytes = match &self.lane.answers {
            Some(a) => {
                if budget.held.is_none() {
                    budget.held = Some(a.memory.first(tenant).await?);
                }
                a.memory.tenant_bytes()
            }
            None => u64::MAX,
        };
        let rows = Bounded {
            rows: Vec::new(),
            spent: budget.spent,
            limit: budget.limit,
            decoded: 0,
            before: budget.rows > 0,
            cost,
            last: 0,
        };
        let wait = std::time::Duration::ZERO;
        let mut sink = Sink::resume(rows, budget.held.take(), wait, tenant_bytes, budget.charged);
        let guard = Pending::arm(&self.failed);
        let r = match stream_raw(client, &st).await {
            Ok((stream, _sent)) => sink.read(stream).await.map_err(DbError::from),
            Err(e) => Err(e),
        };
        let r = self.lane.seen(ended(r));
        guard.settle(r.is_ok());
        let (rows, held, charged, refused) = sink.into_parts();
        budget.held = held;
        budget.charged = charged;
        budget.rows = budget.rows.saturating_add(rows.decoded);
        budget.spent = rows.spent;
        let cut = r?;
        if !cut {
            return Ok(Some(rows.rows));
        }
        match refused {
            // The page ended for want of memory: a batch cannot continue on a later page.
            Some(busy) if rows.spent <= rows.limit => Err(memory_busy(busy, wait)),
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(n: i64) -> Row {
        vec![Some(crate::query::Value::Int(n))]
    }

    #[test]
    fn a_budget_counts_what_it_is_told_and_says_when_it_is_past() {
        let mut b = ReadBudget::new(10);
        assert_eq!((b.limit(), b.spent(), b.rows(), b.memory()), (10, 0, 0, 0));
        assert!(b.add(10), "at the limit");
        assert!(!b.over());
        assert!(!b.add(1), "one byte past it");
        assert!(b.over());
        assert_eq!(b.spent(), 11);
        assert!(!b.add(u64::MAX));
        assert_eq!(b.spent(), u64::MAX, "saturates");
    }

    #[test]
    fn rows_are_kept_while_the_total_stays_within_the_limit() {
        let cost = |r: &Row| match r.first() {
            Some(Some(crate::query::Value::Int(n))) => u64::try_from(*n).unwrap_or(0),
            _ => 0,
        };
        let mut b = Bounded {
            rows: Vec::new(),
            spent: 3,
            limit: 10,
            decoded: 0,
            before: true,
            cost: &cost,
            last: 0,
        };
        assert!(!b.is_empty(), "an earlier statement kept a row");
        assert!(b.fits(u64::MAX), "wire bytes never refuse: the cost does");
        assert_eq!(b.count(flat(7)), Some(7), "3 + 7 is the limit");
        b.pop();
        assert_eq!((b.spent, b.rows.len(), b.last), (3, 0, 0));
        b.pop();
        assert_eq!(b.spent, 3, "popping nothing changes nothing");
        assert_eq!(b.count(flat(7)), Some(7));
        assert_eq!(b.count(flat(1)), None, "one byte past it");
        assert!(!b.fits(0), "past the limit nothing more fits");
        assert_eq!(
            (b.spent, b.decoded, b.rows.len()),
            (11, 3, 1),
            "the row popped was decoded too"
        );
        let fresh = Bounded {
            rows: Vec::new(),
            spent: 0,
            limit: 0,
            decoded: 0,
            before: false,
            cost: &cost,
            last: 0,
        };
        assert!(fresh.is_empty());
    }
}
