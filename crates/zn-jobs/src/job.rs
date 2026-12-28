//! Jobs: who they run as, what is enqueued, and what a handler receives (docs/decisions.md 2.3).

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::Value as Json;
use zn_sql::Tx;
use zn_sql::query::TenantId;
use zn_sql::queue::{self, Enqueue, Leased};

use crate::error::JobsError;
use crate::handler::Acting;

/// Leases a job gets unless it says otherwise.
pub const MAX_ATTEMPTS: u32 = 5;

/// The largest payload a job may carry by default (`ZN_JOBS_PAYLOAD_BYTES`), as compact JSON.
pub const PAYLOAD_BYTES: usize = 65_536;
/// The smallest and largest values of `ZN_JOBS_PAYLOAD_BYTES`.
pub const MIN_PAYLOAD_BYTES: usize = 1_024;
pub const MAX_PAYLOAD_BYTES: usize = 1_048_576;
/// The longest idempotency key, in characters: the column's own check (`zn_job`).
pub const MAX_KEY_CHARS: usize = 256;

/// The payload limit of this process: one value for every path that enqueues.
static PAYLOAD_LIMIT: OnceLock<usize> = OnceLock::new();

/// Sets this process's payload limit; a start calls it before anything enqueues. Setting the limit
/// already in force is a no-op.
///
/// # Errors
/// `ZN-J721` outside [`MIN_PAYLOAD_BYTES`] to [`MAX_PAYLOAD_BYTES`]; `ZN-J731` when another limit
/// is already in force (set earlier, or the default an enqueue already used).
pub fn set_payload_limit(bytes: usize) -> Result<(), JobsError> {
    settle(&PAYLOAD_LIMIT, payload_limit(bytes)?)
}

/// `bytes` when it is in the setting's range.
fn payload_limit(bytes: usize) -> Result<usize, JobsError> {
    if (MIN_PAYLOAD_BYTES..=MAX_PAYLOAD_BYTES).contains(&bytes) {
        return Ok(bytes);
    }
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    Err(JobsError::Poll {
        setting: "ZN_JOBS_PAYLOAD_BYTES",
        value: wide(bytes),
        min: wide(MIN_PAYLOAD_BYTES),
        max: wide(MAX_PAYLOAD_BYTES),
    })
}

/// Fixes `cell` at `bytes`, or says which other value it holds.
fn settle(cell: &OnceLock<usize>, bytes: usize) -> Result<(), JobsError> {
    let set = *cell.get_or_init(|| bytes);
    if set == bytes {
        Ok(())
    } else {
        Err(JobsError::PayloadLimit { set, asked: bytes })
    }
}

/// The limit of this enqueue; the first one fixes the default when no start set another.
fn limit_in_force() -> usize {
    *PAYLOAD_LIMIT.get_or_init(|| PAYLOAD_BYTES)
}

/// Counts the bytes written to it: a payload's size without a second copy of it.
struct Count(usize);

impl std::io::Write for Count {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `job`'s payload is at most `max` bytes as compact JSON and its key at most [`MAX_KEY_CHARS`].
fn sized(job: &NewJob, max: usize) -> Result<(), JobsError> {
    let mut count = Count(0);
    // A JSON value always serialises and the counter never fails; a failure would count as over.
    let bytes = serde_json::to_writer(&mut count, &job.payload).map_or(usize::MAX, |()| count.0);
    if bytes > max {
        return Err(JobsError::Payload { bytes, max });
    }
    let chars = job
        .idempotency_key
        .as_ref()
        .map_or(0, |k| k.chars().count());
    if chars > MAX_KEY_CHARS {
        return Err(JobsError::Key {
            chars,
            max: MAX_KEY_CHARS,
        });
    }
    Ok(())
}

/// The principal a job runs as. There is no other: no job runs with more access than its principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunAs {
    /// Framework work on framework tables only (`zn.*` kinds); runs no module logic.
    Framework,
    /// The user who enqueued it, loaded again when it runs.
    User(i64),
    /// A schedule's declared role (`sales:manager`), with no user.
    Role(String),
}

