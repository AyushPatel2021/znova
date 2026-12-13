//! Unique conflicts per row (notes/handoff/idempotency-design.md part 2; docs/decisions.md 3
//! "Unique conflicts per row"): after a create failed on a unique rule (`23505`) and rolled back,
//! one statement tells which of the rows it sent collide, and with what: a record that already
//! holds the values, or an earlier row of the same write. Nothing runs on the happy path.
//!
//! Per unique rule, the rows' key values travel as one array per column (`unnest(...) WITH
//! ORDINALITY`), so the text and the parameter count are the same for 2 rows and 1,000. Each row
//! probes the rule's tenant-led unique index (`EXISTS`), and a window over the rule's key finds
//! repeats inside the write. A row with a NULL key column never collides (`NULLS DISTINCT`, as the
//! planner builds unique indexes). Arrays are cast to the values' own type, so equality is the
//! column's (`1.0` = `1.00`). The answer names rows and rules only, never a record id or a value.

use crate::db::Db;
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{TenantId, Value};
use crate::render;

/// The rows of one write to check, per unique rule.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub tenant: TenantId,
    pub rules: Vec<RuleRows>,
}

/// One unique rule of one table and the rows the write sent to that table.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleRows {
    pub table: Ident,
    /// The rule's key columns, in order.
    pub columns: Vec<Ident>,
    /// Per row, its value of each key column (`None`: NULL), in the order the write sent them.
    pub rows: Vec<Vec<Option<Value>>>,
}

/// A row that collides on a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Collision {
    /// The rule's position in [`Probe::rules`].
    pub rule: usize,
    /// The row's position in that rule's [`RuleRows::rows`].
    pub row: usize,
    pub with: With,
}

/// What a colliding row collides with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum With {
    /// A record already stored holds the same values (which one is never said).
    Existing,
    /// The first earlier row of the same rule holding the same values (its position).
    Row(usize),
}

impl Db {
    /// The collisions of `probe`'s rows, ordered by rule and row; one statement on a point
    /// reader, after the failed write rolled back.
    ///
    /// # Errors
    /// `ZN-S302` no rule or a rule without columns, `ZN-S303` a row of another width, `ZN-S308` a
    /// column holding values of different kinds, `ZN-S306` too many parameters, all before
    /// sending; `ZN-S320`, `ZN-S321`; `ZN-S322` an answer of another shape.
    pub async fn collisions(&self, probe: &Probe) -> Result<Vec<Collision>, DbError> {
        let st = render::collisions(probe)?;
        let rows = self.run_read(&st).await?;
        rows.iter().map(|r| collision(r)).collect()
    }
}

/// One answer row: rule, ordinality (from 1), taken, first ordinality.
fn collision(row: &[Option<Value>]) -> Result<Collision, DbError> {
    let shape = || DbError::Decode("a collision row has another shape".to_owned());
    let [
        Some(Value::Int(rule)),
        Some(Value::Int(ord)),
        Some(Value::Bool(taken)),
        Some(Value::Int(first)),
    ] = row
    else {
        return Err(shape());
    };
    let index = |n: i64| {
        usize::try_from(n)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(shape)
    };
    let row = index(*ord)?;
    let with = if *taken {
        With::Existing
    } else {
        let first = index(*first)?;
        if first >= row {
            return Err(shape());
        }
        With::Row(first)
    };
    Ok(Collision {
        rule: usize::try_from(*rule).map_err(|_| shape())?,
        row,
        with,
    })
}

#[cfg(test)]
mod tests;
