//! Effect jobs (docs/decisions.md 2.3 "Effect jobs", mail design 2.6): the three-phase runner of an
//! [`EffectHandler`], so no external effect (SMTP, a webhook, an AI call) ever holds a transaction or
//! a connection.
//!
//! - **Claim** holds one writer slot (the worker's connection guard) for one short transaction,
//!   committed before anything is performed: the caller-carrying check and the handler's claim.
//! - **Perform** holds only its effect slot ([`crate::Config::effects`], a share per tenant): no
//!   transaction, no connection. It starts no new unit after its soft deadline (a margin before the
//!   hard one) and pushes each finished unit into the [`OutcomeSink`]; at the hard deadline (the
//!   lease's end less the margin, as for every job) or at shutdown's cut it is dropped, and a panic in
//!   it is caught, so the outcomes gathered are recorded in every case.
//! - **Record** always runs, in a fresh transaction on a writer slot, even after the lease was lost:
//!   the handler writes the outcomes guarded by its claim tokens, then the job is finished guarded by
//!   its lease token ([`Finish::Done`] `done`; [`Finish::Later`] `ready` again without spending the
//!   attempt). A lost lease skips the job's row but keeps the outcomes the claim tokens still guard. A
//!   failed or panicking record is tried [`RECORD_TRIES`] times with full-jitter backoff; then
//!   `ZN-J714`, and the units run again once the lease ends while the job has attempts left:
//!   delivery is at least once, each unit with the same [`EffectKeys`] key on every run. On the
//!   job's last attempt the lease's end buries it (`ZN-J704`) and its claimed units stay with the
//!   handler, whose own claim expiry hands them to a later claim.
//!
//! Every phase that holds a writer slot pays its tenant's owed tick on it before giving it back
//! (docs/decisions.md 2.3 "Overdue rows are bounded"). A claim that gets no writer slot or connection
//! before its bound puts the job back after a short jittered wait with its attempt given back:
//! nothing of it ran.
//!
//! Logs carry codes and counts, never outcome text or a principal (audit2 F5).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zn_fair::Share;
use zn_sql::query::TenantId;
use zn_sql::queue::{self, Leased, Release};
use zn_sql::{DbError, End, Item, Opening, Tx, Wave};

use crate::error::code;
use crate::handler::{EffectHandler, Failure, Finish};
use crate::job::Job;
use crate::worker::{Outcome, Worker, caught};

/// The longest [`Finish::Later`] wait: a week. A longer one is a handler bug (`ZN-J713`): the
/// outcomes are kept and the job is buried.
pub const MAX_LATER: Duration = Duration::from_hours(7 * 24);
/// The shortest [`Finish::Later`] wait: a shorter one (zero: as soon as possible) is raised to it, so
/// a handler that waits without progress never spins on its effect slot.
pub const MIN_LATER: Duration = Duration::from_secs(1);
/// Record transactions tried per effect job before `ZN-J714`.
pub const RECORD_TRIES: u32 = 3;
/// The upper end of the first wait between record tries, doubled per try (full jitter).
const RECORD_BACKOFF: Duration = Duration::from_millis(100);
/// Digest bytes an effect key shows (128 bits: no two units of any tenant meet).
const KEY_DIGEST_BYTES: usize = 16;

/// The stable keys of an effect job's units: the same tenant, job and unit give the same key on every
/// run of the job (a re-run after a crash or a failed record), so a handler passes it to the
/// receiver's own deduplication (an idempotency header, a fixed message id) and a re-run never acts
/// twice where the receiver deduplicates.
///
/// A key leaves the process, so it shows nothing of what it was made of: it is `zn-` and 32 hex
/// digits of the host's keyed digest ([`EffectKeyer`]) of the tenant, the job and the unit, never
/// a tenant id, a job id or a count a receiver could read (docs/decisions.md 2.3 "Effect jobs").
#[derive(Clone)]
pub struct EffectKeys {
    keyer: Arc<dyn EffectKeyer>,
    tenant: TenantId,
    job: i64,
}

impl std::fmt::Debug for EffectKeys {
    /// The tenant and the job: the keyer is the host's and shows nothing.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EffectKeys")
            .field("tenant", &self.tenant.0)
            .field("job", &self.job)
            .finish_non_exhaustive()
    }
}

impl EffectKeys {
    pub(crate) fn of(job: &Job, keyer: &Arc<dyn EffectKeyer>) -> Self {
        Self {
            keyer: keyer.clone(),
            tenant: job.tenant,
            job: job.id,
        }
    }

