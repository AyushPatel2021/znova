//! Waves: statements sent together without waiting for each other's answers (docs/decisions.md 8
//! "Waves", CLAUDE.md rule 17).
//!
//! [`Db::write`] sends `BEGIN` with the tenant and the [`Opening`], every statement of the wave
//! and `COMMIT` (or `ROLLBACK`) in one go: one round trip for the whole write, whatever its length.
//! [`Db::open`] leaves the transaction open for more waves ([`Tx::send`], [`Tx::finish`]): the
//! 2-round-trip path, when Rust needs an answer (a sandbox call) before the next statements.
//!
//! Verdicts Rust does not need are computed in SQL ([`crate::query::Guard`],
//! [`crate::query::Lock`]): a failing check raises a SQLSTATE of ours, so `COMMIT` can sit in the
//! same pipeline. **The commit rule:** a write committed only if every statement and the `COMMIT`
//! succeeded. A `COMMIT` in an aborted transaction answers `ROLLBACK` without an error, so its
//! reply is never trusted alone: the first failure decides, and later statements (which fail
//! `25P02`) are not reported. A connection lost with the `COMMIT` sent and no server answer to an
//! earlier statement is [`Outcome::Unknown`] (`ZN-S329`): the transaction may have committed.
//!
//! **Sending:** every item renders to its statement before anything is sent (a refusal sends
//! nothing and costs no statement). The requests are created and first polled in item order by a
//! small ordered join, and the client queues a request on its first poll, so the wire order is the
//! item order. A dropped wave future marks its transaction failed, and a dropped [`Tx`] closes its
//! connection (the server stops within its client check and rolls back).
//!
//! **Prepared texts:** write texts are not prepared per writer: they change with the row count
//! until writes bind arrays (C4b), and a cache of one-off texts would only churn. The exception is a
//! closed set of crate constants (the job lease, [`super::generic`]): an opening wave of only those
//! runs them prepared on the connection, on a generic plan, and resends itself once when a prepared
//! one turns out stale.

use std::future::{Future, poll_fn};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::task::Poll;

use tokio_postgres::Client;

use super::generic::{self, FORCE_GENERIC, Generic};
use super::tx::{self, Pending, Verb};
use super::{Db, Leased, Opening, ReadRows, Row, Tx, decode_row, read};
use crate::audit::{KINDS, Kind};
use crate::error::{DbError, RenderError};
use crate::meter;
use crate::param::{texts, typed};
use crate::query::{
    Bump, Delete, DeleteLinks, Guard, Insert, Lock, Read, Recompute, Select, Statement, TenantId,
    Update,
};
use crate::render;

/// Most statements one wave holds (besides `BEGIN` and its end): a write set's statements per
/// (model, op) batch, guards and its answer read stay far below it. Above it the wave is refused
/// before anything is sent (`ZN-S316`). A protocol bound that data never reaches: a caller whose
/// wave grows with its data (a record write's closing statements, zn-server `records::key::waves`)
/// splits it into waves of at most this many, in order.
pub const MAX_WAVE_ITEMS: usize = 64;

/// Statements sent together without waiting: on the wire in push order, answered by position.
/// Inside a transaction a wave costs one round trip whatever its length.
///
/// Positions are the seam for whatever a write needs first or last: a request key's claim is the
/// item pushed first, its finish the last item before [`End::Commit`]; the caller keeps their
/// positions and reads their answers back by them.
#[derive(Debug, Clone, Default)]
pub struct Wave<'a> {
    items: Vec<Item>,
    /// The late-bound arguments of the statements (`$ctx`, `$date`) borrow for `'a` once they land.
    args: PhantomData<&'a ()>,
}

impl Wave<'_> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            args: PhantomData,
        }
    }

    /// Adds a statement; returns its position, which the caller keeps to read its answer
    /// ([`Answers::get`]) and to map a failure ([`WaveError::at`]) back to its op.
    pub fn push(&mut self, item: Item) -> usize {
        self.items.push(item);
        self.items.len() - 1
    }

    /// How many statements the wave holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// One statement of a [`Wave`] and the [`Answer`] it gets.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// [`Answer::Read`].
    Read(Read),
    /// [`Answer::Rows`].
    Select(Select),
    /// [`Answer::Rows`] in insert order with `returning`, [`Answer::Count`] without.
    Insert(Insert),
    /// [`Answer::Count`]: rows that matched their id and the filter; with `old`, [`Answer::Rows`]:
    /// each updated row's id and old values, by id ([`Tx::update_old`]).
    Update(Update),
    /// [`Answer::Count`].
    Delete(Delete),
    /// [`Answer::Count`].
    DeleteLinks(DeleteLinks),
    /// [`Answer::Ids`]: the rows whose values changed.
    Recompute(Recompute),
    /// [`Answer::Done`], or the wave fails with `ZN-S330`.
    Guard(Guard),
    /// [`Answer::Ids`], locked, in id order; more than its cap fails the wave with `ZN-S334`.
    Lock(Lock),
    /// [`Answer::Rows`] or [`Answer::Count`]: a fixed statement of this crate (a request key's
    /// claim and finish, [`crate::request_key`]).
    Fixed(Fixed),
}

