//! Jobs: who they run as, what is enqueued, and what a handler receives (docs/decisions.md 2.3).

use std::time::Duration;

use serde_json::Value as Json;
use zn_sql::Tx;
use zn_sql::query::TenantId;
use zn_sql::queue::{self, Enqueue, Leased};

use crate::error::JobsError;

/// Leases a job gets unless it says otherwise.
pub const MAX_ATTEMPTS: u32 = 5;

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
#[derive(Debug, Clone, PartialEq)]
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
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: i64,
    pub tenant: TenantId,
    pub kind: String,
    pub payload: Json,
    pub run_as: RunAs,
    /// This lease's attempt, from 1.
    pub attempt: i64,
    pub max_attempts: i64,
}

/// The prefix of the framework's own kinds (`zn.sweep`): run as the framework, never by module code.
pub const FRAMEWORK_KINDS: &str = "zn.";

/// Why `kind` may not run as `run_as`, if it may not: framework kinds run as the framework, and the
/// framework runs nothing else (rules 9 and 10: no job runs with more access than its principal).
#[must_use]
pub fn mismatch(kind: &str, run_as: &RunAs) -> Option<String> {
    let framework_kind = kind.starts_with(FRAMEWORK_KINDS);
    match (framework_kind, run_as == &RunAs::Framework) {
        (true, false) => Some(format!(
            "kind {kind:?} is framework work and runs as the framework only"
        )),
        (false, true) => Some(format!(
            "kind {kind:?} runs as a user or a role; only {FRAMEWORK_KINDS}* kinds run as the framework"
        )),
        _ => None,
    }
}

impl Job {
    /// The job of a leased row; `None` when the row names both a user and a role.
    pub(crate) fn of(tenant: TenantId, row: &Leased) -> Option<Self> {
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
        })
    }
}

/// Adds `job` to the queue of `tx`'s tenant, committed with `tx`; its id, or `None` when its
/// idempotency key is already taken.
///
/// # Errors
/// `ZN-J707` when the kind and the principal do not match ([`mismatch`]); `ZN-J701`.
pub async fn enqueue(tx: &Tx, job: &NewJob) -> Result<Option<i64>, JobsError> {
    Ok(queue::enqueue(tx, &queue_row(job)?).await?)
}

/// The queue row of `job`.
///
/// # Errors
/// `ZN-J707` when the kind and the principal do not match ([`mismatch`]).
fn queue_row(job: &NewJob) -> Result<Enqueue, JobsError> {
    if let Some(why) = mismatch(&job.kind, &job.run_as) {
        return Err(JobsError::Principal(why));
    }
    let (user, role) = match &job.run_as {
        RunAs::Framework => (None, None),
        RunAs::User(u) => (Some(*u), None),
        RunAs::Role(r) => (None, Some(r.clone())),
    };
    Ok(Enqueue {
        kind: job.kind.clone(),
        payload: job.payload.clone(),
        run_as_user: user,
        run_as_role: role,
        max_attempts: job.max_attempts,
        delay_secs: u32::try_from(job.delay.as_secs()).unwrap_or(u32::MAX),
        idempotency_key: job.idempotency_key.clone(),
    })
}

/// [`enqueue`] for every job of `jobs` in one statement (the tick's firings); the ids of those added,
/// ascending. Nothing is sent when one of them is refused.
///
/// # Errors
/// `ZN-J707` for any job whose kind and principal do not match; `ZN-J701`.
pub(crate) async fn enqueue_all(tx: &Tx, jobs: &[NewJob]) -> Result<Vec<i64>, JobsError> {
    let rows = jobs.iter().map(queue_row).collect::<Result<Vec<_>, _>>()?;
    Ok(queue::enqueue_all(tx, &rows).await?)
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
        }
    }

    #[test]
    fn a_leased_row_names_one_principal_at_most() {
        let t = TenantId(3);
        let run_as = |u, r| Job::of(t, &leased(u, r)).map(|j| j.run_as);
        assert_eq!(run_as(None, None), Some(RunAs::Framework));
        assert_eq!(run_as(Some(4), None), Some(RunAs::User(4)));
        assert_eq!(
            run_as(None, Some("sales:manager")),
            Some(RunAs::Role("sales:manager".into()))
        );
        assert_eq!(run_as(Some(4), Some("sales:manager")), None);
        let job = Job::of(t, &leased(None, None));
        assert_eq!(
            job.map(|j| (j.id, j.tenant, j.attempt, j.max_attempts)),
            Some((7, t, 2, 5))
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
        assert_eq!(mismatch("sales:expire", &RunAs::User(3)), None);
        for (kind, run_as) in [
            ("zn.sweep", RunAs::User(3)),
            ("zn.sweep", RunAs::Role("sales:manager".into())),
            ("sales:expire", RunAs::Framework),
        ] {
            assert!(mismatch(kind, &run_as).is_some(), "{kind} {run_as:?}");
        }
    }
}