/// A job to enqueue.
#[derive(Clone, PartialEq)]
pub struct NewJob {
    /// The handler that runs it.
    pub kind: String,
    pub payload: Json,
    pub run_as: RunAs,
    /// Enqueueing a key the tenant already holds adds nothing.
    pub idempotency_key: Option<String>,
    /// How long from now until it may run.
    pub delay: Duration,
    /// Leases at most this many times.
    pub max_attempts: u32,
}

impl NewJob {
    /// A job of `kind` with `payload`, run as `run_as`: due now, [`MAX_ATTEMPTS`] attempts, no key.
    #[must_use]
    pub fn new(kind: impl Into<String>, payload: Json, run_as: RunAs) -> Self {
        Self {
            kind: kind.into(),
            payload,
            run_as,
            idempotency_key: None,
            delay: Duration::ZERO,
            max_attempts: MAX_ATTEMPTS,
        }
    }

    /// The same job with an idempotency key.
    #[must_use]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

/// A leased job, as its handler sees it.
#[derive(Clone, PartialEq)]
pub struct Job {
    pub id: i64,
    pub tenant: TenantId,
    pub kind: String,
    pub payload: Json,
    pub run_as: RunAs,
    /// This lease's attempt, from 1.
    pub attempt: i64,
    pub max_attempts: i64,
    /// A caller-carrying job's principal, loaded again before its handler runs ([`Job::caller`]).
    acting: Option<Acting>,
    /// When this attempt ends ([`Job::deadline`]).
    deadline: Instant,
    /// How long ago the job was enqueued, at its lease ([`Job::age`]).
    age: Duration,
}

/// Never prints the payload (it may carry user data or secrets), rules 11 and 19.
impl std::fmt::Debug for NewJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewJob")
            .field("kind", &self.kind)
            .field("run_as", &self.run_as)
            .field("idempotency_key", &self.idempotency_key)
            .field("delay", &self.delay)
            .field("max_attempts", &self.max_attempts)
            .finish_non_exhaustive()
    }
}

/// Never prints the payload (it may carry user data or secrets), rules 11 and 19.
impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("id", &self.id)
            .field("tenant", &self.tenant)
            .field("kind", &self.kind)
            .field("run_as", &self.run_as)
            .field("attempt", &self.attempt)
            .field("max_attempts", &self.max_attempts)
            .field("acting", &self.acting)
            .field("deadline", &self.deadline)
            .field("age", &self.age)
            .finish_non_exhaustive()
    }
}

/// The prefix of the framework's own kinds (`zn.sweep`): run as the framework, never by module code.
pub const FRAMEWORK_KINDS: &str = "zn.";

/// Why `kind` may not run as `run_as`, if it may not: framework kinds run as the framework, and the
/// framework runs nothing else; a module kind runs as a role. A job runs as a user only when its kind
/// carries its caller ([`crate::Handlers::with_caller`]), so the user is loaded again when it runs
/// (docs/decisions.md 2.3); this rule knows no registration, so it refuses every user job, and the
/// worker lets one run only for a caller-carrying kind ([`refused`]). Rules 9 and 10: no job runs
/// with more access than its principal.
#[must_use]
pub fn mismatch(kind: &str, run_as: &RunAs) -> Option<String> {
    let framework_kind = kind.starts_with(FRAMEWORK_KINDS);
    match (framework_kind, run_as) {
        (true, RunAs::Framework) | (false, RunAs::Role(_)) => None,
        (true, _) => Some(format!(
            "kind {kind:?} is framework work and runs as the framework only"
        )),
        (false, RunAs::Framework) => Some(format!(
            "kind {kind:?} runs as a role; only {FRAMEWORK_KINDS}* kinds run as the framework"
        )),
        (false, RunAs::User(_)) => Some(format!(
            "kind {kind:?} runs as a role; a job runs as a user only when its kind carries its \
             caller, so the user is loaded again when it runs"
        )),
    }
}