    /// The key of the unit whose stable identity is `unit`: its own row id, or its index in the job's
    /// full unit list fixed when the job was enqueued. Never its position in this run's claim: after
    /// partial progress a later claim starts at another unit, and a position would hand that unit an
    /// earlier unit's key, which a deduplicating receiver drops.
    #[must_use]
    pub fn key(&self, unit: i64) -> String {
        use std::fmt::Write as _;
        // Fixed widths, so no two (tenant, job, unit) give one message.
        let mut message = [0_u8; 24];
        let parts = [self.tenant.0, self.job, unit];
        for (slot, part) in message.as_chunks_mut::<8>().0.iter_mut().zip(parts) {
            slot.copy_from_slice(&part.to_be_bytes());
        }
        let digest = self.keyer.digest(&message);
        let mut key = String::with_capacity(3 + 2 * KEY_DIGEST_BYTES);
        key.push_str("zn-");
        for byte in digest.iter().take(KEY_DIGEST_BYTES) {
            let _ = write!(key, "{byte:02x}");
        }
        key
    }
}

/// Where a perform puts each finished unit's outcome as soon as it has it: what is here when the
/// perform ends, is stopped or panics is recorded.
pub struct OutcomeSink<O> {
    outcomes: Mutex<Vec<O>>,
}

impl<O> std::fmt::Debug for OutcomeSink<O> {
    /// The count only: outcomes may hold anything the receiver answered.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutcomeSink")
            .field("outcomes", &self.len())
            .finish()
    }
}

impl<O> OutcomeSink<O> {
    pub(crate) fn new() -> Self {
        Self {
            outcomes: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<O>> {
        // A plain list: a panic while holding it leaves it valid.
        self.outcomes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds one finished unit's outcome.
    pub fn push(&self, outcome: O) {
        self.lock().push(outcome);
    }

    /// How many outcomes are here.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn take(&self) -> Vec<O> {
        std::mem::take(&mut *self.lock())
    }
}

/// What the worker hands an effect job's phases.
pub(crate) struct Phases<'a> {
    pub(crate) worker: &'a Worker,
    pub(crate) row: &'a Leased,
    /// The hard deadline: the lease's end less the margin.
    pub(crate) deadline: Instant,
    /// The keys of the job's units.
    pub(crate) keys: EffectKeys,
}

/// The future of [`Effect::phases`].
pub(crate) type Phased<'a> = Pin<Box<dyn Future<Output = Result<Outcome, DbError>> + Send + 'a>>;

/// An [`EffectHandler`] with its types erased, as [`crate::Handlers`] stores it.
pub(crate) trait Effect: Send + Sync + 'static {
    /// The claim (on `slot`, a writer slot, given back once the claim commits), the perform and the
    /// record of `job`.
    fn phases<'a>(&'a self, job: &'a Job, at: Phases<'a>, slot: Share<TenantId>) -> Phased<'a>;
}

impl<H: EffectHandler> Effect for H {
    fn phases<'a>(&'a self, job: &'a Job, at: Phases<'a>, slot: Share<TenantId>) -> Phased<'a> {
        Box::pin(run_phases(self, job, at, slot))
    }
}

/// Runs the effect job `row` of `tenant`, holding its effect slot (the caller's): a writer slot for
/// the claim, the checks every job gets (one principal, the kind's principal, the caller reloaded),
/// then the three phases.
pub(crate) async fn run(
    worker: &Worker,
    tenant: TenantId,
    row: &Leased,
    deadline: Instant,
    effect: &dyn Effect,
    caller: bool,
) -> Result<Outcome, DbError> {
    // The wait for a writer slot is bounded like a visit (and by the deadline): a claim that gets
    // none puts the job back with its attempt given back, since nothing of it ran.
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .min(worker.inner.config.visit);
    let Ok(slot) = worker.inner.slots.acquire(&tenant, 1, wait).await else {
        return put_back(worker, tenant, row, None).await;
    };
    let never = |why: String| Failure::Never(why);
    let Some(job) = Job::of(tenant, row, deadline) else {
        let why = format!("{}: the job names both a user and a role", code::NO_HANDLER);
        return release_held(worker, tenant, row, &never(why), slot).await;
    };
    if let Err(why) = worker.inner.handlers.fits(&job.kind, &job.run_as) {
        let why = format!("{}: {why}", code::PRINCIPAL);
        return release_held(worker, tenant, row, &never(why), slot).await;
    }
    let job = match worker.reload(job, caller).await {
        Ok(job) => job,
        Err(failure) => return release_held(worker, tenant, row, &failure, slot).await,
    };
    // Worker::new refuses effect kinds without a key source (Handlers::check), so this never fires.
    let Some(keyer) = worker.inner.handlers.effect_keys() else {
        let why = format!(
            "{}: effect kinds need the host's key source (Handlers::with_effect_keys)",
            code::EFFECT_MISUSE
        );
        return release_held(worker, tenant, row, &never(why), slot).await;
    };
    let at = Phases {
        worker,
        row,
        deadline,
        keys: EffectKeys::of(&job, keyer),
    };
    effect.phases(&job, at, slot).await
}

