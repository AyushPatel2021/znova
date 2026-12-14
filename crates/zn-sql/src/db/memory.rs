//! Answer memory: how many bytes of read answers one pool holds at once (CLAUDE.md rule 18, "a fair
//! share per tenant"; `docs/decisions.md` section 3 "No data caps", "Bytes and memory in flight").
//!
//! Every [`super::Db::read`] holds a [`Held`] share of [`DbConfig::answer_memory`] in
//! [`PERMIT`]-sized permits of a [`zn_fair::Fair`] keyed by tenant, a tenant at most half of them.
//! The first permit is taken before the statement is sent, waiting at most [`ANSWER_WAIT`]: a busy
//! pool refuses with nothing sent (`ZN-S335`). More permits are taken as rows arrive, each row
//! charged [`charge`]: its wire bytes (the wire buffer) plus twice the larger of its wire bytes and
//! its JSON (the decoded values and the written output), plus [`CELL`] per value (the value's own
//! slot). Before a row is decoded its JSON is not known and its wire bytes stand in; once decoded,
//! the charge grows to its JSON (a decimal decodes to text about twice its wire bytes and writes as
//! much again, so its row holds about five times its wire bytes; a small integer under a long name
//! more). A range read waits for them at most `ANSWER_WAIT`; a point read on a shared reader never
//! waits (its rows must not hold up the other reads pipelined on the connection). A grow that is
//! refused ends the page at the rows already held, which continue with a cursor; only a read that
//! cannot hold its first row fails `ZN-S335`. The share travels with the answer
//! ([`super::ReadRows`]) and goes back when it is dropped: the server keeps it in the response
//! body until the body is written.
//!
//! [`DbConfig::answer_memory`]: super::DbConfig::answer_memory

use std::time::Duration;

use zn_fair::{Busy, Fair, FairStats, Share};

use crate::error::DbError;
use crate::query::TenantId;

/// Bytes one answer holds by default, as JSON and as wire bytes
/// ([`super::DbConfig::answer_bytes`], the server's `ZN_ANSWER_BYTES`): 16 MiB. A page whose rows
/// pass it ends at the row before, with a cursor.
pub const MAX_ANSWER_BYTES: u64 = 16 << 20;
/// The smallest [`super::DbConfig::answer_bytes`]: one permit.
pub const MIN_ANSWER_BYTES: u64 = PERMIT;
/// The largest [`super::DbConfig::answer_bytes`]: 1 GiB, the most Postgres puts in one value.
pub const ANSWER_BYTES_LIMIT: u64 = 1 << 30;
/// The largest [`super::DbConfig::answer_memory`]: 256 GiB.
pub const ANSWER_MEMORY_LIMIT: u64 = 256 << 30;
/// Answer memory one pool holds at once by default ([`super::DbConfig::answer_memory`], the
/// server's `ZN_ANSWER_MEMORY`): 256 MiB.
pub const ANSWER_MEMORY: u64 = 256 << 20;
/// The unit of answer memory: 64 KiB.
pub const PERMIT: u64 = 64 << 10;
/// Memory per byte of a row whose JSON is no larger than its wire bytes ([`charge`]): the wire
/// buffer, the decoded values and the written output.
pub const FACTOR: u64 = 3;
/// Memory per value besides its bytes: its slot among the decoded values.
pub const CELL: u64 = 64;
/// How long a read waits for answer memory: before it is sent, and for each grow of a range read.
pub const ANSWER_WAIT: Duration = Duration::from_secs(1);

/// Memory a row of `wire` bytes, `json` bytes as JSON and `cells` values is charged while it is
/// answered: its wire buffer, then its decoded values and its written output, each counted at
/// the larger of its wire bytes and its JSON (a decoded value is no larger than its JSON text,
/// nor than its wire bytes when it is binary).
#[must_use]
pub fn charge(wire: u64, json: u64, cells: u64) -> u64 {
    wire.saturating_add(wire.max(json).saturating_mul(FACTOR - 1))
        .saturating_add(cells.saturating_mul(CELL))
}

/// Permits that cover `bytes`, at least one.
fn permits(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(PERMIT).max(1)).unwrap_or(u32::MAX)
}

