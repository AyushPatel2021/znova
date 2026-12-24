//! Background jobs and schedules, the first platform service (docs/decisions.md 2.3).
//!
//! - The queue is the tenant table `zn_job` (Postgres is the only store of facts), created by
//!   [`framework_migrations`]; its statements live in `zn_sql::queue`.
//! - [`enqueue`] adds a job inside the caller's transaction, with an optional idempotency key.
//! - A [`Worker`] leases due jobs with `FOR UPDATE SKIP LOCKED`, runs each through the [`Handler`] of
//!   its kind in one transaction that also marks it done (guarded by the lease token), retries
//!   failures with backoff (full jitter) up to the attempt limit, and buries the rest (`dead`, the
//!   dead letter list). Jobs run on one slot per writer connection with a share per tenant
//!   (`zn_fair`), and [`Worker::serve`] finds due tenants through [`Due`] in one statement per round.
//! - [`Schedule`]s fire jobs on a cron timetable through [`tick`], one tick per tenant at a time under
//!   an advisory lock.
//! - Every job runs as a principal ([`RunAs`]): its user, a schedule's role, or the framework for
//!   framework work. The handler builds the caller; this crate grants nothing.
//! - An [`EffectHandler`] runs an external effect (mail, a webhook, an AI call) in three phases:
//!   claim in a short transaction, perform with no transaction on an effect slot
//!   ([`Config::effects`], a share per tenant), record always ([`Finish::Later`] waits without
//!   spending an attempt); delivery is at least once, each unit with a stable [`EffectKeys`] key.
//!   Caller-carrying `zn.*` kinds run as the user who caused them: only the host enqueues them
//!   ([`enqueue_caller`]) and the user is loaded again through [`Callers`] when they run.
//!
//! - What the jobs did is measured per kind (`metrics.rs`, rule 20): outcomes, retries, run time,
//!   the wait from due to lease and the module logic time, in a registry of the worker's own
//!   ([`Worker::registry`]), with the queue depth ([`Worker::refresh_depth`]).
//!
//! NATS may later wake workers sooner ([`Worker::wake`]); correctness never depends on it.

mod effect;
mod error;
mod handler;
mod job;
mod metrics;
mod schedule;
mod serve;
mod worker;

use std::time::Duration;

use zn_engine::cron::Cron;
use zn_sql::Tx;
use zn_sql::ddl::{AppRole, FrameworkMigration};

pub use effect::{EffectKeys, MAX_LATER, MIN_LATER, OutcomeSink, RECORD_TRIES};
pub use error::{JobsError, code};
pub use handler::{
    Acting, Callers, Claiming, EffectHandler, Failure, Finish, Handler, Handlers, Loading,
    Performing, Recording, Running,
};
pub use job::{
    FRAMEWORK_KINDS, Job, MAX_ATTEMPTS, MAX_KEY_CHARS, MAX_PAYLOAD_BYTES, MIN_PAYLOAD_BYTES,
    NewJob, PAYLOAD_BYTES, RunAs, enqueue, enqueue_caller, mismatch, set_payload_limit,
};
pub use metrics::{DEFAULT_METRIC_KINDS, MAX_METRIC_KINDS, OTHER_KIND, OUTCOMES, labelled};
pub use schedule::{
    MAX_SPREAD, PARKED_AT, Schedule, TICK_LOCK_WAIT, TICK_RETRY, Ticked, UNKNOWN_RETRY, firing_key,
    offset, tick, tick_or_defer, tick_spread,
};
pub use serve::{DUE_PAGE, Due, DuePage, DueTenant, Resume};
pub use worker::{
    Admit, BURY_PAGE, Config, DEFAULT_EFFECTS, MAX_EFFECTS, MAX_VISIT, Outcome, Pass, Tenants,
    Worker, code_of, digest, due_scan, effects_share,
};

/// The kind of the framework sweep job.
pub const SWEEP_KIND: &str = "zn.sweep";
/// The framework sweep's schedule: hourly, at minute 17 (away from the top of the hour).
pub const SWEEP_SCHEDULE: &str = "zn:sweep";
const SWEEP_CRON: &str = "17 * * * *";
/// How long finished jobs are kept: `done` a week, `dead` thirty days.
pub const KEEP_DONE: Duration = Duration::from_hours(7 * 24);
pub const KEEP_DEAD: Duration = Duration::from_hours(30 * 24);
/// Jobs deleted per statement by [`purge`].
const PURGE_PAGE: u32 = 1000;