fn timed_out(worker: &Worker) -> Failure {
    Failure::Retry(format!(
        "{}: the effect job's claim did not finish before the end of its lease of {:.1} s",
        code::TIMED_OUT,
        worker.inner.config.lease.as_secs_f64()
    ))
}

/// Releases `row` on the writer slot the phase holds, then pays its tenant's owed tick on that slot
/// before giving it back (docs/decisions.md 2.3 "Overdue rows are bounded").
async fn release_held(
    worker: &Worker,
    tenant: TenantId,
    row: &Leased,
    failure: &Failure,
    slot: Share<TenantId>,
) -> Result<Outcome, DbError> {
    let released = worker.release(tenant, row, failure).await;
    worker.settle_tick(tenant).await;
    drop(slot);
    released
}

/// The claim never ran: no writer slot came free within its bound, or no connection before the
/// deadline. The job is `ready` again after a short jittered wait ([`MIN_LATER`] plus up to as much
/// again, so jobs put back together do not come back together) and the attempt its lease took is
/// given back. Without `slot` (none came free within the visit bound already) it goes to the pool's
/// own lane at once, logged (`ZN-J709`), rather than wait a second bound.
async fn put_back(
    worker: &Worker,
    tenant: TenantId,
    row: &Leased,
    slot: Option<Share<TenantId>>,
) -> Result<Outcome, DbError> {
    if slot.is_none() {
        worker.failed(crate::metrics::Failure::VisitTimedOut);
        tracing::warn!(
            code = code::VISIT_TIMED_OUT,
            tenant = tenant.0,
            job = row.id,
            "no writer slot came free within the visit bound; putting the effect job back without one"
        );
    }
    let wait = MIN_LATER + zn_sql::db::jitter(MIN_LATER);
    let put = worker
        .release_write(tenant, row, &Release::Later { delay: wait })
        .await;
    tracing::warn!(
        code = code::TIMED_OUT,
        job = row.id,
        "an effect job could not claim in time; ready again shortly, its attempt not counted"
    );
    if slot.is_some() {
        worker.settle_tick(tenant).await;
    }
    drop(slot);
    Ok(if put? {
        Outcome::Later
    } else {
        Outcome::LeaseLost
    })
}

/// How a perform ended.
enum Stop {
    Finished,
    Panicked,
    Deadline,
    Cut,
}

