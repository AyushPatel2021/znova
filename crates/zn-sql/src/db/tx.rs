//! Write transactions on a leased connection.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio_postgres::Client;
use tokio_postgres::error::{Severity, SqlState};

use super::lane::{Pooled, Share};
use super::read::{Decoder, Fit, Sink};
use super::wave::{Raw, statement, together, unanswered};
use super::{Leased, Opening, ReadRows, Row, decode_row, execute, run, stream_raw};
use crate::audit::Kind;
use crate::error::{DbError, RenderError};
use crate::meter;
use crate::query::{
    Aggregate, Delete, DeleteLinks, Guard, Insert, Read, RowLock, Select, Statement, TenantId,
    Update, Value,
};
use crate::render;

/// An open transaction for one tenant, on a connection no one else uses until it ends.
///
/// Statements for another tenant are refused (`ZN-S323`). After any statement fails the transaction
/// is aborted: further statements fail and [`Tx::commit`] reports the failure instead of silently
/// rolling back. Dropping a `Tx` without [`Tx::commit`] or [`Tx::rollback`] closes its connection,
/// which rolls the transaction back on the server.
///
/// A statement future dropped before it completes (a cancelled request) may still run, and fail, on
/// the server, so it marks the transaction failed as well: [`Tx::commit`] then rolls back and errs.
/// The connection's `client_connection_check_interval` makes the server stop that statement and roll
/// back within about a second of the connection closing.
pub struct Tx {
    pub(super) lane: Arc<Leased>,
    pub(super) client: Option<Pooled>,
    pub(super) tenant: TenantId,
    pub(super) failed: AtomicBool,
    /// Savepoints set so far ([`super::SAVEPOINTS`] at most).
    pub(super) savepoints: AtomicUsize,
    /// The audit records its waves appended, counted when it commits (`Tx::settle_audits`).
    pub(super) audits: Mutex<Vec<Kind>>,
    pub(super) _share: Share,
    /// Cursors numbered so far (`Tx::next_cursor`), so two walks of one transaction never share a
    /// name.
    pub(super) cursors: AtomicU32,
    /// The walk parked to be closed with the next declare (`Tx::park`): `0` none, `n + 1` cursor
    /// `n`.
    pub(super) parked: AtomicU64,
    /// Delete jobs its statements refused for a dead queue job, their queue jobs requeued, and
    /// the ended jobs' dead queue jobs resumed and abandoned, counted when it commits
    /// (`Tx::keep_dead`).
    pub(super) dead: [AtomicU64; 4],
}

pub(super) async fn begin(
    lane: Arc<Leased>,
    tenant: TenantId,
    opening: Opening,
) -> Result<Tx, DbError> {
    let begin = opening.begin(tenant)?;
    open(lane, tenant, begin).await
}

/// [`begin`] as one `REPEATABLE READ READ ONLY` snapshot: every statement of the transaction reads
/// the database as it was at its first one (docs/decisions.md 7.7 "Verification").
pub(super) async fn snapshot(
    lane: Arc<Leased>,
    tenant: TenantId,
    opening: Opening,
) -> Result<Tx, DbError> {
    let begin = opening.begin_read(tenant)?;
    let begin = match begin.strip_prefix("BEGIN;") {
        Some(rest) => format!("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;{rest}"),
        None => {
            return Err(DbError::Limits(
                "a snapshot's opening is not a BEGIN".to_owned(),
            ));
        }
    };
    open(lane, tenant, begin).await
}

async fn open(lane: Arc<Leased>, tenant: TenantId, begin: String) -> Result<Tx, DbError> {
    let share = lane.gate.acquire(tenant).await?;
    let pooled = lane.take_idle();
    let client = match pooled {
        // Nothing has happened on this connection yet, so a connection lost since its last use is
        // replaced and `BEGIN` retried once.
        Some(c) => match batch(&c, &begin, 2).await {
            Ok(()) => c,
            // The dead connection gives its place back first, so a full lane can open the new one.
            Err(e) if gone(&e, &c) => {
                drop(c);
                fresh(&lane, &begin).await?
            }
            Err(e) => return lane.seen(Err(e.into())),
        },
        None => fresh(&lane, &begin).await?,
    };
    Ok(Tx {
        lane,
        client: Some(client),
        tenant,
        failed: AtomicBool::new(false),
        savepoints: AtomicUsize::new(0),
        audits: Mutex::new(Vec::new()),
        _share: share,
        cursors: AtomicU32::new(0),
        parked: AtomicU64::new(0),
        dead: Default::default(),
    })
}

/// A simple-protocol request of `statements` statements, counted by the meter.
async fn batch(client: &Client, sql: &str, statements: u32) -> Result<(), tokio_postgres::Error> {
    let _sent = meter::send(statements);
    client.batch_execute(sql).await
}

async fn fresh(lane: &Leased, begin: &str) -> Result<Pooled, DbError> {
    let c = lane.connection().await?;
    batch(&c, begin, 2).await?;
    Ok(c)
}