impl Item {
    fn tenant(&self) -> TenantId {
        match self {
            Self::Read(q) => q.root.tenant,
            Self::Select(q) => q.tenant,
            Self::Insert(q) => q.tenant,
            Self::Update(q) => q.tenant,
            Self::Delete(q) => q.tenant,
            Self::DeleteLinks(q) => q.tenant,
            Self::Recompute(q) => q.tenant,
            Self::Guard(q) => q.tenant,
            Self::Lock(q) => q.tenant,
            Self::Fixed(q) => q.tenant,
        }
    }

    /// Its kind, for logs (never its values).
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Read(_) => "read",
            Self::Select(_) => "select",
            Self::Insert(_) => "insert",
            Self::Update(_) => "update",
            Self::Delete(_) => "delete",
            Self::DeleteLinks(_) => "delete links",
            Self::Recompute(_) => "recompute",
            Self::Guard(_) => "guard",
            Self::Lock(_) => "lock",
            Self::Fixed(q) => q.what,
        }
    }

    /// Whether its answer is rows (else an affected-row count).
    fn rows(&self) -> bool {
        match self {
            Self::Read(_) | Self::Select(_) | Self::Recompute(_) | Self::Lock(_) => true,
            Self::Insert(q) => !q.returning.is_empty(),
            Self::Update(q) => !q.old.is_empty(),
            Self::Delete(_) | Self::DeleteLinks(_) | Self::Guard(_) => false,
            Self::Fixed(q) => q.rows,
        }
    }

    fn render(&self, lane: &Leased) -> Result<Statement, DbError> {
        Ok(match self {
            Self::Read(q) => {
                crate::budget::check(q, lane.answer_cells)?;
                render::read(q)?
            }
            Self::Select(q) => render::select(q)?,
            Self::Insert(q) => render::insert(q)?,
            Self::Update(q) => render::update(q)?,
            Self::Delete(q) => render::delete(q)?,
            Self::DeleteLinks(q) => render::delete_links(q)?,
            Self::Recompute(q) => render::recompute(q)?,
            Self::Guard(q) => render::guard(q)?,
            Self::Lock(q) => {
                if q.cap > lane.lock_cap {
                    return Err(DbError::LockCapSetting {
                        asked: q.cap,
                        max: lane.lock_cap,
                    });
                }
                render::lock(q)?
            }
            Self::Fixed(q) => q.statement.clone(),
        })
    }

    /// The kind of audit record it appends, if it is an audit append.
    fn audit(&self) -> Option<Kind> {
        match self {
            Self::Fixed(q) => q.audit,
            _ => None,
        }
    }
}

/// How a wave's transaction ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Commit,
    /// The dry run of an `ai: confirm` proposal: every statement runs, nothing is kept.
    Rollback,
}

impl End {
    fn verb(self) -> Verb {
        match self {
            Self::Commit => Verb::Commit,
            Self::Rollback => Verb::Rollback,
        }
    }
}

/// The answers of a wave, by the positions [`Wave::push`] returned.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Answers(Vec<Answer>);

impl Answers {
    #[must_use]
    pub fn get(&self, position: usize) -> Option<&Answer> {
        self.0.get(position)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn into_vec(self) -> Vec<Answer> {
        self.0
    }
}

/// What one statement of a wave answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Rows(Vec<Row>),
    Read(ReadRows),
    Count(u64),
    Ids(Vec<i64>),
    Done,
}

/// Whether anything of a failed wave was kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing of the transaction is or will be committed (it was rolled back, or it is aborted
    /// and its end rolls it back).
    RolledBack,
    /// The connection was lost after `COMMIT` was sent and before an answer said otherwise: it
    /// may have committed (`ZN-S329`). Read before repeating it.
    Unknown,
    /// Every statement and the `COMMIT` succeeded, but an answer could not be decoded (`ZN-S322`,
    /// a bug): the write is saved.
    Committed,
}

/// The first statement of a wave that failed (later ones fail `25P02` and are not reported), or
/// the transaction's start or end.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveError {
    /// The failing statement's position; `None` for `BEGIN`, the end, a lost connection with no
    /// statement to blame, or a refusal of the whole wave.
    pub at: Option<usize>,
    pub error: DbError,
    pub outcome: Outcome,
}

impl WaveError {
    /// A refusal of the whole wave before anything was sent.
    fn before(error: DbError) -> Self {
        Self {
            at: None,
            error,
            outcome: Outcome::RolledBack,
        }
    }

    #[must_use]
    pub fn code(&self) -> &'static str {
        self.error.code()
    }
}

impl std::fmt::Display for WaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)?;
        if let Some(at) = self.at {
            write!(f, " (statement {at} of the wave)")?;
        }
        Ok(())
    }
}

impl std::error::Error for WaveError {}