async fn run_phases<H: EffectHandler>(
    handler: &H,
    job: &Job,
    at: Phases<'_>,
    slot: Share<TenantId>,
) -> Result<Outcome, DbError> {
    let worker = at.worker;
    let config = worker.inner.config;
    let tenant = job.tenant;
    let until = tokio::time::Instant::from_std(at.deadline);
    // Claim: one short transaction on the writer slot, committed before the perform.
    let left = at.deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return put_back(worker, tenant, at.row, Some(slot)).await;
    }
    let opening = Opening {
        statement: Some(left + config.margin() / 2),
        lock: None,
        ..Opening::default()
    };
    let Ok(begun) =
        tokio::time::timeout_at(until, worker.inner.db.begin_with(tenant, opening)).await
    else {
        // No connection before the deadline: the claim never started.
        return put_back(worker, tenant, at.row, Some(slot)).await;
    };
    let tx = begun?;
    let claim = match tokio::time::timeout_at(until, handler.claim(job, &tx)).await {
        Ok(Ok(claim)) => {
            tx.commit().await?;
            claim
        }
        Ok(Err(failure)) => {
            drop(tx.rollback().await);
            return release_held(worker, tenant, at.row, &failure, slot).await;
        }
        Err(_) => {
            // The handler's own claim ran to the deadline: counted, like any job that does.
            drop(tx);
            return release_held(worker, tenant, at.row, &timed_out(worker), slot).await;
        }
    };
    // The claim's writer slot pays the owed tick before it goes back.
    worker.settle_tick(tenant).await;
    drop(slot);
    // Perform: no transaction, no connection; outcomes into the sink as they finish.
    let sink = OutcomeSink::new();
    let soft = at
        .deadline
        .checked_sub(config.margin())
        .unwrap_or(at.deadline)
        .max(Instant::now());
    let stop = {
        let perform = handler.perform(job, &claim, at.keys.clone(), soft, &sink);
        let perform = std::pin::pin!(perform);
        let mut cut = worker.inner.cut.subscribe();
        let cut = async move {
            // The sender lives as long as the worker; a closed channel never cuts.
            if cut.wait_for(|c| *c).await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            ended = tokio::time::timeout_at(until, caught(perform)) => match ended {
                Ok(Some(())) => Stop::Finished,
                Ok(None) => Stop::Panicked,
                Err(_) => Stop::Deadline,
            },
            () = cut => Stop::Cut,
        }
    };
    let outcomes = sink.take();
    match stop {
        Stop::Finished => {}
        Stop::Panicked => {
            tracing::error!(
                code = code::PANICKED,
                job = job.id,
                outcomes = outcomes.len(),
                "an effect perform panicked; recording what finished"
            );
        }
        Stop::Deadline => {
            tracing::warn!(
                code = code::TIMED_OUT,
                job = job.id,
                outcomes = outcomes.len(),
                "an effect perform reached its deadline; recording what finished"
            );
        }
        Stop::Cut => {
            tracing::warn!(
                code = code::RELEASE_AT_SHUTDOWN,
                job = job.id,
                outcomes = outcomes.len(),
                "an effect perform was cut at shutdown; recording what finished"
            );
        }
    }
    record(handler, job, &claim, &outcomes, &at).await
}

