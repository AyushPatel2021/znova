//! A savepoint around a write run's locking read (docs/decisions.md 2.3 "Writes in runs").
//!
//! A run of the write path locks its rows in one read that never waits; when a row is missing it
//! must give every lock of that read back before it applies its ops one at a time, as if the read
//! never ran. [`Tx::savepoint_then_select_for_update_skip_locked`] sets a savepoint and runs the
//! read in one pipeline (two statements, one round trip), and [`Tx::rollback_to_savepoint`] undoes
//! the read: the row locks it took go, locks the transaction took before the savepoint stay.

use super::tx::{Pending, ended};
use super::wave::{Raw, simple, statement, together, unanswered};
use super::{Row, Tx, decode_row};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::Select;
use crate::render;

impl Tx {
    /// Sets savepoint `name` and runs `q` after it as [`Tx::select_for_update_skip_locked`], both
    /// sent together: one round trip, two statements. The rows come back locked; a row another
    /// transaction holds is left out. [`Tx::rollback_to_savepoint`] with the same name gives back
    /// every lock the read took. Setting a name again starts a new savepoint under it.
    ///
    /// # Errors
    /// As [`Tx::select`]; the transaction is then aborted.
    pub async fn savepoint_then_select_for_update_skip_locked(
        &self,
        name: &Ident,
        q: &Select,
    ) -> Result<Vec<Row>, DbError> {
        let client = self.client(q.tenant)?;
        let st = render::select_for_update_skip_locked(q)?;
        let set = format!("SAVEPOINT {name}");
        let guard = Pending::arm(&self.failed);
        let mut replies = together(
            vec![simple(client, &set, 1), statement(client, &st, true)],
            unanswered,
        )
        .await
        .into_iter();
        let r = match (replies.next().flatten(), replies.next().flatten()) {
            (Some(Ok(_)), Some(Ok(Raw::Rows(rows)))) => rows.iter().map(decode_row).collect(),
            (Some(Err(e)), _) | (_, Some(Err(e))) => Err(DbError::from(e)),
            _ => Err(DbError::Decode(
                "the savepoint and its read did not both answer".to_owned(),
            )),
        };
        let r = self.lane.seen(ended(r));
        guard.settle(r.is_ok());
        r
    }

    /// Rolls back to savepoint `name`: what the transaction did since, its row locks included, is
    /// undone; what it did before stays, its locks too. The savepoint stays set.
    ///
    /// # Errors
    /// `ZN-S321` (no such savepoint, the connection lost); the transaction is then aborted.
    pub async fn rollback_to_savepoint(&self, name: &Ident) -> Result<(), DbError> {
        let client = self.client(self.tenant)?;
        let sql = format!("ROLLBACK TO SAVEPOINT {name}");
        let guard = Pending::arm(&self.failed);
        let r = match simple(client, &sql, 1).await {
            Ok(_) => Ok(()),
            Err(e) => Err(DbError::from(e)),
        };
        let r = self.lane.seen(ended(r));
        guard.settle(r.is_ok());
        r
    }
}