/// The migrations that create the queue tables, granting DML to `app_role`; the server's runner
/// applies them after zn-install's.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn framework_migrations(app_role: &AppRole) -> Result<Vec<FrameworkMigration>, JobsError> {
    Ok(vec![
        FrameworkMigration {
            id: "jobs-0001-queue",
            ops: zn_sql::queue::tables(app_role)?,
        },
        FrameworkMigration {
            id: "jobs-0002-lease",
            ops: zn_sql::queue::lease_indexes()?,
        },
        FrameworkMigration {
            id: "jobs-0003-purge",
            ops: zn_sql::queue::purge_index()?,
        },
    ])
}

/// The framework sweep: [`SWEEP_KIND`] jobs, hourly, run as the framework.
///
/// # Errors
/// Never in practice: the cron is a constant the tests parse.
pub fn sweep_schedule() -> Result<Schedule, JobsError> {
    let cron = Cron::parse(SWEEP_CRON).map_err(|e| JobsError::Names(e.to_string()))?;
    Ok(Schedule {
        name: SWEEP_SCHEDULE.to_owned(),
        cron_text: SWEEP_CRON.to_owned(),
        cron,
        job: NewJob::new(SWEEP_KIND, serde_json::json!({}), RunAs::Framework),
    })
}

/// Deletes the tenant's jobs finished longer ago than [`KEEP_DONE`] (`done`) or [`KEEP_DEAD`]
/// (`dead`), a page at a time; how many.
///
/// # Errors
/// `ZN-J701`.
pub async fn purge(tx: &Tx) -> Result<u64, JobsError> {
    let secs = |d: Duration| u32::try_from(d.as_secs()).unwrap_or(u32::MAX);
    let mut total = 0;
    loop {
        let n = zn_sql::queue::purge(tx, secs(KEEP_DONE), secs(KEEP_DEAD), PURGE_PAGE).await?;
        total += n;
        if n < u64::from(PURGE_PAGE) {
            return Ok(total);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_migration_and_the_sweep_schedule_build() {
        let role = zn_sql::Ident::new("zn_app")
            .ok()
            .and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role name");
        };
        let list = framework_migrations(&role).map_err(|e| e.to_string());
        let shape = list
            .as_ref()
            .map(|l| l.iter().map(|m| (m.id, m.ops.len())).collect::<Vec<_>>());
        assert_eq!(
            shape,
            Ok(vec![
                ("jobs-0001-queue", 4),
                ("jobs-0002-lease", 2),
                ("jobs-0003-purge", 1)
            ])
        );
        let sql: Vec<String> = list.map_or_else(
            |_| Vec::new(),
            |l| {
                l[0].ops
                    .iter()
                    .flat_map(zn_sql::ddl::DdlOp::statements)
                    .collect()
            },
        );
        assert!(sql.iter().any(|s| s.contains("FORCE ROW LEVEL SECURITY")));
        assert!(
            sql.iter()
                .any(|s| s.contains("\"zn_job__idempotency_key__uq\""))
        );
        let lease: Vec<String> = framework_migrations(&role).map_or_else(
            |_| Vec::new(),
            |l| {
                l[1].ops
                    .iter()
                    .flat_map(zn_sql::ddl::DdlOp::statements)
                    .collect()
            },
        );
        assert!(
            lease.iter().any(|s| s.contains("CONCURRENTLY")
                && s.contains("\"zn_job__kind_ready__ix\"")
                && s.contains("WHERE \"state\" = E'ready'")),
            "{lease:?}"
        );
        let purge: Vec<String> = framework_migrations(&role).map_or_else(
            |_| Vec::new(),
            |l| {
                l[2].ops
                    .iter()
                    .flat_map(zn_sql::ddl::DdlOp::statements)
                    .collect()
            },
        );
        assert!(
            purge.iter().any(|s| s.contains("CONCURRENTLY")
                && s.contains("\"zn_job__finished__ix\"")
                && s.contains("WHERE \"state\" IN (E'done', E'dead')")),
            "{purge:?}"
        );
        let sweep = sweep_schedule().map_err(|e| e.to_string());
        assert_eq!(
            sweep.map(|s| (s.name, s.job.kind, s.job.run_as)),
            Ok((
                SWEEP_SCHEDULE.to_owned(),
                SWEEP_KIND.to_owned(),
                RunAs::Framework
            ))
        );
    }
}