/// A connection lost inside an open transaction ended it: nothing of it was committed.
/// So is a session the server terminated (`57P01` `admin_shutdown`, `57P02`, `57P03`), whose
/// last answer may arrive before the connection reads as closed.
pub(super) fn ended<T>(r: Result<T, DbError>) -> Result<T, DbError> {
    r.map_err(ended_error)
}

pub(super) fn ended_error(e: DbError) -> DbError {
    match e {
        DbError::Connect(m) => DbError::Ended(m),
        DbError::Query {
            sqlstate: Some(s),
            message,
            ..
        } if terminated(&s) => DbError::Ended(format!("{message} ({s})")),
        other => other,
    }
}

/// The server terminated the session (`57P01` `admin_shutdown`, `57P02` `crash_shutdown`, `57P03`
/// `cannot_connect_now`).
fn terminated(sqlstate: &str) -> bool {
    matches!(sqlstate, "57P01" | "57P02" | "57P03")
}

/// `idle_in_transaction_session_timeout`: the server ended a session that sat idle in its
/// transaction, so before any `COMMIT` sent after it was read.
const IDLE_ENDED: &str = "25P03";

/// Which end a transaction is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verb {
    Commit,
    Rollback,
}

impl Verb {
    pub(super) fn sql(self) -> &'static str {
        match self {
            Self::Commit => "COMMIT",
            Self::Rollback => "ROLLBACK",
        }
    }
}

/// Whether a failed statement left its session gone (or going): the connection closed, a fatal
/// answer (the server ends the session after one), a terminated session, or no answer from the
/// server at all (`sqlstate` `None`). Any other failure is the server refusing the statement on a
/// healthy session.
fn session_gone(closed: bool, fatal: bool, sqlstate: Option<&str>) -> bool {
    closed || fatal || sqlstate.is_none_or(terminated)
}

/// [`session_gone`] for a failure of a statement sent on `client`.
pub(super) fn gone(e: &tokio_postgres::Error, client: &Client) -> bool {
    let fatal = e
        .as_db_error()
        .is_some_and(|d| matches!(d.parsed_severity(), Some(Severity::Fatal | Severity::Panic)));
    session_gone(
        client.is_closed() || e.is_closed(),
        fatal,
        e.code().map(SqlState::code),
    )
}

/// What a failed `COMMIT` or `ROLLBACK` reports. A server refusal on a healthy session (a deferred
/// constraint `23505`, a serialization failure `40001`) is passed on: the transaction was rolled
/// back. A lost `ROLLBACK` rolled back either way (`ZN-S320`). A lost `COMMIT` may have committed
/// (a session terminated while it waited for a synchronous standby has committed locally), so its
/// outcome is unknown (`ZN-S329`) unless the server ended the session while it sat idle in the
/// transaction (`25P03`), before the `COMMIT` was read.
pub(super) fn finish_failed(verb: Verb, sqlstate: Option<&str>, e: DbError, gone: bool) -> DbError {
    if !gone {
        return e;
    }
    let detail = match e {
        DbError::Connect(m) | DbError::Ended(m) => m,
        DbError::Query {
            sqlstate: Some(s),
            message,
            ..
        } => format!("{message} ({s})"),
        DbError::Query { message, .. } => message,
        other => other.to_string(),
    };
    if verb == Verb::Rollback || sqlstate == Some(IDLE_ENDED) {
        DbError::Ended(detail)
    } else {
        DbError::CommitUnknown(detail)
    }
}

impl Tx {
    #[must_use]
    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub(super) fn client(&self, tenant: TenantId) -> Result<&Client, DbError> {
        if tenant != self.tenant {
            return Err(DbError::TenantMismatch {
                transaction: self.tenant.0,
                statement: tenant.0,
            });
        }
        if self.failed.load(Ordering::Acquire) {
            return Err(aborted());
        }
        // `client` is `None` only once the transaction ended (`end`, a wave's `finish`) or in
        // `drop`.
        self.client.as_deref().ok_or_else(aborted)
    }

    pub(crate) async fn rows(
        &self,
        tenant: TenantId,
        st: Result<Statement, RenderError>,
    ) -> Result<Vec<Row>, DbError> {
        let client = self.client(tenant)?;
        let st = st?;
        let guard = Pending::arm(&self.failed);
        let r = self.lane.seen(ended(run(client, &st).await));
        guard.settle(r.is_ok());
        r
    }

    pub(crate) async fn count(
        &self,
        tenant: TenantId,
        st: Result<Statement, RenderError>,
    ) -> Result<u64, DbError> {
        let client = self.client(tenant)?;
        let st = st?;
        let guard = Pending::arm(&self.failed);
        let r = self.lane.seen(ended(execute(client, &st).await));
        guard.settle(r.is_ok());
        r
    }

    /// Reads inside the transaction (sees its own uncommitted writes).
    ///
    /// # Errors
    /// `ZN-S323`, render errors, `ZN-S321`, `ZN-S322`.
    pub async fn select(&self, q: &Select) -> Result<Vec<Row>, DbError> {
        self.rows(q.tenant, render::select(q)).await
    }

