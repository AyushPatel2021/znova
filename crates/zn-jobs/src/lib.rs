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
//! - The framework sweep ([`SWEEP_KIND`]) deletes one page of each of its parts per job and enqueues a
//!   keyed follow-up for the parts whose page was full ([`Swept`], [`purge_page`]).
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
mod requeue;
mod schedule;
mod serve;
mod sweep;
mod worker;
// Appended: parked jobs made due again (#753).
mod park;

use zn_engine::cron::Cron;
use zn_sql::ddl::{AppRole, FrameworkMigration};

pub use effect::{EffectKeyer, EffectKeys, MAX_LATER, MIN_LATER, OutcomeSink, RECORD_TRIES};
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
pub use sweep::{
    KEEP_DEAD, KEEP_DONE, LEGACY_KEYS_ONLY, MAX_KEEP, MAX_SWEEP_PAGE, MIN_KEEP, MIN_SWEEP_PAGE,
    PARTS_KEY, SWEEP_CASCADE, SWEEP_FAILURES, SWEEP_JOBS, SWEEP_KEYS, SWEEP_PAGE, SWEEP_PARTS,
    SWEEP_SESSIONS, SweepConfig, Swept, follow_up_key, purge_page, sweep_parts,
};
pub use worker::{
    Admit, BURY_PAGE, Config, DEFAULT_EFFECTS, MAX_EFFECTS, MAX_VISIT, Outcome, Pass, Tenants,
    Worker, code_of, digest, due_scan, effects_share,
};
pub use worker::{MAX_UNHANDLED_GRACE, UNHANDLED_GRACE};
// Appended: the requeue of dead jobs (#660).
pub use requeue::{
    Left, MAX_REQUEUE_PAGE, MIN_REQUEUE_PAGE, REQUEUE_PAGE, REQUEUE_PAGE_VAR, REQUEUE_TRIES,
    Requeue, RequeueError, RequeuePage, RequeueTotals, Requeued, requeue, requeue_body,
    requeue_run,
};
// Appended: the back-off of a barren tenant's skip (#718).
pub use worker::{BARREN_SKIP, MAX_BARREN_SKIP};
pub use worker::{MAX_RELIST, RELIST_MAX};
// Appended: parked jobs made due again (#753).
pub use park::{
    MAX_UNPARK_PAGES, MAX_UNPARK_PASS, UNPARK_PAGES, UNPARK_PASS, UnparkConfig, Unparked, Unparker,
    check_unpark,
};
// Appended: bulk jobs, page by page inside one lease (#833 step 5a).
mod bulk;
pub use bulk::{
    Admission, BULK_PAUSE, BULK_RUN, BulkHandler, MAX_BULK_PAUSE, MAX_BULK_RUN, MIN_BULK_RUN, Pace,
    Paging, Step,
};

// Appended: a refused firing put off on an old view (#994).
pub use schedule::VIEW_RETRY;