/// What the waves of a pool sent and how they ended, for metrics (rule 20). Counts what went to
/// the server: a wave sent again on a fresh connection (its first writer's session was gone at
/// `BEGIN`) counts as two waves, the first of them failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaveStats {
    /// Waves sent (a refused wave sends nothing and is not counted).
    pub waves: u64,
    /// Statements sent in them, `BEGIN` with its settings and the end counted as one each.
    pub statements: u64,
    /// Waves that ended in a successful `COMMIT`.
    pub committed: u64,
    /// Waves that failed (verdicts included).
    pub failed: u64,
    /// Failures that were a guard's verdict (`ZN-S330`) or a lock above its cap (`ZN-S334`).
    pub verdicts: u64,
    /// Failures whose outcome is unknown (`ZN-S329`).
    pub unknown: u64,
    /// Statements writer connections prepared for a generic opening wave (the job lease,
    /// docs/decisions.md 2.3 *Prepared lease*): one per connection and statement, and one more after
    /// a stale one.
    pub prepared: u64,
}

/// The audit records a pool's transactions committed, by [`Kind`] ([`Db::audit_writes`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuditWriteStats {
    written: [u64; KINDS.len()],
}

impl AuditWriteStats {
    /// The records of `kind` committed.
    #[must_use]
    pub fn get(&self, kind: Kind) -> u64 {
        self.written.get(kind.place()).copied().unwrap_or(0)
    }

    /// Every kind with its count, in [`KINDS`] order (kinds with none included).
    pub fn iter(&self) -> impl Iterator<Item = (Kind, u64)> + '_ {
        KINDS.iter().map(|k| (*k, self.get(*k)))
    }
}

#[derive(Debug, Default)]
pub(super) struct Counters {
    waves: AtomicU64,
    statements: AtomicU64,
    committed: AtomicU64,
    failed: AtomicU64,
    verdicts: AtomicU64,
    unknown: AtomicU64,
    prepared: AtomicU64,
    /// Audit records committed, by [`Kind`] (its place in [`KINDS`]).
    audits: [AtomicU64; KINDS.len()],
    /// Delete jobs refused for a dead queue job, their queue jobs requeued, and ended jobs' dead
    /// queue jobs resumed and abandoned, committed ([`Db::cascade_refusals`]).
    dead: [AtomicU64; 4],
}