    /// Takes no aggregate slot (docs/decisions.md 8 "Aggregate share"): its one caller is the
    /// scope check of `records/apply.rs`, bounded by the ids it names, on the writer lane. A read
    /// path never uses it; it goes through [`Db::aggregate`](crate::db::Db::aggregate).
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn aggregate(&self, q: &Aggregate) -> Result<Vec<Row>, DbError> {
        self.rows(q.tenant, render::aggregate(q)).await
    }

    /// Inserts rows; returns the `returning` columns of each, in insert order: the statement numbers
    /// its rows ([`render::insert`]) and the answer is put back in that order by number, never by the
    /// order Postgres returns rows in, which it does not document.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S322` when the numbers returned are not each inserted row's once.
    pub async fn insert(&self, q: &Insert) -> Result<Vec<Row>, DbError> {
        let rows = self.rows(q.tenant, render::insert(q)).await?;
        if q.returning.is_empty() {
            return Ok(rows);
        }
        in_insert_order(rows, q.rows.len())
    }

    /// Updates rows; returns how many matched both their id and the filter.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S315` when `q.old` names columns, whose old values a count would drop
    /// (use [`Tx::update_old`]).
    pub async fn update(&self, q: &Update) -> Result<u64, DbError> {
        if !q.old.is_empty() {
            return Err(DbError::Render(crate::error::RenderError::WrongMethod(
                "an update returning its old values answers rows: use Tx::update_old",
            )));
        }
        self.count(q.tenant, render::update(q)).await
    }

    /// Updates rows and returns, for each one updated, its id and the old values of `q.old` (as
    /// they were before this statement: `RETURNING old`, the same round trip), ordered by id. A row
    /// its id or the filter missed is not in the answer, so the caller compares the ids.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S302` when `q.old` is empty (use [`Tx::update`]); `ZN-S322` when a
    /// returned row does not start with an id.
    pub async fn update_old(&self, q: &Update) -> Result<Vec<Row>, DbError> {
        if q.old.is_empty() {
            return Err(DbError::Render(crate::error::RenderError::Empty(
                "the old columns of an update returning them",
            )));
        }
        by_id(self.rows(q.tenant, render::update(q)).await?)
    }

    /// Deletes rows; returns how many matched both their id and the filter.
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn delete(&self, q: &Delete) -> Result<u64, DbError> {
        self.count(q.tenant, render::delete(q)).await
    }