/// The answer memory of one pool.
#[derive(Clone)]
pub(crate) struct AnswerMemory {
    fair: Fair<TenantId>,
    wait: Duration,
    /// Bytes one tenant may hold at most (its half, whole permits).
    tenant_bytes: u64,
}

/// What [`AnswerMemory`] holds now and how often it said no (rule 20): the permits in use, the
/// callers waiting, the tenants holding some, and the refusals per bound since start.
pub type AnswerStats = FairStats;

impl AnswerMemory {
    /// `total` bytes ([`PERMIT`]s, at least one), a tenant at most half of them (at least one).
    ///
    /// # Errors
    /// `ZN-S326` when the permits do not fit a `u32`.
    pub(crate) fn new(total: u64, wait: Duration) -> Result<Self, DbError> {
        let total = u32::try_from(total / PERMIT)
            .map_err(|_| DbError::Limits(format!("answer_memory of {total} bytes is too large")))?
            .max(1);
        let per_tenant = (total / 2).max(1);
        let fair = Fair::new(total, per_tenant)
            .map_err(|e| DbError::Limits(format!("answer_memory: {e}")))?;
        Ok(Self {
            fair,
            wait,
            tenant_bytes: u64::from(per_tenant) * PERMIT,
        })
    }

    /// The first permit of a read for `tenant`, waiting at most the pool's wait.
    ///
    /// # Errors
    /// `ZN-S335` when no permit came within the wait.
    pub(crate) async fn first(&self, tenant: TenantId) -> Result<Held, DbError> {
        match self.fair.acquire(&tenant, 1, self.wait).await {
            Ok(share) => Ok(Held { share }),
            Err(busy) => Err(memory_busy(busy, self.wait)),
        }
    }

    /// How long a range read waits for each grow.
    pub(crate) fn wait(&self) -> Duration {
        self.wait
    }

    pub(crate) fn stats(&self) -> AnswerStats {
        self.fair.stats()
    }

    /// Bytes one tenant may hold at most: the charge of a row already buffered is clamped to it.
    pub(crate) fn tenant_bytes(&self) -> u64 {
        self.tenant_bytes
    }
}

/// The answer budget of one pool: wire bytes per answer, and the memory every answer shares.
pub(crate) struct AnswerBudget {
    pub(crate) memory: AnswerMemory,
    /// [`super::DbConfig::answer_bytes`].
    pub(crate) bytes: u64,
}

impl AnswerBudget {
    /// From the pool's settings, [`ANSWER_WAIT`] for memory.
    ///
    /// # Errors
    /// `ZN-S326` as [`AnswerMemory::new`].
    pub(crate) fn new(bytes: u64, memory: u64) -> Result<Self, DbError> {
        Ok(Self {
            memory: AnswerMemory::new(memory, ANSWER_WAIT)?,
            bytes,
        })
    }
}

/// `ZN-S335`: the bound that held the permits, and the wait.
pub(crate) fn memory_busy(busy: Busy, wait: Duration) -> DbError {
    DbError::AnswerMemory {
        tenant_share: busy == Busy::Key,
        waited_ms: u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
    }
}

/// The answer memory one read holds; dropping it gives every permit back.
#[derive(Debug)]
pub struct Held {
    share: Share<TenantId>,
}

impl Held {
    /// Grows the share to cover `bytes`, waiting at most `wait` (zero: only what is free now).
    ///
    /// # Errors
    /// The bound that refused; the permits already held are kept.
    pub(crate) async fn cover(&mut self, bytes: u64, wait: Duration) -> Result<(), Busy> {
        let need = permits(bytes);
        let have = self.share.permits();
        if need <= have {
            return Ok(());
        }
        self.share.grow(need - have, wait).await
    }

