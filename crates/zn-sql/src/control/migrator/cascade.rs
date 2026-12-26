//! The install's hold on delete jobs (docs/decisions.md 5 "The install waits for delete jobs"), on
//! the owner connection that holds the migration lock: the edge key around the steps that add a
//! foreign key into a table a live delete job may delete from, each tenant's phase key around its
//! data step, and the action of an existing foreign key.
//!
//! Every key is taken with a `try` form only, never a waiting one: this connection runs with no
//! statement timeout and, during concurrent steps, no lock timeout, so a waiting lock could fail
//! part way or wait without bound behind a stalled holder. The caller polls ([`Poll`]) under its own
//! deadline. A session-level key is released by its unlock, or by the connection's end.

use std::time::Duration;

use super::{LOCK_POLL_FIRST, LOCK_POLL_MAX, Migrator, stmt};
use crate::cascade::{CONTRACT_LOCK, EDGE_LOCK};
use crate::db::{jitter, run};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{TenantId, Value};

/// A session-level advisory key tried exclusive (the edge key, the contract lock).
const TRY_EDGE: &str = "SELECT pg_try_advisory_lock($1::int8)";
const UNLOCK_EDGE: &str = "SELECT pg_advisory_unlock($1::int8)";
const TRY_PHASE: &str = concat!(
    "SELECT pg_try_advisory_lock_shared(",
    crate::cascade::cascade_phase_key!(),
    ")"
);
const UNLOCK_PHASE: &str = concat!(
    "SELECT pg_advisory_unlock_shared(",
    crate::cascade::cascade_phase_key!(),
    ")"
);
/// The delete action letter of foreign key `$2` on table `$1` (`a` no action, `r` restrict, `c`
/// cascade, `n` set null, `d` set default); no row when it does not exist.
const FK_ACTION: &str = "SELECT confdeltype::text FROM pg_constraint \
     WHERE conrelid = to_regclass(quote_ident($1::text)) AND conname = $2::text AND contype = 'f'";

/// The pauses of a poll: 50 ms doubling to 1 s, each jittered, as the migration lock's wait.
#[derive(Debug, Clone, Copy)]
pub struct Poll {
    wait: Duration,
}

impl Default for Poll {
    fn default() -> Self {
        Self {
            wait: LOCK_POLL_FIRST,
        }
    }
}

impl Poll {
    /// The next pause, at most `left` (the time to the caller's deadline).
    pub fn pause(&mut self, left: Duration) -> Duration {
        let pause = (self.wait / 2 + jitter(self.wait / 2)).min(left);
        self.wait = self.wait.saturating_mul(2).min(LOCK_POLL_MAX);
        pause
    }
}

impl Migrator {
    async fn answer(&self, sql: &str, params: Vec<Value>) -> Result<bool, DbError> {
        let rows = run(&self.client, &stmt(sql, params)).await?;
        match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Bool(b))) => Ok(*b),
            _ => Err(DbError::Decode(
                "an advisory key answer is not a boolean".to_owned(),
            )),
        }
    }

    /// Tries [`EDGE_LOCK`] exclusive at session level, without waiting: `true` when taken (held
    /// until [`Migrator::unlock_edge`] or the connection's end). A delete job's start holds it
    /// shared for its transaction, so `false` means a start is in flight.
    ///
    /// # Errors
    /// `ZN-S321`, `ZN-S322`.
    pub async fn try_edge_lock(&self) -> Result<bool, DbError> {
        self.answer(TRY_EDGE, vec![Value::Int(EDGE_LOCK)]).await
    }

    /// Releases [`EDGE_LOCK`]: `false` when this session did not hold it (a bug the caller reports).
    ///
    /// # Errors
    /// `ZN-S321`, `ZN-S322`.
    pub async fn unlock_edge(&self) -> Result<bool, DbError> {
        self.answer(UNLOCK_EDGE, vec![Value::Int(EDGE_LOCK)]).await
    }

    /// Tries `tenant`'s phase key shared at session level, without waiting: `true` when taken (held
    /// until [`Migrator::unlock_phase_shared`] or the connection's end). A delete job entering the
    /// phase that relies on computed values holds it exclusive for a moment, so `false` means one is
    /// moving.
    ///
    /// # Errors
    /// `ZN-S321`, `ZN-S322`.
    pub async fn try_phase_shared(&self, tenant: TenantId) -> Result<bool, DbError> {
        self.answer(TRY_PHASE, vec![Value::Int(tenant.0)]).await
    }

    /// Releases `tenant`'s phase key: `false` when this session did not hold it.
    ///
    /// # Errors
    /// `ZN-S321`, `ZN-S322`.
    pub async fn unlock_phase_shared(&self, tenant: TenantId) -> Result<bool, DbError> {
        self.answer(UNLOCK_PHASE, vec![Value::Int(tenant.0)]).await
    }

    /// The delete action letter of foreign key `name` on `table` as Postgres holds it, `None` when
    /// there is no such foreign key: the install compares it with a step's action to tell an
    /// action change (`AddForeignKey { replace: true }`).
    ///
    /// # Errors
    /// `ZN-S321`, `ZN-S322`.
    pub async fn fk_action(&self, table: &Ident, name: &Ident) -> Result<Option<char>, DbError> {
        let params = vec![
            Value::Text(table.as_str().to_owned()),
            Value::Text(name.as_str().to_owned()),
        ];
        let rows = run(&self.client, &stmt(FK_ACTION, params)).await?;
        Ok(match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Text(t))) => t.chars().next(),
            _ => None,
        })
    }
}

// ── the contract lock (review of #768) ──

impl Migrator {
    /// Tries [`CONTRACT_LOCK`] exclusive at session level, without waiting: `true` when taken (held
    /// until [`Migrator::unlock_contract`] or the connection's end). A delete job's move into
    /// `checking` holds it shared for its transaction, so `false` means a move is in flight.
    ///
    /// # Errors
    /// `ZN-S321`, `ZN-S322`.
    pub async fn try_contract_lock(&self) -> Result<bool, DbError> {
        self.answer(TRY_EDGE, vec![Value::Int(CONTRACT_LOCK)]).await
    }

    /// Releases [`CONTRACT_LOCK`]: `false` when this session did not hold it.
    ///
    /// # Errors
    /// `ZN-S321`, `ZN-S322`.
    pub async fn unlock_contract(&self) -> Result<bool, DbError> {
        self.answer(UNLOCK_EDGE, vec![Value::Int(CONTRACT_LOCK)])
            .await
    }
}