    /// Commits. A transaction in which a statement failed is rolled back and reported as failed.
    ///
    /// # Errors
    /// `ZN-S321` with SQLSTATE `25P02` after an earlier failure, or the server's commit error
    /// (for example a deferred constraint); `ZN-S329` when the connection was lost before the
    /// answer came, so the transaction may or may not have committed: read before repeating it.
    ///
    /// The `COMMIT` runs in a task of its own, so a caller cancelled while it is in flight (a
    /// request past its deadline) cannot cut it short: it runs to its answer, the connection goes
    /// back to the lane, and the outcome is logged. A [`CommitWatch`] the caller runs under learns
    /// that a `COMMIT` was sent, so its deadline answers "outcome unknown" instead of "stopped".
    pub async fn commit(mut self) -> Result<(), DbError> {
        if self.failed.load(Ordering::Acquire) {
            self.end(Verb::Rollback).await?;
            return Err(aborted());
        }
        let _ = WATCH.try_with(|w| w.sent.store(true, Ordering::Release));
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return self.end(Verb::Commit).await;
        };
        let (answer, answered) = tokio::sync::oneshot::channel();
        // The meter counts per task: the COMMIT is counted here, on the caller's task, until its
        // answer is in (the spawned task's own count goes nowhere).
        let _sent = meter::send(1);
        runtime.spawn(async move {
            let outcome = self.end(Verb::Commit).await;
            // The tenant's share goes back before the answer wakes the caller (MR-5): a caller that
            // opens its next transactions at once (a job visit starting its jobs) finds the share
            // free, never waits on this task being scheduled again.
            drop(self);
            // The caller was cancelled before the answer: only the log sees the outcome.
            match answer.send(outcome) {
                Ok(()) => {}
                Err(Ok(())) => tracing::info!("a commit succeeded after its caller was cancelled"),
                Err(Err(e)) => tracing::warn!(
                    code = e.code(),
                    "a commit failed after its caller was cancelled"
                ),
            }
        });
        answered.await.unwrap_or_else(|_| {
            Err(DbError::CommitUnknown(
                "the commit task stopped before it answered".to_owned(),
            ))
        })
    }

    /// Rolls back.
    ///
    /// # Errors
    /// `ZN-S321` when the server cannot be told; the connection is then closed, which also rolls back.
    pub async fn rollback(mut self) -> Result<(), DbError> {
        self.end(Verb::Rollback).await
    }

    /// Ends the transaction and returns the connection to the idle list, or closes it when the
    /// session is gone ([`finish_failed`] says what that reports). A lost `COMMIT` is `ZN-S329`,
    /// never "nothing committed": a client repeating it could create a record twice. A request
    /// with an `Idempotency-Key` repeats with it ([`crate::request_key`]); one without reads first.
    async fn end(&mut self, verb: Verb) -> Result<(), DbError> {
        let Some(client) = self.client.take() else {
            self.settle_audits(false);
            return Ok(());
        };
        let Err(e) = batch(&client, verb.sql(), 1).await else {
            self.settle_audits(verb == Verb::Commit);
            self.lane.give_back([client]);
            return Ok(());
        };
        self.settle_audits(false);
        let sqlstate = e.code().map(|c| c.code().to_owned());
        let gone = gone(&e, &client);
        let e = DbError::from(e);
        if gone {
            drop(client);
            self.lane.refill();
        } else {
            self.lane.give_back([client]);
        }
        // A refused `COMMIT` (a deferred constraint, a deadlock found at commit) is counted with the
        // lane's other failures (#762).
        self.lane
            .seen(Err(finish_failed(verb, sqlstate.as_deref(), e, gone)))
    }

    /// Removes links of a `ref_many` field; returns how many existed.
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn delete_links(&self, q: &DeleteLinks) -> Result<u64, DbError> {
        self.count(q.tenant, render::delete_links(q)).await
    }

    /// A [`Read`] inside the transaction (sees its own uncommitted writes), within the pool's
    /// answer budget like [`super::Db::read`]: the rows arrive one at a time, the page ends early
    /// ([`ReadRows::cut`]) at the byte budget or when answer memory runs short (a grow never waits:
    /// the transaction holds its locks meanwhile), and the answer holds its memory. A page cut
    /// short leaves the rest of its rows to the connection, which reads and discards them before
    /// the transaction's next statement.
    ///
    /// # Errors
    /// As [`Tx::select`]; `ZN-S335` when no answer memory comes, with nothing sent.
    pub async fn read(&self, q: &Read) -> Result<ReadRows, DbError> {
        crate::budget::check(q, self.lane.answer_cells)?;
        let client = self.client(q.root.tenant)?;
        let st = render::read(q)?;
        let (bytes, held, wait, tenant_bytes) = match &self.lane.answers {
            Some(a) => (
                a.bytes,
                Some(a.memory.first(q.root.tenant).await?),
                std::time::Duration::ZERO,
                a.memory.tenant_bytes(),
            ),
            None => (u64::MAX, None, std::time::Duration::ZERO, u64::MAX),
        };
        let mut sink = Sink::new(Decoder::new(q, bytes, Fit::Page), held, wait, tenant_bytes);
        let guard = Pending::arm(&self.failed);
        let r = match stream_raw(client, &st).await {
            Ok((rows, _sent)) => sink.read(rows).await.map_err(DbError::from),
            Err(e) => Err(e),
        };
        let r = self.lane.seen(ended(r));
        guard.settle(r.is_ok());
        let cut = r?;
        let (decoder, memory) = sink.finish();
        decoder.finish(cut, memory)
    }

    /// A [`Select`] that locks the rows it returns in the mode `lock` until the transaction ends
    /// ([`render::select_for_update`]): a row another transaction is changing is waited for, then
    /// returned only if it still matches the filter.
    ///
    /// # Errors
    /// As [`Tx::select`]. It waits for a locked row as an `UPDATE` of it would, at most the writer
    /// lane's `lock_timeout` (or the transaction's [`super::Opening`] bound; `docs/decisions.md`
    /// section 8, "Limits per lane"), then fails with SQLSTATE `55P03`.
    pub async fn select_for_update(&self, q: &Select, lock: RowLock) -> Result<Vec<Row>, DbError> {
        self.rows(q.tenant, render::select_for_update(q, lock))
            .await
    }

    /// A [`Select`] that locks the rows it returns until the transaction ends and never waits
    /// ([`render::select_for_update_skip_locked`]): a row another transaction holds is left out.
    ///
    /// # Errors
    /// As [`Tx::select`].
    pub async fn select_for_update_skip_locked(&self, q: &Select) -> Result<Vec<Row>, DbError> {
        self.rows(q.tenant, render::select_for_update_skip_locked(q))
            .await
    }

    /// The most rows one statement of this transaction's pool should lock
    /// ([`super::DbConfig::lock_cap`], the server's `ZN_LOCK_CAP`): a caller locking more splits them.
    #[must_use]
    pub fn lock_cap(&self) -> u32 {
        self.lane.lock_cap
    }

    // ── A guard inside a transaction | filestore step 3b ──

    /// Runs `q`'s checks inside the transaction (it sees the transaction's own writes): the first
    /// failing check raises its verdict, and the transaction is then failed. One statement, so a
    /// caller can send it together with another statement of the transaction (both awaited at
    /// once ride one round trip; the guard sent first answers first).
    ///
    /// # Errors
    /// `ZN-S330` ([`DbError::Verdict`]) for a failing check; as [`Tx::select`]; `ZN-S317` for a
    /// guard without checks or a probe without ids (nothing sent).
    pub async fn guard(&self, q: &Guard) -> Result<(), DbError> {
        self.rows(q.tenant, render::guard(q)).await.map(drop)
    }

    // ── Cursors of a transaction (docs/decisions.md 2.2 "On the write path, as built") ──

    /// The next cursor number of this transaction: each call a new one, whoever asks.
    pub(crate) fn next_cursor(&self) -> u32 {
        self.cursors.fetch_add(1, Ordering::Relaxed)
    }

    /// Runs each of `firsts` and then `last`, all sent together: one round trip, `firsts.len() + 1`
    /// statements. The rows of `firsts[answer]` and of `last`; the other firsts' counts are dropped.
    ///
    /// # Errors
    /// As [`Tx::select`]; the transaction is then aborted.
    pub(crate) async fn counts_then_rows(
        &self,
        tenant: TenantId,
        firsts: &[Statement],
        answer: usize,
        last: &Statement,
    ) -> Result<(Vec<Row>, Vec<Row>), DbError> {
        let client = self.client(tenant)?;
        let guard = Pending::arm(&self.failed);
        let mut requests: Vec<_> = firsts
            .iter()
            .enumerate()
            .map(|(i, st)| statement(client, st, i == answer))
            .collect();
        requests.push(statement(client, last, true));
        let replies = together(requests, unanswered).await;
        let mut first = None;
        let mut rows = None;
        let mut r = Ok(());
        for (i, reply) in replies.into_iter().enumerate() {
            match reply {
                Some(Ok(Raw::Rows(got))) if i == firsts.len() => rows = Some(got),
                Some(Ok(Raw::Rows(got))) if i == answer => first = Some(got),
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    r = Err(DbError::from(e));
                    break;
                }
                None => break,
            }
        }
        let decoded = |got: Vec<tokio_postgres::Row>| -> Result<Vec<Row>, DbError> {
            got.iter().map(decode_row).collect()
        };
        let r = match (r, first, rows) {
            (Err(e), _, _) => Err(e),
            (Ok(()), Some(first), Some(rows)) => {
                decoded(first).and_then(|f| Ok((f, decoded(rows)?)))
            }
            (Ok(()), _, _) => Err(DbError::Decode(
                "statements sent together did not all answer".to_owned(),
            )),
        };
        let r = self.lane.seen(ended(r));
        guard.settle(r.is_ok());
        r
    }

    /// Parks finished walk `n`, to be closed with the next declare ([`Tx::take_parked`]); the walk
    /// parked before, if any.
    pub(crate) fn park(&self, n: u32) -> Option<u32> {
        unpark(self.parked.swap(u64::from(n) + 1, Ordering::Relaxed))
    }

    /// The parked walk, which the caller now closes; none parked after.
    pub(crate) fn take_parked(&self) -> Option<u32> {
        unpark(self.parked.swap(0, Ordering::Relaxed))
    }

    /// Forgets the parked walk without closing it: a rollback to a savepoint closes a cursor
    /// declared after it, so a later `CLOSE` could name a cursor that is gone. One declared before
    /// the savepoint then stays open until the transaction ends.
    pub(super) fn forget_parked(&self) {
        self.parked.store(0, Ordering::Relaxed);
    }

    /// Counts a delete's walk run again on this transaction's lane ([`super::LaneStat::walk_redos`],
    /// #741): the walk before read another tally than its lock.
    pub fn walk_redone(&self) {
        self.lane.counters().walk_redone();
    }

    /// Counts a delete refused on this transaction's lane ([`super::LaneStat::walk_refusals`]) and
    /// answers its error: `ZN-S333` ([`DbError::Unsettled`]) after `tries` walks that never settled.
    #[must_use]
    pub fn walk_refused(&self, tries: u32) -> DbError {
        self.lane.counters().walk_refused();
        DbError::Unsettled { tries }
    }
}