impl Counters {
    fn sent(&self, statements: usize) {
        self.waves.fetch_add(1, Ordering::Relaxed);
        self.statements.fetch_add(
            u64::try_from(statements).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    fn ended(&self, r: Result<&Answers, &WaveError>, end: Option<End>) {
        match r {
            Ok(_) if end == Some(End::Commit) => {
                self.committed.fetch_add(1, Ordering::Relaxed);
            }
            Ok(_) => {}
            Err(e) => {
                self.failed.fetch_add(1, Ordering::Relaxed);
                if matches!(e.error, DbError::Verdict { .. } | DbError::LockCap { .. }) {
                    self.verdicts.fetch_add(1, Ordering::Relaxed);
                }
                if e.outcome == Outcome::Unknown {
                    self.unknown.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    fn snapshot(&self) -> WaveStats {
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        WaveStats {
            waves: get(&self.waves),
            statements: get(&self.statements),
            committed: get(&self.committed),
            failed: get(&self.failed),
            verdicts: get(&self.verdicts),
            unknown: get(&self.unknown),
            prepared: get(&self.prepared),
        }
    }

    fn audited(&self, kinds: impl IntoIterator<Item = Kind>) {
        for kind in kinds {
            if let Some(n) = self.audits.get(kind.place()) {
                n.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn audit_snapshot(&self) -> AuditWriteStats {
        AuditWriteStats {
            written: std::array::from_fn(|i| {
                self.audits.get(i).map_or(0, |n| n.load(Ordering::Relaxed))
            }),
        }
    }
}

/// Checks and renders every item for `tenant`, before anything is sent.
fn prepare(
    items: &[Item],
    tenant: TenantId,
    lane: &Leased,
    empty_ok: bool,
) -> Result<Vec<Statement>, WaveError> {
    if items.is_empty() && !empty_ok {
        return Err(WaveError::before(DbError::Wave(
            "it holds no statement".to_owned(),
        )));
    }
    if items.len() > MAX_WAVE_ITEMS {
        return Err(WaveError::before(DbError::Wave(format!(
            "it holds {} statements, more than {MAX_WAVE_ITEMS}",
            items.len()
        ))));
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let at = |error| WaveError {
                at: Some(i),
                error,
                outcome: Outcome::RolledBack,
            };
            if item.tenant() != tenant {
                return Err(at(DbError::TenantMismatch {
                    transaction: tenant.0,
                    statement: item.tenant().0,
                }));
            }
            item.render(lane).map_err(at)
        })
        .collect()
}

/// What one request of the pipeline answered: rows, or an affected-row count (0 for `BEGIN` and
/// the end).
pub(super) enum Raw {
    Rows(Vec<tokio_postgres::Row>),
    Count(u64),
}

pub(super) type Reply = Result<Raw, tokio_postgres::Error>;
pub(super) type Request<'c> = Pin<Box<dyn Future<Output = Reply> + Send + 'c>>;

/// One rendered statement on the extended protocol, its parameters as text with their declared
/// types ([`crate::param::typed`]).
pub(super) fn statement<'c>(client: &'c Client, st: &'c Statement, rows: bool) -> Request<'c> {
    Box::pin(async move {
        let texts = texts(&st.params);
        let refs = typed(&texts, &st.sql);
        meter::record(st);
        let _sent = meter::send(1);
        if rows {
            client.query_typed(&st.sql, &refs).await.map(Raw::Rows)
        } else {
            client.execute_typed(&st.sql, &refs).await.map(Raw::Count)
        }
    })
}

/// A simple-protocol request of `statements` statements (`BEGIN` with its settings, the end).
pub(super) fn simple<'c>(client: &'c Client, sql: &'c str, statements: u32) -> Request<'c> {
    Box::pin(async move {
        let _sent = meter::send(statements);
        client.batch_execute(sql).await.map(|()| Raw::Count(0))
    })
}

/// Awaits every request together, polling them in order: each is queued on its first poll, so
/// they go out in order and ride one round trip. Answers in the same order.
///
/// A request that answers on its very first poll with what `unsent` calls a failure never reached
/// the server (the client could not queue it): the requests after it are then never polled, so
/// nothing behind it goes out, above all not the `COMMIT`. Their places answer `None`.
pub(crate) async fn together<T>(
    mut requests: Vec<Pin<Box<dyn Future<Output = T> + Send + '_>>>,
    unsent: impl Fn(&T) -> bool,
) -> Vec<Option<T>> {
    let mut out: Vec<Option<T>> = requests.iter().map(|_| None).collect();
    let mut polled = vec![false; requests.len()];
    let mut stopped = false;
    poll_fn(|cx| {
        let mut waiting = false;
        for ((request, slot), polled) in requests.iter_mut().zip(out.iter_mut()).zip(&mut polled) {
            if slot.is_some() || (stopped && !*polled) {
                continue;
            }
            let first = !*polled;
            *polled = true;
            match request.as_mut().poll(cx) {
                Poll::Ready(reply) => {
                    stopped |= first && unsent(&reply);
                    *slot = Some(reply);
                }
                Poll::Pending => waiting = true,
            }
        }
        if waiting {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    out
}

/// A reply that failed with no answer from the server.
pub(super) fn unanswered(reply: &Reply) -> bool {
    reply.as_ref().is_err_and(|e| e.as_db_error().is_none())
}

/// A failed wave and whether it may run again on a fresh connection.
struct Failed {
    error: WaveError,
    /// `BEGIN` found the session gone before anything of the wave could run.
    fresh: bool,
}

/// The pipeline's answers judged by the commit rule.
struct Judged {
    result: Result<Answers, Failed>,
    /// The connection cannot be used again.
    gone: bool,
    /// The wave failed on a prepared generic statement the server refused as stale: its slot is to
    /// be emptied and the opening wave sent again ([`super::generic`]).
    stale: Option<Generic>,
}

impl Tx {
    /// Sends `begin` (when given), the statements and `end` (when given) as one pipeline on this
    /// transaction's connection and judges the answers. The transaction is marked failed unless
    /// everything succeeded.
    async fn run(
        &self,
        begin: Option<&Begin>,
        items: &[Item],
        statements: &[Statement],
        end: Option<End>,
    ) -> Judged {
        let Some(pooled) = self.client.as_ref() else {
            return Judged {
                result: Err(Failed {
                    error: WaveError::before(tx::aborted()),
                    fresh: false,
                }),
                gone: true,
                stale: None,
            };
        };
        let client: &Client = pooled;
        if client.is_closed() {
            // Known before anything is sent: nothing of the wave ran, whatever its end.
            self.failed.store(true, Ordering::Release);
            return Judged {
                result: Err(Failed {
                    error: WaveError::before(DbError::Ended(
                        "the connection closed before the wave was sent".to_owned(),
                    )),
                    fresh: begin.is_some(),
                }),
                gone: true,
                stale: None,
            };
        }
        let mut requests = Vec::with_capacity(statements.len() + 2);
        if let Some(b) = begin {
            requests.push(simple(client, &b.sql, b.statements));
        }
        let generic = begin.is_some_and(|b| b.generic);
        // The prepared generic statements of this wave, by position (`None`: unnamed or a miss).
        let mut hits: Vec<Option<Generic>> = vec![None; items.len()];
        for ((item, st), hit) in items.iter().zip(statements).zip(&mut hits) {
            match generic.then(|| Generic::of(&st.sql)).flatten() {
                Some(g) => {
                    let (request, prepared) = generic::request(
                        client,
                        pooled.slots(),
                        g,
                        st,
                        item.rows(),
                        &self.lane.waves.prepared,
                    );
                    *hit = prepared.then_some(g);
                    requests.push(request);
                }
                None => requests.push(statement(client, st, item.rows())),
            }
        }
        if let Some(end) = end {
            if end == End::Commit {
                tx::commit_sent();
            }
            requests.push(simple(client, end.verb().sql(), 1));
        }
        self.lane.waves.sent(requests.len());
        let pending = Pending::arm(&self.failed);
        // One round trip for the meter however soon the first answer is read (MR-5).
        let wave = meter::hold();
        let replies = together(requests, unanswered).await;
        drop(wave);
        let mut judged = judge(client, items, replies, begin.is_some(), end);
        judged.stale = stale(&judged.result, &hits);
        pending.settle(judged.result.is_ok());
        self.lane
            .waves
            .ended(judged.result.as_ref().map_err(|f| &f.error), end);
        self.tally(items, &judged.result, end);
        if let Err(f) = &judged.result {
            // Counts a statement or lock timeout of the lane.
            let _ = self.lane.seen(Err::<(), _>(f.error.error.clone()));
            let item = f.error.at.and_then(|i| items.get(i)).map(Item::kind);
            tracing::warn!(
                at = f.error.at,
                item,
                code = f.error.code(),
                sqlstate = f.error.error.sqlstate(),
                "a wave failed"
            );
        }
        judged
    }

    /// Takes the connection out once the transaction ended: back to the lane, or closed when the
    /// session is gone.
    fn release(&mut self, gone: bool) {
        if let Some(client) = self.client.take() {
            if gone || client.is_closed() {
                drop(client);
                self.lane.refill();
            } else {
                self.lane.give_back([client]);
            }
        }
    }

    /// Sends `wave` in this transaction, one round trip; the transaction stays open.
    ///
    /// # Errors
    /// `ZN-S316` an empty or oversized wave, `ZN-S323` a statement for another tenant, render
    /// errors, `ZN-S332`, `ZN-S334`, all before sending; then the first failing statement
    /// (`ZN-S330` a verdict, `ZN-S334` a lock above its cap, `ZN-S321`, `ZN-S320`). After a
    /// failure the transaction is aborted: further waves fail `25P02` and its end rolls back.
    pub async fn send(&self, wave: Wave<'_>) -> Result<Answers, WaveError> {
        if self.failed.load(Ordering::Acquire) {
            return Err(WaveError::before(tx::aborted()));
        }
        let statements = prepare(&wave.items, self.tenant, &self.lane, false)?;
        self.run(None, &wave.items, &statements, None)
            .await
            .result
            .map_err(|f| f.error)
    }

    /// Sends `wave` and ends the transaction with `end` in the same round trip (an empty wave just
    /// ends it).
    ///
    /// # Errors
    /// As [`Tx::send`]; a transaction already failed is rolled back and answers `25P02`; a
    /// refused `COMMIT` (a deferred constraint) is its error with [`Outcome::RolledBack`], a lost
    /// one `ZN-S329` with [`Outcome::Unknown`].
    pub async fn finish(mut self, wave: Wave<'_>, end: End) -> Result<Answers, WaveError> {
        let prepared = if self.failed.load(Ordering::Acquire) {
            Err(WaveError::before(tx::aborted()))
        } else {
            prepare(&wave.items, self.tenant, &self.lane, true)
        };
        let statements = match prepared {
            Ok(statements) => statements,
            Err(e) => {
                // Nothing of the wave was sent; the transaction ends without it.
                let _ = self.rollback().await;
                return Err(e);
            }
        };
        let judged = self.run(None, &wave.items, &statements, Some(end)).await;
        self.release(judged.gone);
        judged.result.map_err(|f| f.error)
    }

    /// Keeps the audit records of a wave that answered until its transaction commits, then counts
    /// them with the ones kept before ([`Db::audit_writes`]); a failed or rolled-back transaction
    /// counts none. A wave whose `COMMIT` succeeded but whose answer could not be decoded
    /// ([`Outcome::Committed`]) committed its records, so they count.
    fn tally(&self, items: &[Item], result: &Result<Answers, Failed>, end: Option<End>) {
        let committed = match result {
            Ok(_) => end == Some(End::Commit),
            Err(f) => f.error.outcome == Outcome::Committed,
        };
        let wave = items.iter().filter_map(Item::audit);
        let mut kept = self.audits.lock().unwrap_or_else(PoisonError::into_inner);
        if committed {
            self.lane.waves.audited(kept.drain(..).chain(wave));
            self.settle_refusals(true);
        } else if result.is_err() || end.is_some() {
            kept.clear();
            self.settle_refusals(false);
        } else {
            kept.extend(wave);
        }
    }

    /// Counts the audit records kept by this transaction's waves once its `COMMIT` succeeded
    /// (`committed`), or forgets them ([`Tx::commit`], [`Tx::rollback`]).
    pub(super) fn settle_audits(&self, committed: bool) {
        let mut kept = self.audits.lock().unwrap_or_else(PoisonError::into_inner);
        if committed {
            self.lane.waves.audited(kept.drain(..));
        } else {
            kept.clear();
        }
        self.settle_refusals(committed);
    }
}

/// Applies the commit rule to the replies of `begin` (when sent), the items and `end` (when sent).
fn judge(
    client: &Client,
    items: &[Item],
    replies: Vec<Option<Reply>>,
    began: bool,
    end: Option<End>,
) -> Judged {
    // A request never sent (behind one the client could not queue) leaves the transaction open on
    // the server with only part of the wave: the connection is closed, which rolls it back.
    let gone = client.is_closed()
        || replies.iter().any(|r| match r {
            Some(r) => r.as_ref().is_err_and(|e| tx::gone(e, client)),
            None => true,
        });
    // The `COMMIT` went out only when it was polled: an unsent one cannot have committed.
    let commit_sent = end == Some(End::Commit) && replies.last().is_some_and(Option::is_some);
    let first = usize::from(began);
    let last = first + items.len();
    let Some(failed) = replies.iter().position(|r| !matches!(r, Some(Ok(_)))) else {
        let answers = replies
            .into_iter()
            .skip(first)
            .zip(items)
            .enumerate()
            .map(|(i, (reply, item))| match reply {
                Some(Ok(raw)) => answer(item, raw).map_err(|e| (i, e)),
                _ => Err((i, tx::aborted())),
            })
            .collect::<Result<Vec<_>, _>>();
        let result = answers.map(Answers).map_err(|(i, error)| Failed {
            error: WaveError {
                at: Some(i),
                error,
                outcome: if end == Some(End::Commit) {
                    Outcome::Committed
                } else {
                    Outcome::RolledBack
                },
            },
            fresh: false,
        });
        return Judged {
            result,
            gone,
            stale: None,
        };
    };
    let Some(Some(Err(e))) = replies.into_iter().nth(failed) else {
        return Judged {
            result: Err(Failed {
                error: WaveError::before(tx::aborted()),
                fresh: false,
            }),
            gone,
            stale: None,
        };
    };
    let answered = e.as_db_error().is_some();
    let sqlstate = e.code().map(|c| c.code().to_owned());
    let session_gone = tx::gone(&e, client);
    let error = if failed >= last
        && let Some(end) = end
    {
        let error = tx::finish_failed(
            end.verb(),
            sqlstate.as_deref(),
            DbError::from(e),
            session_gone,
        );
        let outcome = if matches!(error, DbError::CommitUnknown(_)) {
            Outcome::Unknown
        } else {
            Outcome::RolledBack
        };
        WaveError {
            at: None,
            error,
            outcome,
        }
    } else {
        let at = failed.checked_sub(first);
        if !answered && commit_sent {
            WaveError {
                at,
                error: DbError::CommitUnknown(format!(
                    "the connection was lost with the wave's COMMIT sent: {e}"
                )),
                outcome: Outcome::Unknown,
            }
        } else {
            WaveError {
                at,
                error: tx::ended_error(DbError::from(e)),
                outcome: Outcome::RolledBack,
            }
        }
    };
    let fresh = began && failed == 0 && session_gone && (answered || !commit_sent);
    Judged {
        result: Err(Failed { error, fresh }),
        gone,
        stale: None,
    }
}

/// One item's answer from what its statement returned.
fn answer(item: &Item, raw: Raw) -> Result<Answer, DbError> {
    let decoded = |rows: &[tokio_postgres::Row]| -> Result<Vec<Row>, DbError> {
        rows.iter().map(decode_row).collect()
    };
    match (item, raw) {
        (Item::Read(q), Raw::Rows(rows)) => read::decode(q, &rows).map(Answer::Read),
        (Item::Select(_), Raw::Rows(rows)) => decoded(&rows).map(Answer::Rows),
        (Item::Insert(q), Raw::Rows(rows)) => {
            tx::in_insert_order(decoded(&rows)?, q.rows.len()).map(Answer::Rows)
        }
        (Item::Update(q), Raw::Rows(rows)) if !q.old.is_empty() => {
            tx::by_id(decoded(&rows)?).map(Answer::Rows)
        }
        (Item::Recompute(_) | Item::Lock(_), Raw::Rows(rows)) => {
            render::returned_ids(&decoded(&rows)?).map(Answer::Ids)
        }
        (Item::Guard(_), Raw::Count(_)) => Ok(Answer::Done),
        (Item::Fixed(q), Raw::Rows(rows)) if q.rows => decoded(&rows).map(Answer::Rows),
        (Item::Fixed(q), Raw::Count(n)) if !q.rows => Ok(Answer::Count(n)),
        (
            Item::Insert(_) | Item::Update(_) | Item::Delete(_) | Item::DeleteLinks(_),
            Raw::Count(n),
        ) => Ok(Answer::Count(n)),
        (item, _) => Err(DbError::Decode(format!(
            "a {} in a wave got an answer of the other shape",
            item.kind()
        ))),
    }
}

impl Db {
    /// `BEGIN`, the tenant and `opening` in the first message, then `wave`, then `end`: one round
    /// trip for the whole write. Committed only if every statement and the `COMMIT` succeeded.
    ///
    /// # Errors
    /// As [`Tx::send`], and `ZN-S326` an opening bound too large, `ZN-S327` no writer free within
    /// the wait, `ZN-S320` no connection; a lost `COMMIT` is `ZN-S329` with
    /// [`Outcome::Unknown`]; an answer that cannot be decoded after a successful `COMMIT` is
    /// `ZN-S322` with [`Outcome::Committed`].
    pub async fn write(
        &self,
        tenant: TenantId,
        opening: Opening,
        wave: Wave<'_>,
        end: End,
    ) -> Result<Answers, WaveError> {
        let (mut tx, judged) = self.started(tenant, opening, &wave, Some(end)).await?;
        tx.release(judged.gone);
        judged.result.map_err(|f| f.error)
    }

    /// The same without the end: the transaction stays open for the next wave ([`Tx::send`],
    /// [`Tx::finish`]).
    ///
    /// # Errors
    /// As [`Db::write`]; after a failure the transaction is rolled back.
    pub async fn open(
        &self,
        tenant: TenantId,
        opening: Opening,
        wave: Wave<'_>,
    ) -> Result<(Tx, Answers), WaveError> {
        let (tx, judged) = self.started(tenant, opening, &wave, None).await?;
        match judged.result {
            Ok(answers) => Ok((tx, answers)),
            Err(f) => {
                if judged.gone {
                    drop(tx);
                } else {
                    // The failure path only: one more round trip keeps the connection.
                    let _ = tx.rollback().await;
                }
                Err(f.error)
            }
        }
    }

    /// What the waves of this pool sent and how they ended (rule 20).
    #[must_use]
    pub fn waves(&self) -> WaveStats {
        self.inner.write.waves.snapshot()
    }

    /// Leases a writer and runs the wave with `BEGIN` first. A pooled connection whose session
    /// turns out gone at `BEGIN`, before anything could run, is replaced and the wave sent again
    /// once.
    async fn started(
        &self,
        tenant: TenantId,
        opening: Opening,
        wave: &Wave<'_>,
        end: Option<End>,
    ) -> Result<(Tx, Judged), WaveError> {
        let lane = self.inner.write.clone();
        let statements = prepare(&wave.items, tenant, &lane, false)?;
        let begin = Begin::opening(
            opening.begin(tenant).map_err(WaveError::before)?,
            &statements,
            end,
        );
        let share = lane.gate.acquire(tenant).await.map_err(WaveError::before)?;
        let pooled = lane.take_idle();
        let reused = pooled.is_some();
        let client = match pooled {
            Some(c) => c,
            None => lane.connection().await.map_err(WaveError::before)?,
        };
        let mut tx = Tx {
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
        };
        let judged = tx.run(Some(&begin), &wave.items, &statements, end).await;
        if let Some(g) = judged.stale.filter(|_| !judged.gone) {
            // A prepared statement refused as stale aborted the transaction before anything of the
            // wave could commit: its slot is emptied and the wave sent again once, as a miss, its
            // `BEGIN` after the `ROLLBACK` in the same message (one round trip, this path only).
            if let Some(client) = tx.client.as_ref() {
                client.slots().forget(g);
            }
            tx.failed.store(false, Ordering::Release);
            tx.settle_audits(false);
            let again = begin.after_rollback();
            let judged = tx.run(Some(&again), &wave.items, &statements, end).await;
            return Ok((tx, judged));
        }
        let again = reused && matches!(&judged.result, Err(f) if f.fresh);
        if !again {
            return Ok((tx, judged));
        }
        // Nothing ran on the dead session: its place is given back first, so a full lane can open
        // the new one.
        drop(tx.client.take());
        tx.client = Some(tx.lane.connection().await.map_err(WaveError::before)?);
        tx.failed.store(false, Ordering::Release);
        tx.settle_audits(false);
        let judged = tx.run(Some(&begin), &wave.items, &statements, end).await;
        Ok((tx, judged))
    }

    /// The audit records this pool's transactions committed, by kind: `zn_audit_writes_total`
    /// (docs/decisions.md 7.7 "Metrics"). Counted where every append goes through, the wave, once
    /// its `COMMIT` succeeded, so no writer can forget it and a rolled-back record never counts.
    #[must_use]
    pub fn audit_writes(&self) -> AuditWriteStats {
        self.inner.write.waves.audit_snapshot()
    }
}

/// A statement whose text is a constant of this crate ([`Item::Fixed`]): built only here, so no
/// other crate puts SQL text into a wave (CLAUDE.md rule 7). Its `Debug` shows its kind, tenant and
/// how many parameters it binds, never their values (a request key, a stored answer).
#[derive(Clone, PartialEq)]
pub struct Fixed {
    pub(crate) tenant: TenantId,
    pub(crate) statement: Statement,
    /// Whether it answers rows (else an affected-row count).
    pub(crate) rows: bool,
    /// Its kind, for logs.
    pub(crate) what: &'static str,
    /// The kind of audit record it appends ([`crate::audit::append`]), counted once its
    /// transaction commits ([`Db::audit_writes`]).
    pub(crate) audit: Option<Kind>,
}

impl std::fmt::Debug for Fixed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fixed")
            .field("what", &self.what)
            .field("tenant", &self.tenant)
            .field("rows", &self.rows)
            .field("audit", &self.audit)
            .field("params", &self.statement.params.len())
            .finish_non_exhaustive()
    }
}

// ── an opening wave of prepared generic statements | prepared lease (#661) ──

/// A transaction's opening as its wave sends it: the `BEGIN` text with its settings, how many
/// statements that text holds, and whether the wave's items run prepared ([`super::generic`]).
struct Begin {
    sql: String,
    statements: u32,
    generic: bool,
}

impl Begin {
    /// The opening `sql` (`BEGIN` and one settings statement) of a wave rendered as `statements`
    /// that ends as `end`: generic when it leaves the transaction open (`end` none: `Db::open`)
    /// and every statement is a [`Generic`] one, and then with the transaction's plan mode in its
    /// settings. A wave that also ends its transaction (`Db::write`) always runs unnamed: its
    /// `COMMIT` is in the same message, so a stale statement could not be resent cleanly.
    fn opening(mut sql: String, statements: &[Statement], end: Option<End>) -> Self {
        let generic = end.is_none()
            && !statements.is_empty()
            && statements.iter().all(|st| Generic::of(&st.sql).is_some());
        if generic {
            sql.push_str(FORCE_GENERIC);
        }
        Self {
            sql,
            statements: 2,
            generic,
        }
    }

    /// The same opening after a `ROLLBACK` of the aborted transaction, in one message.
    fn after_rollback(&self) -> Self {
        Self {
            sql: format!("ROLLBACK; {}", self.sql),
            statements: self.statements + 1,
            generic: self.generic,
        }
    }
}

/// The generic statement whose prepared form failed the wave as stale (`26000`, `0A000`), from the
/// wave's result and its prepared statements by position (`hits`).
fn stale(result: &Result<Answers, Failed>, hits: &[Option<Generic>]) -> Option<Generic> {
    let Err(f) = result else {
        return None;
    };
    let g = (*hits.get(f.error.at?)?)?;
    f.error
        .error
        .sqlstate()
        .is_some_and(generic::stale_state)
        .then_some(g)
}

// ── Counter bumps | docs/decisions.md 7.7 "Ending sessions" ──

impl Fixed {
    /// The [`Bump`] `q` as a statement of a wave or a write's closing wave; it answers
    /// [`Answer::Count`], the rows whose counter was raised.
    ///
    /// # Errors
    /// `ZN-S302` no key, `ZN-S304` a column named twice.
    pub fn bump(q: &Bump) -> Result<Self, RenderError> {
        Ok(Self {
            tenant: q.tenant,
            statement: render::bump(q)?,
            rows: false,
            what: "bump",
            audit: None,
        })
    }
}

// ── Delete jobs refused for a dead queue job | docs/decisions.md 2.2, #833 step 5b ──

/// The delete jobs a pool's transactions refused and committed ([`Db::cascade_refusals`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CascadeStats {
    /// Refused at a phase move, a start or the sweep's revisit because their queue job was dead
    /// (or purged) before their point of no return ([`Tx::cascade_phase`], [`Tx::cascade_start`],
    /// [`Tx::cascade_revisit`]).
    pub dead: u64,
    /// Of those refused, the queue jobs made `ready` again or enqueued anew.
    pub requeued: u64,
    /// Ended jobs' dead queue jobs the sweep made `ready` again, so their clean-up resumes
    /// ([`Tx::cascade_revisit`], #934).
    pub resumed: u64,
    /// Ended jobs' dead queue jobs past `ZN_CASCADE_REVIVALS` revivals, left dead for an operator.
    pub abandoned: u64,
}

impl Tx {
    /// Keeps `[refused, requeued, resumed, abandoned]`: delete jobs refused for a dead queue job,
    /// their queue jobs made ready again, and ended jobs' dead queue jobs resumed or abandoned,
    /// until the transaction ends: counted when its `COMMIT` succeeds, forgotten when it rolls back
    /// or fails, like its audit records.
    pub(crate) fn keep_dead(&self, counts: [u64; 4]) {
        for (c, n) in self.dead.iter().zip(counts) {
            c.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Counts what [`Tx::keep_dead`] kept when `committed`, else forgets it. A refusal made inside
    /// a savepoint that was later rolled back still counts on `COMMIT`, like the audit counters:
    /// the count follows the transaction, not its savepoints.
    fn settle_refusals(&self, committed: bool) {
        for (mine, pool) in self.dead.iter().zip(&self.lane.waves.dead) {
            let n = mine.swap(0, Ordering::Relaxed);
            if committed {
                pool.fetch_add(n, Ordering::Relaxed);
            }
        }
    }
}

impl Db {
    /// The delete jobs this pool's transactions refused for a dead queue job, and the queue jobs
    /// they requeued or resumed, once committed: `zn_cascade_refused_total{reason="dead"}` and
    /// `zn_cascade_requeued_total{reason}` (docs/decisions.md 2.2). Counted where the refusal is
    /// written, so no caller can forget it, and a rolled-back one never counts.
    #[must_use]
    pub fn cascade_refusals(&self) -> CascadeStats {
        let n = |i: usize| self.inner.write.waves.dead[i].load(Ordering::Relaxed);
        CascadeStats {
            dead: n(0),
            requeued: n(1),
            resumed: n(2),
            abandoned: n(3),
        }
    }
}

#[cfg(test)]
mod tests;