impl Job {
    /// The job of a leased row; `None` when the row names both a user and a role.
    pub(crate) fn of(tenant: TenantId, row: &Leased, deadline: Instant) -> Option<Self> {
        let run_as = match (row.run_as_user, &row.run_as_role) {
            (None, None) => RunAs::Framework,
            (Some(user), None) => RunAs::User(user),
            (None, Some(role)) => RunAs::Role(role.clone()),
            (Some(_), Some(_)) => return None,
        };
        Some(Self {
            id: row.id,
            tenant,
            kind: row.kind.clone(),
            payload: row.payload.clone(),
            run_as,
            attempt: row.attempts,
            max_attempts: row.max_attempts,
            acting: None,
            deadline,
            age: row.age,
        })
    }

    /// When this attempt ends (the lease less its margin): the worker stops the handler then. A
    /// handler that runs module logic runs it within this.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// How long ago the job was enqueued, at its lease, by the database clock: a handler that keeps
    /// waiting ([`crate::Failure::Later`]) holds its own deadline against it (#833).
    #[must_use]
    pub fn age(&self) -> Duration {
        self.age
    }
}

/// Adds `job` to the queue of `tx`'s tenant, committed with `tx`; its id, or `None` when its
/// idempotency key is already taken. Never a job run as a user: only a caller-carrying kind runs as
/// one, and the host enqueues those ([`enqueue_caller`]).
///
/// # Errors
/// `ZN-J716` for a framework kind run as a user (caller-carrying kinds are enqueued by the host,
/// [`enqueue_caller`]); `ZN-J707` when the kind and the principal do not match ([`mismatch`]: a
/// module kind run as a user included);
/// `ZN-J712` for a payload over the limit, `ZN-J730` for a key over [`MAX_KEY_CHARS`]; `ZN-J701`.
pub async fn enqueue(tx: &Tx, job: &NewJob) -> Result<Option<i64>, JobsError> {
    Ok(queue::enqueue(tx, &queue_row(job)?).await?)
}

/// The queue row of `job`.
///
/// # Errors
/// `ZN-J716` for a framework kind run as a user; `ZN-J707` when the kind and the principal do not
/// match ([`mismatch`]).
fn queue_row(job: &NewJob) -> Result<Enqueue, JobsError> {
    if job.kind.starts_with(FRAMEWORK_KINDS) && matches!(job.run_as, RunAs::User(_)) {
        return Err(JobsError::HostOnly(job.kind.clone()));
    }
    if let Some(why) = mismatch(&job.kind, &job.run_as) {
        return Err(JobsError::Principal(why));
    }
    sized(job, limit_in_force())?;
    Ok(row_of(job))
}

/// The queue row of a job already checked.
fn row_of(job: &NewJob) -> Enqueue {
    let (user, role) = match &job.run_as {
        RunAs::Framework => (None, None),
        RunAs::User(u) => (Some(*u), None),
        RunAs::Role(r) => (None, Some(r.clone())),
    };
    Enqueue {
        kind: job.kind.clone(),
        payload: job.payload.clone(),
        run_as_user: user,
        run_as_role: role,
        max_attempts: job.max_attempts,
        delay_secs: u32::try_from(job.delay.as_secs()).unwrap_or(u32::MAX),
        idempotency_key: job.idempotency_key.clone(),
    }
}

/// Every job of `jobs` checked as [`enqueue`] checks one and made a queue row (the tick's firings,
/// sent in one statement, [`queue::firings_item`]); nothing when one of them is refused.
///
/// # Errors
/// `ZN-J707` for any job whose kind and principal do not match; `ZN-J712`, `ZN-J730` for one over a
/// size limit.
pub(crate) fn queue_rows(jobs: &[NewJob]) -> Result<Vec<Enqueue>, JobsError> {
    jobs.iter().map(queue_row).collect()
}