impl Drop for Tx {
    fn drop(&mut self) {
        // Closing the connection is the only rollback that needs no await; the server stops a
        // statement still running within its client check. The share is released with this value,
        // and the lane opens a replacement connection in the background.
        if let Some(client) = self.client.take() {
            drop(client);
            self.lane.refill();
        }
    }
}

pub(super) fn aborted() -> DbError {
    DbError::Query {
        sqlstate: Some("25P02".to_owned()),
        constraint: None,
        message: "the transaction was aborted by an earlier error".to_owned(),
    }
}

/// Marks the transaction failed unless the statement it guards completes successfully: an error, or
/// the future being dropped mid-flight, leaves the flag set. The flag only ever goes false to true.
pub(super) struct Pending<'a> {
    failed: &'a AtomicBool,
    armed: bool,
}

impl<'a> Pending<'a> {
    pub(super) fn arm(failed: &'a AtomicBool) -> Self {
        Self {
            failed,
            armed: true,
        }
    }

    /// The statement finished; `ok` says whether it succeeded.
    pub(super) fn settle(mut self, ok: bool) {
        self.armed = !ok;
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.failed.store(true, Ordering::Release);
        }
    }
}

/// The rows of a numbered insert ([`render::INSERT_ORDER`] first) in the order of their numbers,
/// without the number: exactly one row per number from 1 to `count`.
pub(crate) fn in_insert_order(rows: Vec<Row>, count: usize) -> Result<Vec<Row>, DbError> {
    let unmatched = |what: &str| {
        DbError::Decode(format!(
            "an insert of {count} rows returned {what}, so its rows cannot be matched to the \
             inserted ones"
        ))
    };
    if rows.len() != count {
        return Err(unmatched(&format!("{} rows", rows.len())));
    }
    let mut ordered: Vec<Option<Row>> = vec![None; count];
    for mut row in rows {
        let n = match row.first() {
            Some(Some(Value::Int(n))) => usize::try_from(*n)
                .ok()
                .filter(|&n| (1..=count).contains(&n)),
            _ => None,
        };
        let Some(slot) = n.and_then(|n| ordered.get_mut(n - 1)) else {
            return Err(unmatched("a row without its number"));
        };
        if slot.is_some() {
            return Err(unmatched("a row number twice"));
        }
        row.remove(0);
        *slot = Some(row);
    }
    // Every slot is filled: `count` rows, each in its own slot.
    Ok(ordered.into_iter().flatten().collect())
}