/// The kind of the framework sweep job.
pub const SWEEP_KIND: &str = "zn.sweep";
/// The framework sweep's schedule: hourly, at minute 17 (away from the top of the hour).
pub const SWEEP_SCHEDULE: &str = "zn:sweep";
const SWEEP_CRON: &str = "17 * * * *";
/// The sweep's period, as its cron fires (hourly): the unit of the delete jobs' revival backoff
/// (`zn_sql::cascade::Revive::period`).
pub const SWEEP_PERIOD: std::time::Duration = std::time::Duration::from_hours(1);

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
        FrameworkMigration {
            id: "jobs-0004-lease-kinds",
            ops: zn_sql::queue::lease_kind_indexes()?,
        },
        FrameworkMigration {
            id: "jobs-0007-dead-kind",
            ops: zn_sql::queue::dead_kind_index()?,
        },
        FrameworkMigration {
            id: "jobs-0008-running-kind",
            ops: zn_sql::queue::running_kind_index()?,
        },
        FrameworkMigration {
            id: "jobs-0009-drop-state-ix",
            ops: zn_sql::queue::state_index_drop()?,
        },
        FrameworkMigration {
            id: "jobs-0010-parked",
            ops: zn_sql::queue::parked_states()?,
        },
        FrameworkMigration {
            id: "jobs-0014-parked-kind",
            ops: zn_sql::queue::parked_kind_index()?,
        },
        FrameworkMigration {
            id: "jobs-0015-drop-parked-ix",
            ops: zn_sql::queue::parked_index_drop()?,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sweep_period_is_the_gap_between_two_firings_of_its_cron() {
        let cron = Cron::parse(SWEEP_CRON).unwrap_or_else(|e| panic!("{e}"));
        let first = cron.next_after(0).unwrap_or_else(|| panic!("it fires"));
        let second = cron
            .next_after(first)
            .unwrap_or_else(|| panic!("it fires again"));
        let gap = u64::try_from(second - first).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(std::time::Duration::from_secs(gap), SWEEP_PERIOD);
    }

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
                ("jobs-0003-purge", 1),
                ("jobs-0004-lease-kinds", 2),
                ("jobs-0007-dead-kind", 1),
                ("jobs-0008-running-kind", 1),
                ("jobs-0009-drop-state-ix", 1),
                ("jobs-0010-parked", 3),
                ("jobs-0014-parked-kind", 1),
                ("jobs-0015-drop-parked-ix", 1)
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
        let kinds: Vec<String> = framework_migrations(&role).map_or_else(
            |_| Vec::new(),
            |l| {
                l[3].ops
                    .iter()
                    .flat_map(zn_sql::ddl::DdlOp::statements)
                    .collect()
            },
        );
        assert!(
            kinds.iter().all(|s| s.contains("CONCURRENTLY"))
                && kinds
                    .iter()
                    .any(|s| s.contains("\"zn_job__kind_lease__ix\""))
                && kinds
                    .iter()
                    .any(|s| s.contains("\"zn_job__last_attempt__ix\"")),
            "{kinds:?}"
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

    #[test]
    fn the_dead_kind_index_is_built_concurrently() {
        let role = zn_sql::Ident::new("zn_app")
            .ok()
            .and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role name");
        };
        let dead: Vec<String> = framework_migrations(&role).map_or_else(
            |_| Vec::new(),
            |l| {
                l[4].ops
                    .iter()
                    .flat_map(zn_sql::ddl::DdlOp::statements)
                    .collect()
            },
        );
        assert!(
            dead.iter().any(|s| s.contains("CONCURRENTLY")
                && s.contains("\"zn_job__dead_kind__ix\"")
                && s.contains("(\"tenant_id\", \"kind\", \"id\")")
                && s.contains("WHERE \"state\" = E'dead'")),
            "{dead:?}"
        );
    }

    // ── the running jobs by kind | the busy and firing probes (#717) ──

    #[test]
    fn the_running_kind_index_is_built_concurrently() {
        let role = zn_sql::Ident::new("zn_app")
            .ok()
            .and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role name");
        };
        let running: Vec<String> = framework_migrations(&role).map_or_else(
            |_| Vec::new(),
            |l| {
                l[5].ops
                    .iter()
                    .flat_map(zn_sql::ddl::DdlOp::statements)
                    .collect()
            },
        );
        assert!(
            running.len() == 1
                && running.iter().all(|s| s.contains("CONCURRENTLY")
                    && s.contains("\"zn_job__running_kind__ix\"")
                    && s.contains("(\"tenant_id\", \"kind\")")
                    && s.contains("WHERE \"state\" = E'running'")),
            "{running:?}"
        );
    }

    // ── the state index leaves | drop the state index (#595) ──

    #[test]
    fn the_state_index_is_dropped_concurrently_and_only_it() {
        let role = zn_sql::Ident::new("zn_app")
            .ok()
            .and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role name");
        };
        let drop: Vec<String> = framework_migrations(&role).map_or_else(
            |_| Vec::new(),
            |l| {
                // By id: jobs-0005 and jobs-0006 are reserved and land later, so positions move.
                l.iter()
                    .filter(|m| m.id == "jobs-0009-drop-state-ix")
                    .flat_map(|m| m.ops.iter())
                    .flat_map(zn_sql::ddl::DdlOp::statements)
                    .collect()
            },
        );
        assert_eq!(
            drop,
            ["DROP INDEX CONCURRENTLY IF EXISTS \"zn_job__state__ix\""],
            "{drop:?}"
        );
    }

    // ── a suspended tenant's jobs set aside | parked jobs (#753) ──

    #[test]
    fn the_parked_state_widens_the_check_then_validates_then_indexes_concurrently() {
        let role = zn_sql::Ident::new("zn_app")
            .ok()
            .and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role name");
        };
        let list = framework_migrations(&role).unwrap_or_default();
        let of = |id: &str| -> Vec<String> {
            list.iter()
                .filter(|m| m.id == id)
                .flat_map(|m| m.ops.iter())
                .flat_map(zn_sql::ddl::DdlOp::statements)
                .collect()
        };
        let parked = of("jobs-0010-parked");
        assert_eq!(
            parked,
            [
                "ALTER TABLE \"zn_job\" DROP CONSTRAINT IF EXISTS \"zn_job__state__ck\", \
                 ADD CONSTRAINT \"zn_job__state__ck\" CHECK (\"state\" IN (E'ready', \
                 E'running', E'done', E'dead', E'parked', E'held')) NOT VALID",
                "ALTER TABLE \"zn_job\" VALIDATE CONSTRAINT \"zn_job__state__ck\"",
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"zn_job__parked__ix\" ON \"zn_job\" \
                 (\"tenant_id\") WHERE \"state\" = E'parked'",
            ],
            "{parked:?}"
        );
        // The released queue keeps the four states it was released with.
        let first = of("jobs-0001-queue");
        assert!(
            first.iter().any(|s| s.contains(
                "CONSTRAINT \"zn_job__state__ck\" CHECK (\"state\" IN (E'ready', E'running', \
                 E'done', E'dead'))"
            )),
            "{first:?}"
        );
    }

    #[test]
    fn the_older_parked_index_is_dropped_concurrently_after_the_one_by_kind() {
        let role = zn_sql::Ident::new("zn_app")
            .ok()
            .and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role name");
        };
        let list = framework_migrations(&role).unwrap_or_else(|e| panic!("{e}"));
        let at = |id: &str| list.iter().position(|m| m.id == id);
        let drop = at("jobs-0015-drop-parked-ix");
        assert!(at("jobs-0014-parked-kind") < drop, "the one by kind first");
        let statements: Vec<String> = drop
            .and_then(|at| list.get(at))
            .map(|m| {
                m.ops
                    .iter()
                    .flat_map(zn_sql::ddl::DdlOp::statements)
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            statements,
            ["DROP INDEX CONCURRENTLY IF EXISTS \"zn_job__parked__ix\""]
        );
    }
}