// ── Caller-carrying framework kinds (mail M0-C1) ──

impl Job {
    /// The principal of a caller-carrying job as the host's [`crate::Callers`] loaded it before the
    /// handler ran, when it is a `T`; `None` for every other job.
    #[must_use]
    pub fn caller<T: std::any::Any>(&self) -> Option<&T> {
        self.acting.as_ref().and_then(Acting::get)
    }

    /// The same job carrying `acting`.
    pub(crate) fn acting(mut self, acting: Acting) -> Self {
        self.acting = Some(acting);
        self
    }
}

/// Why `kind` may not run as `run_as` when `caller` says whether the worker registered it as
/// caller-carrying: such a kind runs as a user and nothing else; every other kind as [`mismatch`]
/// says, so a user job of a kind that does not load its user again never runs (`ZN-J707`).
pub(crate) fn refused(kind: &str, run_as: &RunAs, caller: bool) -> Option<String> {
    match (caller, run_as) {
        (true, RunAs::User(_)) => None,
        (true, other) => Some(format!(
            "kind {kind:?} carries its caller and runs as a user only, not {other:?}"
        )),
        (false, _) => mismatch(kind, run_as),
    }
}

/// Adds the caller-carrying framework job `job` (a `zn.*` kind run as the user who caused it) to the
/// queue of `tx`'s tenant, committed with `tx`. **The host only:** the serving process calls it for
/// work it starts on a user's behalf (a mail send); module code reaches no path to it, and the module
/// path ([`enqueue`]) refuses such a job with `ZN-J716`. The user is loaded again when it runs.
///
/// # Errors
/// `ZN-J707` unless the kind is a framework kind and the job runs as a user; `ZN-J712`, `ZN-J730`
/// for a job over a size limit; `ZN-J701`.
pub async fn enqueue_caller(tx: &Tx, job: &NewJob) -> Result<Option<i64>, JobsError> {
    if !job.kind.starts_with(FRAMEWORK_KINDS) || !matches!(job.run_as, RunAs::User(_)) {
        return Err(JobsError::Principal(format!(
            "a caller-carrying job is a {FRAMEWORK_KINDS}* kind run as a user, not {:?} as {:?}",
            job.kind, job.run_as
        )));
    }
    sized(job, limit_in_force())?;
    Ok(queue::enqueue(tx, &row_of(job)).await?)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn leased(user: Option<i64>, role: Option<&str>) -> Leased {
        Leased {
            id: 7,
            kind: "k".into(),
            payload: json!({"a": 1}),
            run_as_user: user,
            run_as_role: role.map(str::to_owned),
            attempts: 2,
            max_attempts: 5,
            token: "t".into(),
            waited: std::time::Duration::ZERO,
            age: std::time::Duration::from_secs(90),
        }
    }

    #[test]
    fn a_leased_row_names_one_principal_at_most() {
        let t = TenantId(3);
        let run_as = |u, r| Job::of(t, &leased(u, r), Instant::now()).map(|j| j.run_as);
        assert_eq!(run_as(None, None), Some(RunAs::Framework));
        assert_eq!(run_as(Some(4), None), Some(RunAs::User(4)));
        assert_eq!(
            run_as(None, Some("sales:manager")),
            Some(RunAs::Role("sales:manager".into()))
        );
        assert_eq!(run_as(Some(4), Some("sales:manager")), None);
        let job = Job::of(t, &leased(None, None), Instant::now());
        assert_eq!(
            job.map(|j| (j.id, j.tenant, j.attempt, j.max_attempts, j.age())),
            Some((7, t, 2, 5, Duration::from_secs(90)))
        );
    }

    #[test]
    fn a_new_job_is_due_now_with_the_default_attempts() {
        let job = NewJob::new("k", json!({}), RunAs::Framework).key("once");
        assert_eq!(
            (job.delay, job.max_attempts, job.idempotency_key.as_deref()),
            (Duration::ZERO, MAX_ATTEMPTS, Some("once"))
        );
    }

    #[test]
    fn framework_kinds_run_as_the_framework_and_nothing_else_does() {
        assert_eq!(mismatch("zn.sweep", &RunAs::Framework), None);
        assert_eq!(
            mismatch("sales:expire", &RunAs::Role("sales:manager".into())),
            None
        );
        for (kind, run_as) in [
            ("sales:expire", RunAs::User(3)),
            ("zn.sweep", RunAs::User(3)),
            ("zn.sweep", RunAs::Role("sales:manager".into())),
            ("sales:expire", RunAs::Framework),
        ] {
            assert!(mismatch(kind, &run_as).is_some(), "{kind} {run_as:?}");
        }
    }

    #[test]
    fn caller_carrying_kinds_run_as_a_user_and_only_the_host_enqueues_them() {
        let user = RunAs::User(3);
        assert_eq!(refused("zn.mail.send", &user, true), None);
        for other in [RunAs::Framework, RunAs::Role("sales:manager".into())] {
            assert!(refused("zn.mail.send", &other, true).is_some(), "{other:?}");
        }
        // Not registered as caller-carrying: the plain rule.
        assert!(refused("zn.mail.send", &user, false).is_some());
        assert_eq!(refused("zn.sweep", &RunAs::Framework, false), None);
        let job = NewJob::new("zn.mail.send", json!({}), user.clone());
        assert_eq!(
            queue_row(&job).map_err(|e| e.code()),
            Err("ZN-J716"),
            "the module path refuses it"
        );
        let role = NewJob::new("zn.mail.send", json!({}), RunAs::Role("r".into()));
        assert_eq!(queue_row(&role).map_err(|e| e.code()), Err("ZN-J707"));
        let row = row_of(&job.clone().key("k"));
        assert_eq!(
            (row.run_as_user, row.run_as_role, row.idempotency_key),
            (Some(3), None, Some("k".to_owned()))
        );
        let t = TenantId(3);
        let plain = Job::of(t, &leased(Some(4), None), Instant::now());
        assert_eq!(plain.as_ref().and_then(|j| j.caller::<i64>()), None);
        let carried = plain.map(|j| j.acting(Acting::new(9_i64)));
        assert_eq!(carried.as_ref().and_then(|j| j.caller::<i64>()), Some(&9));
        assert_eq!(carried.as_ref().and_then(|j| j.caller::<u8>()), None);
    }

    #[test]
    fn debug_output_never_holds_a_payload() {
        let canary = "canary-payload-text";
        let mut row = leased(Some(4), None);
        row.payload = json!({ "note": canary });
        let job = Job::of(TenantId(3), &row, Instant::now()).expect("a job");
        let new = NewJob {
            kind: "work".into(),
            payload: json!({ "note": canary }),
            run_as: RunAs::User(4),
            idempotency_key: Some("once".into()),
            delay: Duration::from_secs(1),
            max_attempts: 3,
        };
        for text in [
            format!("{job:?}"),
            format!("{job:#?}"),
            format!("{new:?}"),
            format!("{new:#?}"),
        ] {
            assert!(!text.contains(canary), "{text}");
        }
        assert!(format!("{job:?}").contains("kind: \"k\""));
        assert!(format!("{new:?}").contains("once"));
    }

    #[test]
    fn a_job_keeps_the_deadline_it_was_leased_with() {
        let at = Instant::now();
        let job = Job::of(TenantId(3), &leased(None, None), at);
        assert_eq!(job.map(|j| j.deadline()), Some(at));
    }

    #[test]
    fn payloads_and_keys_are_bounded_at_their_limits() {
        // A JSON string of n characters is n + 2 bytes.
        let job = |n: usize| NewJob::new("k", json!("x".repeat(n)), RunAs::Framework);
        assert_eq!(sized(&job(8), 10), Ok(()));
        assert_eq!(
            sized(&job(9), 10),
            Err(JobsError::Payload { bytes: 11, max: 10 })
        );
        // Characters, not bytes, as the column's check counts them.
        let key = |n: usize| job(0).key("é".repeat(n));
        assert_eq!(sized(&key(MAX_KEY_CHARS), 10), Ok(()));
        assert_eq!(
            sized(&key(MAX_KEY_CHARS + 1), 10),
            Err(JobsError::Key {
                chars: 257,
                max: 256
            })
        );
        let refused = sized(&job(9), 10).map_err(|e| (e.code(), e.to_string()));
        assert!(
            matches!(&refused, Err(("ZN-J712", m)) if m.contains("11 bytes") && !m.contains("xx")),
            "{refused:?}"
        );
        assert_eq!(sized(&key(257), 10).map_err(|e| e.code()), Err("ZN-J730"));
    }

    #[test]
    fn every_queue_row_is_measured() {
        // `enqueue` and `enqueue_all` (firings, pages, follow-ups) build their rows here.
        let job = |n: usize| {
            NewJob::new(
                "k",
                json!("x".repeat(n)),
                RunAs::Role("sales:manager".into()),
            )
        };
        let code = |j: NewJob| queue_row(&j).map(|_| ()).map_err(|e| e.code());
        assert_eq!(code(job(PAYLOAD_BYTES - 1)), Err("ZN-J712"));
        assert_eq!(
            code(job(0).key("k".repeat(MAX_KEY_CHARS + 1))),
            Err("ZN-J730")
        );
        assert_eq!(code(job(0).key("k".repeat(MAX_KEY_CHARS))), Ok(()));
    }

    #[test]
    fn the_payload_limit_is_checked_at_its_range() {
        for bytes in [MIN_PAYLOAD_BYTES - 1, MAX_PAYLOAD_BYTES + 1] {
            assert_eq!(
                payload_limit(bytes).map_err(|e| e.code()),
                Err("ZN-J721"),
                "{bytes}"
            );
        }
        for bytes in [MIN_PAYLOAD_BYTES, MAX_PAYLOAD_BYTES] {
            assert_eq!(payload_limit(bytes).ok(), Some(bytes), "{bytes}");
        }
    }

    #[test]
    fn the_payload_limit_is_set_once() {
        let cell = OnceLock::new();
        assert_eq!(settle(&cell, 2_048).map_err(|e| e.code()), Ok(()));
        assert_eq!(settle(&cell, 2_048).map_err(|e| e.code()), Ok(()));
        assert_eq!(settle(&cell, 4_096).map_err(|e| e.code()), Err("ZN-J731"));
        assert_eq!(cell.get(), Some(&2_048));
    }

    // ── a job runs as a user only when its kind loads the user again ──

    #[test]
    fn a_user_job_of_a_kind_that_does_not_load_its_user_again_is_refused() {
        let user = RunAs::User(3);
        // The worker: a module kind, or a framework kind not registered caller-carrying.
        for kind in ["sales:expire", "zn.sweep"] {
            assert!(refused(kind, &user, false).is_some(), "{kind}");
        }
        assert_eq!(refused("zn.mail.send", &user, true), None);
        // The module path: a module kind as a user is ZN-J707, a framework kind ZN-J716.
        let module = NewJob::new("sales:expire", json!({}), user.clone());
        assert_eq!(queue_row(&module).err().map(|e| e.code()), Some("ZN-J707"));
        let framework = NewJob::new("zn.mail.send", json!({}), user);
        assert_eq!(
            queue_row(&framework).err().map(|e| e.code()),
            Some("ZN-J716")
        );
        let role = NewJob::new(
            "sales:expire",
            json!({}),
            RunAs::Role("sales:manager".into()),
        );
        assert!(queue_row(&role).is_ok());
    }
}