/// Shared between a caller (a request and its deadline) and the transactions committed under it:
/// whether one of them sent `COMMIT`. A caller cut off after that cannot say the change was not
/// made: its answer is "outcome unknown" (`ZN-S329`).
#[derive(Debug, Clone, Default)]
pub struct CommitWatch {
    sent: Arc<AtomicBool>,
}

tokio::task_local! {
    static WATCH: CommitWatch;
}

impl CommitWatch {
    /// Runs `f` with this watch seeing every [`Tx::commit`] inside it.
    pub async fn watch<F: Future>(&self, f: F) -> F::Output {
        WATCH.scope(self.clone(), f).await
    }

    /// Whether a transaction committed under [`CommitWatch::watch`] sent `COMMIT`.
    #[must_use]
    pub fn sent(&self) -> bool {
        self.sent.load(Ordering::Acquire)
    }
}

/// Tells the [`CommitWatch`] the caller runs under (if any) that a `COMMIT` is being sent: a wave
/// ending in `COMMIT` sends it with its statements.
pub(super) fn commit_sent() {
    let _ = WATCH.try_with(|w| w.sent.store(true, Ordering::Release));
}

// ── An update's old values, by id (docs/decisions.md 3.1, build step 1) ──

/// `rows` ordered by their first column, a record id: Postgres documents no order for `RETURNING`.
///
/// # Errors
/// `ZN-S322` when a row does not start with an id.
pub(crate) fn by_id(rows: Vec<Row>) -> Result<Vec<Row>, DbError> {
    let mut keyed = rows
        .into_iter()
        .map(|r| match r.first() {
            Some(Some(Value::Int(id))) => Ok((*id, r)),
            _ => Err(DbError::Decode(
                "an update's returned row does not start with its id".to_owned(),
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    keyed.sort_unstable_by_key(|(id, _)| *id);
    Ok(keyed.into_iter().map(|(_, r)| r).collect())
}

/// The walk number a [`Tx::parked`] value holds.
fn unpark(v: u64) -> Option<u32> {
    v.checked_sub(1).and_then(|n| u32::try_from(n).ok())
}

// ── Caller checks (docs/decisions.md 2.2 "Caller checks") ──

impl Tx {
    /// Runs a [`crate::query::Failing`] inside the transaction (it sees the transaction's own
    /// writes): `(check number, op position)` of each check with a row that does not pass, in check
    /// order, the lowest position of each. One statement that never raises, so a caller can send it
    /// together with another statement of the transaction (both awaited at once ride one round
    /// trip) and the transaction stays usable whatever it answers.
    ///
    /// # Errors
    /// `ZN-S317` for no check or a check listing no row (nothing sent); as [`Tx::select`];
    /// `ZN-S322` for an answer of another shape.
    pub async fn failing(&self, q: &crate::query::Failing) -> Result<Vec<(usize, u32)>, DbError> {
        let rows = self.rows(q.tenant, render::failing(q)).await?;
        render::failing_rows(&rows, q.checks.len())
    }
}

// ── Rows removed by a key column (docs/decisions.md 2.2 "Removing users", #833 step 3) ──

impl Tx {
    /// Runs a [`crate::query::DeleteKeyed`]: deletes the rows whose key is one of `q.keys` and
    /// answers the key of each row deleted, in the order Postgres returns them. One statement.
    ///
    /// # Errors
    /// `ZN-S334` ([`DbError::LockCapSetting`]) more distinct keys than [`Tx::lock_cap`] (a repeat
    /// counts once), refused before anything is sent (the caller hands more to a job, never cuts
    /// them); `ZN-S302` no key (nothing sent); as [`Tx::select`]; `ZN-S322` an answer of another
    /// shape.
    pub async fn delete_keyed(&self, q: &crate::query::DeleteKeyed) -> Result<Vec<i64>, DbError> {
        // Counted without repeats: a repeated key deletes no second row. Within the cap as given,
        // it is within the cap without repeats, so only a longer list is sorted here.
        let mut asked = u32::try_from(q.keys.len()).unwrap_or(u32::MAX);
        if asked > self.lane.lock_cap {
            let mut keys = q.keys.clone();
            keys.sort_unstable();
            keys.dedup();
            asked = u32::try_from(keys.len()).unwrap_or(u32::MAX);
        }
        if asked > self.lane.lock_cap {
            return Err(DbError::LockCapSetting {
                asked,
                max: self.lane.lock_cap,
            });
        }
        self.rows(q.tenant, render::delete_keyed(q))
            .await?
            .into_iter()
            .map(|row| match row.as_slice() {
                [Some(Value::Int(key))] => Ok(*key),
                _ => Err(DbError::Decode(
                    "a keyed delete answers one int8 key a row".to_owned(),
                )),
            })
            .collect()
    }
}

// ── Rows locked before a read that finds who names them | docs/decisions.md 2.2, #998 ──

impl Tx {
    /// Runs the locking reads `locks` in order ([`render::select_for_update`]) and then `q`, all sent
    /// together: one round trip, `locks.len() + 1` statements. `q` takes its snapshot after the last
    /// lock, so it sees what every transaction the locks waited for committed. The rows of `q`.
    ///
    /// # Errors
    /// As [`Tx::select_for_update`]; the transaction is then aborted.
    pub async fn lock_then_select(
        &self,
        locks: &[(Select, RowLock)],
        q: &Select,
    ) -> Result<Vec<Row>, DbError> {
        if locks.is_empty() {
            return self.select(q).await;
        }
        let firsts = self.locking(locks)?;
        let read = render::select(q)?;
        let (_, rows) = self.counts_then_rows(q.tenant, &firsts, 0, &read).await?;
        Ok(rows)
    }

    /// Runs the locking reads `locks` in order, all sent together: one round trip, and nothing sent
    /// for none. Their rows are dropped: only the locks are kept.
    ///
    /// # Errors
    /// As [`Tx::select_for_update`]; the transaction is then aborted.
    pub async fn lock_rows(&self, locks: &[(Select, RowLock)]) -> Result<(), DbError> {
        let Some((last, firsts)) = locks.split_last() else {
            return Ok(());
        };
        if firsts.is_empty() {
            self.select_for_update(&last.0, last.1).await?;
            return Ok(());
        }
        let firsts = self.locking(firsts)?;
        let read = render::select_for_update(&last.0, last.1)?;
        self.counts_then_rows(last.0.tenant, &firsts, 0, &read)
            .await?;
        Ok(())
    }

    /// The statements of `locks`, each refused unless it is this transaction's tenant's.
    fn locking(&self, locks: &[(Select, RowLock)]) -> Result<Vec<Statement>, DbError> {
        locks
            .iter()
            .map(|(q, lock)| {
                self.client(q.tenant)?;
                Ok(render::select_for_update(q, *lock)?)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(n: i64, id: i64) -> Row {
        vec![Some(Value::Int(n)), Some(Value::Int(id)), None]
    }

    #[test]
    fn inserted_rows_come_back_in_insert_order_whatever_order_postgres_returns() {
        let returned = vec![numbered(3, 30), numbered(1, 10), numbered(2, 20)];
        let rows = in_insert_order(returned, 3).ok();
        assert_eq!(
            rows,
            Some(vec![
                vec![Some(Value::Int(10)), None],
                vec![Some(Value::Int(20)), None],
                vec![Some(Value::Int(30)), None],
            ])
        );
    }

    #[test]
    fn rows_that_cannot_be_matched_are_refused() {
        let refused = |rows: Vec<Row>, count: usize| match in_insert_order(rows, count) {
            Ok(r) => panic!("matched {r:?}"),
            Err(e) => {
                assert_eq!(e.code(), "ZN-S322");
                e.to_string()
            }
        };
        assert!(refused(vec![numbered(1, 10)], 2).contains("returned 1 rows"));
        assert!(refused(vec![numbered(1, 10), numbered(1, 11)], 2).contains("number twice"));
        for bad in [0, 3, -1] {
            let text = refused(vec![numbered(1, 10), numbered(bad, 11)], 2);
            assert!(text.contains("without its number"), "{text}");
        }
        let text = refused(vec![vec![Some(Value::Text("1".into()))]], 1);
        assert!(text.contains("without its number"), "{text}");
        assert!(refused(vec![vec![]], 1).contains("without its number"));
        assert_eq!(in_insert_order(vec![], 0).ok(), Some(vec![]));
    }

    #[test]
    fn a_connection_lost_inside_a_transaction_ended_it() {
        let lost: Result<(), DbError> = Err(DbError::Connect("connection closed".into()));
        assert!(matches!(ended(lost), Err(DbError::Ended(_))));
        for s in ["57P01", "57P02", "57P03"] {
            let killed: Result<(), DbError> = Err(DbError::Query {
                sqlstate: Some(s.to_owned()),
                constraint: None,
                message: "terminating connection due to administrator command".into(),
            });
            let e = ended(killed).err();
            assert_eq!(e.as_ref().map(DbError::code), Some("ZN-S320"), "{s}");
            assert!(e.is_some_and(|e| e.to_string().contains(s)));
        }
        let other: Result<(), DbError> = Err(DbError::Query {
            sqlstate: Some("23505".into()),
            constraint: None,
            message: "duplicate".into(),
        });
        assert_eq!(ended(other).err().map(|e| e.code()), Some("ZN-S321"));
    }

    #[test]
    fn a_lost_commit_has_an_unknown_outcome_and_a_refused_one_is_passed_on() {
        let query = |s: Option<&str>| DbError::Query {
            sqlstate: s.map(str::to_owned),
            constraint: None,
            message: "m".into(),
        };
        let lost = || DbError::Connect("connection closed".into());
        // Lost: the outcome of a COMMIT is unknown, a ROLLBACK rolled back.
        assert!(
            session_gone(false, false, None),
            "no answer from the server"
        );
        assert!(session_gone(false, false, Some("57P01")));
        assert!(session_gone(false, true, Some("25P04")), "a fatal answer");
        for (e, state) in [
            (lost(), None),
            (query(Some("57P01")), Some("57P01")),
            (
                DbError::Ended("transaction timeout (25P04)".into()),
                Some("25P04"),
            ),
            (query(None), None),
        ] {
            let commit = finish_failed(Verb::Commit, state, e.clone(), true);
            assert!(matches!(&commit, DbError::CommitUnknown(_)), "{commit:?}");
            assert_eq!(commit.code(), "ZN-S329");
            let rollback = finish_failed(Verb::Rollback, state, e.clone(), true);
            assert_eq!(rollback.code(), "ZN-S320", "{rollback:?}");
        }
        // Ended while idle in the transaction: before the COMMIT was read, so nothing committed.
        let idle = DbError::Ended("idle-in-transaction timeout (25P03)".into());
        let e = finish_failed(Verb::Commit, Some(IDLE_ENDED), idle, true);
        assert!(matches!(e, DbError::Ended(_)), "{e:?}");
        // A fatal answer or a closed connection is gone whatever the error says.
        assert!(session_gone(true, false, Some("XX000")));
        assert!(session_gone(false, true, Some("XX000")));
        let fatal = finish_failed(Verb::Rollback, Some("XX000"), query(Some("XX000")), true);
        assert!(
            matches!(&fatal, DbError::Ended(m) if m.contains("XX000")),
            "{fatal:?}"
        );
        // Refused on a healthy session: passed on as it is, the connection kept.
        for s in ["23505", "40001"] {
            assert!(!session_gone(false, false, Some(s)));
            let e = finish_failed(Verb::Commit, Some(s), query(Some(s)), false);
            assert_eq!(e.sqlstate(), Some(s));
        }
        assert_eq!(Verb::Commit.sql(), "COMMIT");
        assert_eq!(Verb::Rollback.sql(), "ROLLBACK");
    }

    #[test]
    fn pending_sets_the_flag_unless_settled_ok() {
        let failed = AtomicBool::new(false);
        Pending::arm(&failed).settle(true);
        assert!(!failed.load(Ordering::Acquire));
        drop(Pending::arm(&failed)); // cancelled mid-flight
        assert!(failed.load(Ordering::Acquire));
        let failed = AtomicBool::new(false);
        Pending::arm(&failed).settle(false);
        assert!(failed.load(Ordering::Acquire));
        // Never reset: a later success leaves it set.
        Pending::arm(&failed).settle(true);
        assert!(failed.load(Ordering::Acquire));
    }

    // ── An update's old values, by id | build step 1 ──

    #[test]
    fn old_rows_come_back_by_id_whatever_order_postgres_returns() {
        let old = |id: i64, v: &str| vec![Some(Value::Int(id)), Some(Value::Text(v.into()))];
        let rows = by_id(vec![old(30, "c"), old(10, "a"), old(20, "b")]).ok();
        assert_eq!(rows, Some(vec![old(10, "a"), old(20, "b"), old(30, "c")]));
        assert_eq!(by_id(vec![]).ok(), Some(vec![]));
    }

    #[test]
    fn an_old_row_not_led_by_an_id_is_refused() {
        for bad in [
            vec![Some(Value::Text("10".into())), None],
            vec![None, Some(Value::Int(10))],
            vec![],
        ] {
            let e = by_id(vec![vec![Some(Value::Int(1))], bad.clone()]).err();
            assert_eq!(e.as_ref().map(DbError::code), Some("ZN-S322"), "{bad:?}");
            assert!(
                e.is_some_and(|e| e.to_string().contains("does not start with its id")),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_parked_value_holds_one_walk_or_none() {
        assert_eq!(unpark(0), None);
        assert_eq!(unpark(1), Some(0));
        assert_eq!(unpark(u64::from(u32::MAX) + 1), Some(u32::MAX));
        assert_eq!(unpark(u64::from(u32::MAX) + 2), None);
    }
}