/// Why one record try failed.
enum Tried {
    /// Worth another try (the database, a writer slot, the bound, the handler's `Retry`, `Later` or
    /// panic):
    /// its code.
    Again(&'static str),
    /// The handler says it can never record.
    Never(Failure),
}

/// The record phase: up to [`RECORD_TRIES`] fresh transactions, each on a writer slot, the wait for
/// that slot included in the try's visit bound; then `ZN-J714` and the job is left to its lease.
async fn record<H: EffectHandler>(
    handler: &H,
    job: &Job,
    claim: &H::Claim,
    outcomes: &[H::Outcome],
    at: &Phases<'_>,
) -> Result<Outcome, DbError> {
    let worker = at.worker;
    let mut last = code::RECORD_FAILED;
    for tried in 0..RECORD_TRIES {
        if tried > 0 {
            let window = RECORD_BACKOFF.saturating_mul(2u32.saturating_pow(tried - 1));
            tokio::time::sleep(zn_sql::db::jitter(window)).await;
        }
        match record_once(handler, job, claim, outcomes, at).await {
            Ok(outcome) => return Ok(outcome),
            Err(Tried::Never(failure)) => {
                return worker.release_unslotted(job.tenant, at.row, &failure).await;
            }
            Err(Tried::Again(code)) => last = code,
        }
    }
    worker.failed(crate::metrics::Failure::Record);
    tracing::warn!(
        code = code::RECORD_FAILED,
        cause = last,
        job = job.id,
        outcomes = outcomes.len(),
        "an effect job's outcomes could not be recorded; its units run again once its lease ends"
    );
    Ok(Outcome::Abandoned)
}

async fn record_once<H: EffectHandler>(
    handler: &H,
    job: &Job,
    claim: &H::Claim,
    outcomes: &[H::Outcome],
    at: &Phases<'_>,
) -> Result<Outcome, Tried> {
    let worker = at.worker;
    let config = worker.inner.config;
    let tenant = job.tenant;
    let opening = Opening {
        statement: Some(config.visit),
        lock: None,
        ..Opening::default()
    };
    // The whole try, its wait for a writer slot included, is bounded by the visit bound.
    let once = async {
        let Ok(slot) = worker.inner.slots.acquire(&tenant, 1, config.visit).await else {
            return Err(Tried::Again(code::VISIT_TIMED_OUT));
        };
        let tx = worker
            .inner
            .db
            .begin_with(tenant, opening)
            .await
            .map_err(|e| Tried::Again(e.code()))?;
        let recorded = {
            let recording = std::pin::pin!(handler.record(job, claim, outcomes, &tx));
            caught(recording).await
        };
        match recorded {
            Some(Ok(finish)) => {
                let outcome = finish_job(tx, at.row, finish)
                    .await
                    .map_err(|e| Tried::Again(e.code()))?;
                Ok((outcome, slot))
            }
            // A wait asked as a failure after the perform counts as a retry (#703, review): the
            // units were performed, so a wait that gave the attempt back could repeat the effect
            // without bound. `Finish::Later` keeps the outcomes and waits.
            Some(Err(Failure::Retry(_) | Failure::Later(_))) => {
                drop(tx.rollback().await);
                Err(Tried::Again(code::FAILED))
            }
            Some(Err(never @ Failure::Never(_))) => {
                drop(tx.rollback().await);
                Err(Tried::Never(never))
            }
            None => {
                // Caught like a perform's panic; closing the connection drops the transaction.
                tracing::error!(
                    code = code::PANICKED,
                    job = job.id,
                    "an effect record panicked; trying again"
                );
                drop(tx);
                Err(Tried::Again(code::PANICKED))
            }
        }
    };
    match tokio::time::timeout(config.visit, once).await {
        Ok(Ok((outcome, slot))) => {
            // The record's writer slot pays the owed tick before it goes back.
            worker.settle_tick(tenant).await;
            drop(slot);
            Ok(outcome)
        }
        Ok(Err(tried)) => Err(tried),
        Err(_) => Err(Tried::Again(code::TIMED_OUT)),
    }
}

/// Finishes the job in the record transaction, guarded by its lease token, and commits it, both in
/// one round trip (MR-5): `done`, `ready` again later without the attempt (a wait below
/// [`MIN_LATER`] raised to it), or buried for a wait beyond [`MAX_LATER`]. A lease no longer the
/// job's skips its row and the transaction still commits: the outcomes stay (their own claim tokens
/// guard them).
async fn finish_job(tx: Tx, row: &Leased, finish: Finish) -> Result<Outcome, DbError> {
    let why;
    let (how, outcome) = match finish {
        Finish::Done => (Release::Complete, Outcome::Done),
        Finish::Later(wait) => match later_delay(wait) {
            Ok(delay) => (Release::Later { delay }, Outcome::Later),
            Err(too_long) => {
                why = too_long;
                tracing::warn!(
                    code = code::EFFECT_MISUSE,
                    job = row.id,
                    "an effect handler asked for too long a wait; the job is buried"
                );
                (Release::Bury { error: &why }, Outcome::Buried)
            }
        },
    };
    let mut wave = Wave::new();
    let at = wave.push(Item::Fixed(queue::release_item(
        tx.tenant(),
        row.id,
        &row.token,
        &how,
    )));
    let answers = tx.finish(wave, End::Commit).await.map_err(|e| e.error)?;
    if queue::released(answers.get(at))? {
        Ok(outcome)
    } else {
        tracing::warn!(
            code = code::LEASE_LOST,
            job = row.id,
            "the lease ran out first; the outcomes were recorded under their claim tokens"
        );
        Ok(Outcome::LeaseLost)
    }
}

// ── the keyed digest of effect keys (docs/decisions.md 2.3 "Effect jobs") ──

/// The host's keyed digest for [`EffectKeys`]: the same message gives the same digest for as long
/// as the host's key is unchanged, and nobody without that key can tell what a digest stands for.
/// The server hands HMAC-SHA256 under a key derived from the master key
/// (`zn_secret::MasterKey::keyed`); any `Fn(&[u8]) -> [u8; 32]` is one.
pub trait EffectKeyer: Send + Sync + 'static {
    fn digest(&self, message: &[u8]) -> [u8; 32];
}

impl<F: Fn(&[u8]) -> [u8; 32] + Send + Sync + 'static> EffectKeyer for F {
    fn digest(&self, message: &[u8]) -> [u8; 32] {
        self(message)
    }
}