    /// Bytes held now (whole permits).
    #[must_use]
    pub fn bytes(&self) -> u64 {
        u64::from(self.share.permits()) * PERMIT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T1: TenantId = TenantId(1);
    const T2: TenantId = TenantId(2);

    #[test]
    fn rows_are_charged_by_wire_bytes_and_values() {
        assert_eq!(charge(0, 0, 0), 0);
        assert_eq!(charge(100, 100, 2), FACTOR * 100 + 128);
        // JSON smaller than the wire bytes: the wire bytes count; larger: the JSON does, as for a
        // decimal whose text is twice its wire bytes (five times in all).
        assert_eq!(charge(100, 10, 0), 300);
        assert_eq!(charge(100, 200, 0), 500);
        assert_eq!(charge(u64::MAX, 0, 1), u64::MAX);
        assert_eq!(charge(0, u64::MAX, 0), u64::MAX);
        assert_eq!(permits(0), 1);
        assert_eq!(permits(PERMIT), 1);
        assert_eq!(permits(PERMIT + 1), 2);
        assert_eq!(permits(u64::MAX), u32::MAX);
        assert_eq!(MAX_ANSWER_BYTES, 16 * 1024 * 1024);
        assert_eq!(ANSWER_MEMORY / PERMIT, 4096);
        // The largest answer fits a tenant's half of the default memory.
        assert!(charge(MAX_ANSWER_BYTES, MAX_ANSWER_BYTES, 0) <= ANSWER_MEMORY / 2);
    }

    #[test]
    fn the_memory_is_built_from_bytes() {
        let m = AnswerMemory::new(ANSWER_MEMORY, ANSWER_WAIT).unwrap_or_else(|e| panic!("{e}"));
        let s = m.stats();
        assert_eq!((s.total, s.per_key), (4096, 2048));
        // Less than one permit is still one, and its tenant may hold it.
        let tiny = AnswerMemory::new(1, ANSWER_WAIT).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((tiny.stats().total, tiny.stats().per_key), (1, 1));
        assert_eq!(
            AnswerMemory::new(u64::MAX, ANSWER_WAIT)
                .err()
                .map(|e| e.code()),
            Some("ZN-S326")
        );
    }

    #[tokio::test]
    async fn a_share_grows_to_its_bytes_and_goes_back_when_dropped() {
        let m = AnswerMemory::new(8 * PERMIT, Duration::ZERO).unwrap_or_else(|e| panic!("{e}"));
        let mut a = m.first(T1).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(a.bytes(), PERMIT);
        assert_eq!(a.cover(PERMIT, Duration::ZERO).await, Ok(()));
        assert_eq!(m.stats().in_use, 1);
        // At the tenant's half exactly, then one byte above it.
        assert_eq!(a.cover(4 * PERMIT, Duration::ZERO).await, Ok(()));
        assert_eq!(a.bytes(), 4 * PERMIT);
        assert_eq!(
            a.cover(4 * PERMIT + 1, Duration::ZERO).await,
            Err(Busy::Key)
        );
        assert_eq!(a.bytes(), 4 * PERMIT, "a refused grow keeps what it held");
        // Another tenant still gets the other half.
        let mut b = m.first(T2).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.cover(4 * PERMIT, Duration::ZERO).await, Ok(()));
        assert_eq!(m.stats().in_use, 8);
        let busy = m.first(TenantId(3)).await.err();
        assert_eq!(busy.as_ref().map(DbError::code), Some("ZN-S335"));
        assert!(matches!(
            busy,
            Some(DbError::AnswerMemory {
                tenant_share: false,
                ..
            })
        ));
        drop(a);
        assert_eq!(m.stats().in_use, 4);
        drop(b);
        let s = m.stats();
        assert_eq!((s.in_use, s.keys, s.busy_total, s.busy_key), (0, 0, 1, 1));
    }

    #[tokio::test]
    async fn a_first_permit_waits_for_one_given_back() {
        let m = AnswerMemory::new(PERMIT, Duration::from_secs(5)).unwrap_or_else(|e| panic!("{e}"));
        let held = m.first(T1).await.unwrap_or_else(|e| panic!("{e}"));
        let other = m.clone();
        let waiter = tokio::spawn(async move { other.first(T2).await.map(|h| h.bytes()) });
        while m.stats().waiters == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(m.wait(), Duration::from_secs(5));
        drop(held);
        let got = waiter.await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(got.ok(), Some(PERMIT));
    }
}