/// The delay of a handler's wait (an effect handler's [`Finish::Later`], any handler's
/// [`Failure::Later`]): at least [`MIN_LATER`] (a shorter one, zero included, is raised to it); a
/// wait above [`MAX_LATER`] is a handler bug, refused with the buried job's last error (`ZN-J713`).
pub(crate) fn later_delay(wait: Duration) -> Result<Duration, String> {
    if wait > MAX_LATER {
        return Err(format!(
            "{}: the handler asked to wait {} s, above the most of {} s",
            code::EFFECT_MISUSE,
            wait.as_secs(),
            MAX_LATER.as_secs()
        ));
    }
    Ok(wait.max(MIN_LATER))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn keys_are_stable_per_tenant_job_and_unit() {
        let leased = Leased {
            id: 7,
            kind: "k".into(),
            payload: json!({}),
            run_as_user: None,
            run_as_role: Some("r".into()),
            attempts: 1,
            max_attempts: 5,
            token: "t".into(),
            waited: std::time::Duration::ZERO,
            age: std::time::Duration::ZERO,
        };
        let Some(job) = Job::of(TenantId(3), &leased, Instant::now()) else {
            panic!("one principal");
        };
        let keyer = keyer();
        let keys = EffectKeys::of(&job, &keyer);
        assert_eq!(keys.key(1), keys.key(1));
        assert_eq!(
            keys.key(1).len(),
            35,
            "zn- and 32 hex digits: {}",
            keys.key(1)
        );
        assert!(
            keys.key(1)
                .strip_prefix("zn-")
                .is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit())),
            "{}",
            keys.key(1)
        );
        assert_ne!(keys.key(1), keys.key(2), "each unit its own key");
        assert_eq!(format!("{keys:?}"), "EffectKeys { tenant: 3, job: 7, .. }");
        // Another attempt of the same job: the same keys.
        let again = Job::of(
            TenantId(3),
            &Leased {
                attempts: 4,
                token: "other".into(),
                ..leased.clone()
            },
            Instant::now(),
        );
        let again = again.map(|j| EffectKeys::of(&j, &keyer).key(41));
        assert_eq!(again, Some(keys.key(41)));
        let other = Job::of(TenantId(4), &leased, Instant::now())
            .map(|j| EffectKeys::of(&j, &keyer).key(1));
        assert!(other.is_some_and(|k| k != keys.key(1)), "per tenant");
        let later = Job::of(TenantId(3), &Leased { id: 8, ..leased }, Instant::now())
            .map(|j| EffectKeys::of(&j, &keyer).key(1));
        assert!(later.is_some_and(|k| k != keys.key(1)), "per job");
        // The keyer sees fixed-width parts, so (tenant, job, unit) never runs into another triple.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let saw = seen.clone();
        let recording: Arc<dyn EffectKeyer> = Arc::new(move |m: &[u8]| {
            saw.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(m.to_vec());
            [0; 32]
        });
        assert_eq!(
            EffectKeys::of(&job, &recording).key(-1),
            format!("zn-{}", "0".repeat(32))
        );
        let message = seen.lock().unwrap_or_else(PoisonError::into_inner).concat();
        let mut want = 3_i64.to_be_bytes().to_vec();
        want.extend(7_i64.to_be_bytes());
        want.extend((-1_i64).to_be_bytes());
        assert_eq!(message, want);
    }

    /// A keyed digest for the tests: the standard library's `SipHash` under fixed keys, widened.
    fn keyer() -> Arc<dyn EffectKeyer> {
        Arc::new(|m: &[u8]| {
            use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
            let mut out = [0_u8; 32];
            for (i, chunk) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let h = BuildHasherDefault::<DefaultHasher>::default().hash_one((i, m));
                chunk.copy_from_slice(&h.to_be_bytes());
            }
            out
        })
    }

    #[test]
    fn a_sink_keeps_what_was_pushed_and_shows_only_its_count() {
        let sink = OutcomeSink::new();
        assert!(sink.is_empty());
        sink.push("canary-outcome-text");
        sink.push("second");
        assert_eq!(sink.len(), 2);
        let shown = format!("{sink:?}");
        assert_eq!(shown, "OutcomeSink { outcomes: 2 }");
        assert!(!shown.contains("canary"));
        assert_eq!(sink.take(), ["canary-outcome-text", "second"]);
        assert!(sink.is_empty());
    }

    #[test]
    fn waits_are_a_second_to_a_week() {
        assert_eq!(MIN_LATER.as_secs(), 1);
        assert_eq!(MAX_LATER.as_secs(), 604_800);
        assert_eq!(RECORD_TRIES, 3);
    }

    #[test]
    fn a_wait_is_raised_to_a_second_and_refused_past_a_week() {
        assert_eq!(later_delay(Duration::ZERO), Ok(MIN_LATER));
        assert_eq!(later_delay(Duration::from_millis(999)), Ok(MIN_LATER));
        assert_eq!(
            later_delay(Duration::from_secs(60)),
            Ok(Duration::from_secs(60))
        );
        assert_eq!(later_delay(MAX_LATER), Ok(MAX_LATER));
        assert_eq!(
            later_delay(MAX_LATER + Duration::from_secs(1)),
            Err("ZN-J713: the handler asked to wait 604801 s, above the most of 604800 s".into())
        );
    }
}
