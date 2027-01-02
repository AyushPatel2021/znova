//! The job worker of the serving process (docs/decisions.md 2.3): the framework sweep and every
//! installed module schedule, run by one [`Worker`] over the tenants with due work until shutdown.
//! `ZN_JOBS=off` leaves it out.
//!
//! - [`schedules`]: `zn:sweep` hourly, plus each module schedule under its id (`sales:expire_quotations`),
//!   whose firings enqueue jobs of that kind run as the schedule's declared role.
//! - [`handlers`]: `zn.sweep` deletes one page each of spent sessions and failed sign-ins
//!   (`zn_auth::sweep_sessions`, `zn_auth::sweep_failures`), of the queue's finished rows past their
//!   retention (`zn_jobs::purge_page`) and of expired request keys, enqueueing a follow-up for the
//!   parts whose page was full (`zn_jobs::Swept`); a module schedule kind runs one
//!   page as the role ([`crate::records::schedule`]) and enqueues the next page, in the same
//!   transaction, when the page was full.
//! - Every job runs as its recorded principal and nothing more: a framework job (`zn.*`, as the
//!   framework only, which zn-jobs enforces) touches framework tables only; a schedule job is refused
//!   unless it runs as the schedule's own role.
//! - [`watch_depth`] reads the queue depth across tenants on a timer for the metrics.
//! - Every tenant goes through [`crate::admission::tenant_admission`], the check every channel calls:
//!   a refused (suspended or held) tenant gets framework work only: no module schedule ticks and no
//!   module kind is leased for it until it is admitted again.

use std::time::{Duration, SystemTime};

use serde_json::json;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use zn_auth::{AuthConfig, PrincipalSource};
use zn_engine::registry::Registry;
use zn_jobs::{
    Acting, Admit, Callers, Due, DuePage, DueTenant, Failure, Handler, Handlers, Job, Loading,
    NewJob, Resume, RunAs, Running, SWEEP_CASCADE, SWEEP_FAILURES, SWEEP_JOBS, SWEEP_KEYS,
    SWEEP_KIND, SWEEP_SESSIONS, Schedule, SweepConfig, Swept, Worker, digest, enqueue,
    enqueue_caller, sweep_parts,
};
use zn_sql::query::TenantId;
use zn_sql::{DbError, Tx};

use crate::StartError;
use crate::caller::Caller;
use crate::error::ApiError;
use crate::principal::Principals;
use crate::records::schedule;
use crate::state::AppState;
use crate::writes::{Bill, Exempt};

/// The framework sweep and every installed module schedule.
///
/// # Errors
/// `ZN-H440` when a schedule's role does not resolve (a registry invariant broke).
pub fn schedules(registry: &Registry) -> Result<Vec<Schedule>, StartError> {
    let sweep = zn_jobs::sweep_schedule().map_err(|e| StartError::Jobs(e.to_string()))?;
    let mut all = vec![sweep];
    for s in registry.schedules() {
        let role = registry
            .role_at(s.run_as)
            .ok_or_else(|| StartError::Jobs(format!("schedule {:?} has no role", s.id)))?;
        all.push(Schedule {
            name: s.id.clone(),
            cron_text: s.cron_text.clone(),
            cron: s.cron,
            job: NewJob::new(s.id.clone(), json!({}), RunAs::Role(role.id.clone())),
        });
    }
    Ok(all)
}

/// The handler of every kind [`schedules`] enqueues (the sweep with `sweep`'s keep periods and page),
/// with the principal reader caller-carrying
/// kinds need ([`with_callers`]) and, under a ready master key, the keyed digest effect kinds need.
#[must_use]
pub fn handlers(state: &AppState, auth: AuthConfig, sweep: SweepConfig) -> Handlers {
    let keep_done = sweep.keep_done;
    let sweep = Sweep {
        auth,
        key_batch: state.idempotency().sweep_batch,
        config: sweep,
        revive: zn_sql::cascade::Revive {
            cap: state.cascade_revivals(),
            period: zn_jobs::SWEEP_PERIOD,
        },
    };
    let mut handlers = Handlers::new().with(SWEEP_KIND, sweep);
    // Module schedules run module logic: tenant work, never leased for a tenant admitted for
    // framework work only (decisions 2.3 "Admission").
    for s in state.registry().schedules() {
        handlers = handlers.with_tenant_work(
            s.id.clone(),
            ModuleSchedule {
                state: state.clone(),
            },
        );
    }
    // The delete job (#833 step 5b): pages committed one by one, the tenant's admission asked
    // again before each, as the due listing asks it.
    let admission = state.clone();
    handlers = handlers
        .with_bulk(
            zn_sql::cascade::JOB_KIND,
            crate::cascade::job::Delete::new(state.clone(), keep_done),
            state.bulk_pace(),
        )
        .with_admission(move |tenant| admitted(&admission, tenant));
    effect_keyed(with_callers(state, handlers), &state.keys())
}

/// The worker of `state` on `db`, its own pool of the application role (so jobs never take the
/// connections of requests and sign-ins), paced by `config`; the sweep uses `auth`, the sign-in
/// machinery's own settings.
///
/// # Errors
/// As [`schedules`]; `ZN-H440` with `ZN-J708` or `ZN-J719` when `config` does not fit the pool.
pub fn worker(
    state: &AppState,
    db: zn_sql::Db,
    auth: AuthConfig,
    config: zn_jobs::Config,
) -> Result<Worker, StartError> {
    let schedules = schedules(state.registry())?;
    Worker::new(db, handlers(state, auth, config.sweep), schedules, config)
        .map_err(|e| StartError::Jobs(e.to_string()))
}

/// Runs `worker` over the tenants with due work, each admitted through
/// [`crate::admission::tenant_admission`], until `stop` turns `true` or its sender is dropped.
/// Then the worker leases nothing more and gives the jobs already running its shutdown grace
/// (`zn_jobs::Config::grace`, `ZN_JOBS_GRACE`, 10 s by default) to finish; those still running after
/// it are cut and released at once (`ready` again). The handle completes once the worker has
/// stopped.
#[must_use]
pub fn spawn(worker: Worker, state: AppState, stop: watch::Receiver<bool>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let admitted = Admitted {
            db: worker.db().clone(),
            scan: worker.due_scan(),
            state,
        };
        worker.serve(&admitted, stopped(stop)).await;
        tracing::info!("job worker stopped");
    })
}

/// Completes once `stop` is `true` or its sender is gone.
async fn stopped(mut stop: watch::Receiver<bool>) {
    // An error means the sender is gone: stop as well.
    let _ = stop.wait_for(|s| *s).await;
}

/// `zn.sweep`: one page of each part (`zn_jobs::sweep_parts`): spent sessions and failed sign-ins,
/// finished jobs past their retention (`page` rows each, `ZN_JOBS_SWEEP_PAGE`, and the keep periods
/// `ZN_JOBS_KEEP_DONE_H` and `ZN_JOBS_KEEP_DEAD_H`), `key_batch` (`ZN_IDEMPOTENCY_SWEEP_BATCH`)
/// expired request keys, and one revisit of the tenant's dead delete jobs (`Tx::cascade_revisit`,
/// at most the lock cap each of refused jobs and resumed queue jobs; #934). The parts whose page came back full get one follow-up job, keyed by this
/// job's id and committed with it (`zn_jobs::Swept::follow_up`), so each page commits in its own
/// short transaction and a backlog drains job by job under the tenant's fair share instead of one
/// long transaction. A row not yet swept is inert: an expired session or key signs nobody in, a
/// spent failure row locks nobody out, a finished job is history.
struct Sweep {
    auth: AuthConfig,
    key_batch: u32,
    config: SweepConfig,
    /// The cascade part's revivals (`ZN_CASCADE_REVIVALS`, the sweep's period).
    revive: zn_sql::cascade::Revive,
}

impl Handler for Sweep {
    fn run<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Running<'a> {
        // The worker runs `zn.*` kinds as the framework only (`zn_jobs::mismatch`).
        Box::pin(async move {
            let retry = |e: &dyn std::fmt::Display| Failure::Retry(e.to_string());
            let now = SystemTime::now();
            let page = self.config.page;
            let mut swept = Swept::default();
            let mut revisited = zn_sql::cascade::Revisited {
                refused: 0,
                requeued: 0,
                resumed: 0,
                abandoned: 0,
                full: false,
            };
            for part in sweep_parts(&job.payload) {
                let (deleted, full) = match part {
                    SWEEP_SESSIONS => {
                        let p = zn_auth::sweep_sessions(tx, &self.auth, now, page)
                            .await
                            .map_err(|e| retry(&e))?;
                        (p.deleted, p.full)
                    }
                    SWEEP_FAILURES => {
                        let p = zn_auth::sweep_failures(tx, &self.auth, now, page)
                            .await
                            .map_err(|e| retry(&e))?;
                        (p.deleted, p.full)
                    }
                    SWEEP_JOBS => {
                        let n = zn_jobs::purge_page(tx, &self.config)
                            .await
                            .map_err(|e| retry(&e))?;
                        (n, n >= u64::from(page))
                    }
                    SWEEP_KEYS => {
                        let n = zn_sql::request_key::sweep(tx, self.key_batch)
                            .await
                            .map_err(|e| retry(&e))?;
                        (n, n >= u64::from(self.key_batch))
                    }
                    SWEEP_CASCADE => {
                        revisited = tx
                            .cascade_revisit(zn_jobs::MAX_ATTEMPTS, self.revive)
                            .await
                            .map_err(|e| retry(&e))?;
                        let r = &revisited;
                        // Each changed row once: a refused job's requeued queue job is not counted
                        // again.
                        (r.refused + r.resumed + r.abandoned, r.full)
                    }
                    _ => continue,
                };
                swept.page(part, deleted, full);
            }
            let more = swept.follow_up(tx, job).await.map_err(|e| retry(&e))?;
            tracing::info!(
                tenant = job.tenant.0,
                sessions = swept.deleted(SWEEP_SESSIONS),
                failures = swept.deleted(SWEEP_FAILURES),
                jobs = swept.deleted(SWEEP_JOBS),
                keys = swept.deleted(SWEEP_KEYS),
                cascade_refused = revisited.refused,
                cascade_requeued = revisited.requeued,
                cascade_resumed = revisited.resumed,
                cascade_abandoned = revisited.abandoned,
                more,
                "swept"
            );
            Ok(())
        })
    }
}

/// A module schedule's kind: one page as the schedule's role.
struct ModuleSchedule {
    state: AppState,
}

impl Handler for ModuleSchedule {
    fn run<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Running<'a> {
        // Module logic keeps the attempt's deadline: a call gets the earlier of it and its own.
        Box::pin(zn_logic::runtime::within(
            job.deadline(),
            self.page(job, tx),
        ))
    }
}

/// An answer of the write path as a job failure, by its code: what another transaction or a busy
/// server caused is worth a retry (a version conflict, a record changed, locked or gone since the
/// page read it, the database or the logic engine out of reach or out of time, a database fault), and so is
/// every answer that tells a client when to try again ([`ApiError::retry_after`]: a busy pool, a lock
/// wait, a lost deadlock or serialization, a statement past its bound; #993), so a job and a client
/// never disagree on what may pass; anything the schedule itself got wrong is not (its logic threw
/// or broke the write-set rules, a value, a constraint or the role's scope refused it).
pub(crate) fn failure(e: &ApiError) -> Failure {
    use crate::error::code as c;
    let message = match (e.code, e.extra.as_deref()) {
        // The run log names the check and the op, since a job has no body to point into.
        (c::CALLER_CHECK, Some(("caller_check", member))) => format!(
            "{}: {} (check {}/{}{})",
            e.code,
            e.message,
            member["model"].as_str().unwrap_or_default(),
            member["check"].as_str().unwrap_or_default(),
            member["op"]
                .as_u64()
                .map_or_else(String::new, |op| format!(", op {op}"))
        ),
        _ => format!("{}: {}", e.code, e.message),
    };
    // A delete job relies on a value the page changes: wait for the job, never spending an attempt
    // (the give-up is the caller's, [`judged`]).
    if e.code == c::RELIED {
        return Failure::Later(relied_wait());
    }
    let retry = match e.code {
        c::IMMUTABLE if (std::env::var("ZZ_MUT").as_deref() == Ok("schedule-gives-up")) => false,
        c::VERSION | c::NO_RECORD | c::IMMUTABLE | c::UNAVAILABLE | c::TIMEOUT | c::INTERNAL => {
            true
        }
        // `503` is the engine out of time, memory or threads; `422` threw, `500` broke the contract.
        c::LOGIC => e.status == axum::http::StatusCode::SERVICE_UNAVAILABLE,
        _ => e.retry_after.is_some(),
    };
    if retry {
        Failure::Retry(message)
    } else {
        Failure::Never(message)
    }
}

impl ModuleSchedule {
    async fn page(&self, job: &Job, tx: &Tx) -> Result<(), Failure> {
        let registry = self.state.registry();
        let Some(s) = registry.schedules().iter().find(|s| s.id == job.kind) else {
            return Err(Failure::Never(format!(
                "no installed schedule {:?}",
                job.kind
            )));
        };
        let declared = registry.role_at(s.run_as).map(|r| r.id.as_str());
        let role = match &job.run_as {
            RunAs::Role(role) if Some(role.as_str()) == declared => role,
            other => {
                return Err(Failure::Never(format!(
                    "schedule {:?} runs as role {declared:?}, the job as {other:?}",
                    s.id
                )));
            }
        };
        let after = schedule::after(&job.payload).map_err(Failure::Never)?;
        // Every company of the tenant, compiled against the company table itself: nothing read here
        // (decisions 2.3 "Role runs in every company").
        if registry.principal().is_none() {
            return Err(Failure::Never(
                "no installed module declares a principal, so there are no companies and no role \
                 runs: schedule jobs need one"
                    .to_owned(),
            ));
        }
        let caller = Caller::role(registry, job.tenant, role, SystemTime::now());
        // A schedule's own role run is no person's: its page charges nobody's allowance
        // (docs/decisions.md 8 "Writes per principal").
        let bill = Bill::exempt(Exempt::RoleRun);
        let mut halvings = 0;
        let ran = schedule::run(
            &self.state,
            tx,
            &caller,
            s,
            after,
            &bill.meter(),
            &mut halvings,
        )
        .await
        .map_err(|e| {
            // Halved pages are forgotten across retries: the line tells an operator to lower
            // `ZN_RECOMPUTE_PAGE` (docs/decisions.md 2.2 "Settle pages").
            if halvings > 0 {
                tracing::warn!(
                    tenant = job.tenant.0,
                    job = job.id,
                    schedule = %s.id,
                    settle_halvings = halvings,
                    code = %e.code,
                    "schedule page failed after halving settle pages"
                );
            }
            judged(&e, job.age(), self.state.relied_give_up())
        })?;
        drop(bill);
        if let Some(last) = ran.next_after {
            let next = NewJob::new(
                job.kind.clone(),
                json!({ "after": last }),
                job.run_as.clone(),
            )
            .key(format!("schedule:{}:page:{}:{last}", s.id, job.id));
            enqueue(tx, &next)
                .await
                .map_err(|e| Failure::Retry(e.to_string()))?;
        }
        // The logic's messages are module text: their count and a digest, never the text
        // (audit2 F5).
        let joined = ran.messages.join("\n");
        tracing::info!(
            tenant = job.tenant.0,
            job = job.id,
            schedule = %s.id,
            read = ran.read,
            more = ran.next_after.is_some(),
            settle_halvings = halvings,
            messages = ran.messages.len(),
            messages_digest = %digest(&joined),
            "schedule ran"
        );
        Ok(())
    }
}

/// The tenants with due work as the worker serves them: framework work only for every tenant the
/// admission check refuses (a suspended or held one).
struct Admitted {
    state: AppState,
    /// The worker's pool, where the due listing runs.
    db: zn_sql::Db,
    /// The listing's window of due schedule rows, sized by the worker (`zn_jobs::due_scan`).
    scan: u32,
}

/// Tenants with due work, one page of the cross-tenant listing (`zn_due_tenants`, on the worker's
/// pool), with what the worker may run for each: framework work only for a tenant the admission
/// check refuses (suspended or held, both read from memory: docs/decisions.md 7.1 "Suspended tenants
/// listed while serving"). One statement per round, with due work or without; never a read of every
/// tenant.
impl Due for Admitted {
    async fn due(&self, after: Resume, limit: u32) -> Result<DuePage, DbError> {
        let limit = limit.clamp(1, zn_sql::across::MAX_DUE_LIMIT);
        let due = self.db.due_tenants(after, limit, self.scan).await?;
        let tenants = due
            .tenants
            .iter()
            .map(|d| DueTenant {
                tenant: d.tenant,
                admit: admitted(&self.state, d.tenant),
                ready: d.ready,
                schedules: d.schedules,
            })
            .collect();
        Ok(DuePage {
            tenants,
            resume: due.resume,
        })
    }
}

/// What the worker runs for `tenant`: everything, or framework work only while the admission check
/// refuses it (a suspended tenant's other jobs parked, [`Admit::Suspended`], #753; a held one
/// [`Admit::Held`]), and for every tenant ([`Admit::Unknown`]: its firings put off, not missed) while the suspended or the held view is stale (its refreshes
/// failed for [`crate::holds::STALE_INTERVALS`] intervals): the worker fails closed, as it did when
/// it read the control table itself and a failed read stopped the poll, instead of running module
/// work for a tenant suspended or held since (docs/decisions.md 7.1 "Suspended tenants listed while
/// serving" and "Held tenants listed across tenants").
fn admitted(state: &AppState, tenant: TenantId) -> Admit {
    if state.suspended_watch().stale() {
        tracing::debug!(
            tenant = tenant.0,
            code = crate::error::code::SUSPENDED_UNREAD,
            "framework jobs only: the suspended tenants could not be read"
        );
        return Admit::Unknown;
    }
    if state.hold_watch().stale() {
        tracing::debug!(
            tenant = tenant.0,
            code = crate::error::code::HOLDS_UNREAD,
            "framework jobs only: the held tenants could not be read"
        );
        return Admit::Unknown;
    }
    match crate::admission::tenant_admission(state, tenant) {
        Ok(()) => Admit::All,
        Err(refused) => {
            tracing::debug!(
                tenant = tenant.0,
                code = refused.code(),
                "framework jobs only"
            );
            // Suspended on a fresh view (both checked above): its other jobs are parked (#753). A
            // held tenant parks nothing: its release wakes it soon (decisions 2.3), and the tick asks
            // the database whether that release already came (#994).
            match refused {
                crate::admission::Refused::Suspended(_) => Admit::Suspended,
                crate::admission::Refused::Held(_) => Admit::Held,
            }
        }
    }
}

/// The due listing the spawned worker serves, on `db` with the window `scan`: public so the
/// round-trip budget of a poll (rule 17: one statement, idle or with due tenants) is measured from
/// the tests.
#[must_use]
pub fn due_listing(state: AppState, db: zn_sql::Db, scan: u32) -> impl Due {
    Admitted { state, db, scan }
}

// ── Effect jobs and caller-carrying framework kinds (mail M0-C1, docs/decisions.md 2.3) ──

/// The principal reader of caller-carrying kinds (`zn.*` jobs run as the user who caused them): the
/// sign-in path's own reader of the installed principal declaration, so a job's user is loaded
/// exactly as a request's is, and one who can no longer sign in (inactive, gone, no company) buries
/// the job (`ZN-J717`). The handler reads the loaded `zn_auth::Principal` back with
/// `job.caller::<Principal>()`, so it is not read twice.
struct Reloader {
    principals: Principals,
}

impl Callers for Reloader {
    fn load<'a>(&'a self, db: &'a zn_sql::Db, tenant: TenantId, user: i64) -> Loading<'a> {
        Box::pin(async move {
            let loaded = self.principals.load(db, tenant, user).await?;
            Ok(loaded.map(Acting::new))
        })
    }
}

/// `handlers` with the principal reader caller-carrying kinds need, when an installed module
/// declares a principal (without one no user exists to carry).
#[must_use]
pub fn with_callers(state: &AppState, handlers: Handlers) -> Handlers {
    match Principals::new(state.clone()) {
        Some(principals) => handlers.with_callers(Reloader { principals }),
        None => handlers,
    }
}

/// Enqueues the caller-carrying framework job `kind` (`zn.*`) for `user` of `tx`'s tenant in the
/// caller's transaction: the host's only path for them (module code reaches none, and the module
/// path refuses them with `ZN-J716`). The user is loaded again when the job runs.
///
/// # Errors
/// `ZN-J707` unless `kind` is a framework kind; `ZN-J712` for a payload over the limit, `ZN-J730`
/// for a key over its length; `ZN-J701`.
pub async fn enqueue_for(
    tx: &Tx,
    kind: &str,
    payload: serde_json::Value,
    user: i64,
    key: Option<String>,
) -> Result<Option<i64>, zn_jobs::JobsError> {
    let mut job = NewJob::new(kind, payload, RunAs::User(user));
    job.idempotency_key = key;
    enqueue_caller(tx, &job).await
}

// ── The queue depth for the metrics (rule 20; docs/decisions.md 8 "Job and sandbox metrics") ──

/// Reads `worker`'s queue depth (`zn_jobs::Worker::refresh_depth`, one statement on a reader, each
/// count up to `cap`, within `deadline`) at once and then every `every` (jittered,
/// [`crate::holds::pause`]) until aborted. A failed or late read (`ZN-J711`) is counted in
/// `zn_job_queue_reads_total` and logged; the last counts stay.
#[must_use]
pub fn watch_depth(
    worker: Worker,
    every: std::time::Duration,
    cap: u32,
    deadline: std::time::Duration,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if let Err(e) = worker.refresh_depth(cap, deadline).await {
                tracing::warn!(code = e.code(), error = %e, "the job queue depth read failed");
            }
            tokio::time::sleep(crate::holds::pause(every)).await;
        }
    })
}

// ── Effect keys from the master key (docs/decisions.md 2.3 "Effect jobs") ──

/// `handlers` with the keyed digest of effect keys, HMAC-SHA256 under the key derived from the
/// checked master key for [`zn_secret::Purpose::EffectKeys`], when `keys` is ready. Without a key
/// file, or with a key that does not open its check value, none is set: a worker with an effect
/// kind then refuses to start (`ZN-J713`), never keying effects under a key the next start would
/// not repeat.
#[must_use]
fn effect_keyed(handlers: Handlers, keys: &zn_secret::Keys) -> Handlers {
    let Ok(master) = keys.master() else {
        return handlers;
    };
    match master.keyed(zn_secret::Purpose::EffectKeys) {
        Ok(keyed) => handlers.with_effect_keys(move |message: &[u8]| keyed.digest(message)),
        Err(e) => {
            tracing::warn!(
                code = e.code(),
                "the effect key was not derived: effect kinds stay off"
            );
            handlers
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;

    use super::*;

    #[test]
    fn failures_are_judged_by_their_code() {
        use crate::error::code as c;
        let judge = |status, code| match failure(&ApiError::new(status, code, "x")) {
            Failure::Retry(m) => {
                assert_eq!(m, format!("{code}: x"));
                "retry"
            }
            Failure::Never(_) => "never",
            Failure::Later(_) => "later",
        };
        let retried = [
            (StatusCode::CONFLICT, c::VERSION),
            (StatusCode::NOT_FOUND, c::NO_RECORD),
            (StatusCode::CONFLICT, c::IMMUTABLE),
            (StatusCode::SERVICE_UNAVAILABLE, c::UNAVAILABLE),
            (StatusCode::SERVICE_UNAVAILABLE, c::TIMEOUT),
            (StatusCode::INTERNAL_SERVER_ERROR, c::INTERNAL),
            (StatusCode::SERVICE_UNAVAILABLE, c::LOGIC),
        ];
        for (status, code) in retried {
            assert_eq!(judge(status, code), "retry", "{code} {status}");
        }
        let never = [
            (StatusCode::UNPROCESSABLE_ENTITY, c::LOGIC),
            (StatusCode::INTERNAL_SERVER_ERROR, c::LOGIC),
            (StatusCode::FORBIDDEN, c::OUT_OF_SCOPE),
            (StatusCode::NOT_FOUND, c::NO_MODEL),
            (StatusCode::UNPROCESSABLE_ENTITY, c::BAD_VALUE),
            (StatusCode::UNPROCESSABLE_ENTITY, c::CONSTRAINT),
            (StatusCode::CONFLICT, c::UNIQUE),
        ];
        for (status, code) in never {
            assert_eq!(judge(status, code), "never", "{code} {status}");
        }
        // A delete job's reliance: the page waits for the job, jittered, never a spent attempt.
        assert_eq!(judge(StatusCode::CONFLICT, c::RELIED), "later");
    }

    /// Whatever the database answers with a time to try again, a job tries again (#993): the same
    /// rule as a client's `Retry-After`, whatever code the answer carries.
    #[test]
    fn what_a_client_may_retry_a_job_retries() {
        let query = |state: &str| zn_sql::DbError::Query {
            sqlstate: Some(state.to_owned()),
            constraint: None,
            message: "x".to_owned(),
        };
        let judge = |e: &zn_sql::DbError| match failure(&ApiError::db(e)) {
            Failure::Retry(_) => "retry",
            Failure::Never(_) => "never",
            Failure::Later(_) => "later",
        };
        for state in ["55P03", "40P01", "40001", "57014"] {
            assert_eq!(judge(&query(state)), "retry", "{state}");
        }
        let busy = zn_sql::DbError::Busy {
            lane: zn_sql::Lane::Write,
            waited_ms: 1,
        };
        assert_eq!(judge(&busy), "retry");
        // A delete job's reliance carries one too and still waits, no attempt spent.
        let mut relied = ApiError::new(StatusCode::CONFLICT, crate::error::code::RELIED, "x");
        relied.retry_after = Some(Duration::from_secs(1));
        assert!(matches!(failure(&relied), Failure::Later(_)));
    }

    #[test]
    fn without_modules_only_the_sweep_is_scheduled() {
        let all = schedules(&Registry::default()).map_err(|e| e.to_string());
        let names = all.map(|a| a.iter().map(|s| s.name.clone()).collect::<Vec<_>>());
        assert_eq!(names, Ok(vec![zn_jobs::SWEEP_SCHEDULE.to_owned()]));
    }

    #[test]
    fn a_caller_check_refusal_is_never_retried_and_names_its_check_and_op() {
        let refused = |member: Option<serde_json::Value>| {
            let mut e = ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                crate::error::code::CALLER_CHECK,
                "Only your companies",
            );
            e.extra = member.map(|m| Box::new(("caller_check", m)));
            match failure(&e) {
                Failure::Never(m) => m,
                Failure::Retry(m) => panic!("retried: {m}"),
                Failure::Later(_) => panic!("put off"),
            }
        };
        let member = serde_json::json!({ "model": "sales:deal", "check": "own", "op": 2 });
        assert_eq!(
            refused(Some(member)),
            "ZN-H950: Only your companies (check sales:deal/own, op 2)"
        );
        let no_op = serde_json::json!({ "model": "sales:deal", "check": "own" });
        assert_eq!(
            refused(Some(no_op)),
            "ZN-H950: Only your companies (check sales:deal/own)"
        );
        assert_eq!(refused(None), "ZN-H950: Only your companies");
    }

    // ── a job page a delete job's reliance refused (#833) ──

    #[test]
    fn a_relied_page_waits_jittered_until_its_give_up() {
        use crate::error::code as c;
        let relied = ApiError::new(StatusCode::CONFLICT, c::RELIED, "relied");
        let day = Duration::from_hours(24);
        for _ in 0..200 {
            let Failure::Later(wait) = judged(&relied, Duration::from_secs(1), day) else {
                panic!("a relied page waits");
            };
            assert!(
                (RELIED_WAIT_MIN..=RELIED_WAIT_MIN + RELIED_WAIT_SPREAD).contains(&wait),
                "{wait:?}"
            );
        }
        // Just before the give-up it still waits; at it the page is buried, saying why.
        let before = day.checked_sub(Duration::from_secs(1)).unwrap_or_default();
        assert!(matches!(judged(&relied, before, day), Failure::Later(_)));
        match judged(&relied, day, day) {
            Failure::Never(m) => assert_eq!(
                m,
                "ZN-H446: relied (still refused 24 h after the job was enqueued, \
                 ZN_JOBS_RELIED_GIVE_UP_H)"
            ),
            other => panic!("buried at the give-up, not {other:?}"),
        }
        // Any other failure is judged as before, whatever the job's age.
        let version = ApiError::new(StatusCode::CONFLICT, c::VERSION, "x");
        assert!(matches!(judged(&version, day, day), Failure::Retry(_)));
    }
}

// ── a suspended tenant's parked jobs made due again (#753; decisions 2.3 "Parked jobs of a suspended
// tenant") ──

/// The unpark side of parked jobs in the serving process: a [`zn_jobs::Unparker`] driven by the
/// reads of the suspended tenants ([`crate::suspended`]). Each round diffs the view against the one
/// the last round saw, so a tenant admitted again is unparked at the next read (the edge), and the
/// unparker's full pass catches what no round saw (a restart, a tenant parked again by a worker
/// whose view was older). Nothing is unparked on a stale view.
#[derive(Debug)]
pub struct Unparking {
    unparker: zn_jobs::Unparker,
    /// The view the last round saw.
    seen: std::sync::Arc<crate::suspended::Suspended>,
}

impl Unparking {
    /// Rounds of `unparker` from the view of `state` now.
    #[must_use]
    pub fn new(unparker: zn_jobs::Unparker, state: &AppState) -> Self {
        Self {
            unparker,
            seen: state.suspended(),
        }
    }

    /// One round after a read of the suspended tenants ([`zn_jobs::Unparker::round`]): the tenants
    /// the view left out since the last round, the view itself as the suspended set. `None`, and
    /// nothing sent, while the view is stale: the tenants left out wait for the next fresh read.
    ///
    /// # Errors
    /// As [`zn_jobs::Unparker::round`]: the tenants not done stay pending for the next round.
    pub async fn round(
        &mut self,
        state: &AppState,
    ) -> Option<Result<zn_jobs::Unparked, zn_jobs::JobsError>> {
        if state.suspended_watch().stale() {
            return None;
        }
        let now = state.suspended();
        let resumed = self.seen.left(&now);
        // The unparker keeps them pending whatever the round does, so the view moves on.
        self.seen = std::sync::Arc::clone(&now);
        let suspended = |t: TenantId| now.contains(t);
        Some(
            self.unparker
                .round(&resumed, suspended, std::time::Instant::now())
                .await,
        )
    }

    /// Tenants still pending.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.unparker.pending()
    }
}

/// Runs `unparking` after each read of the suspended tenants that succeeded
/// ([`AppState::suspended_read`]) until aborted; a failed round is logged and the next one tries
/// again. Each round is bounded (`ZN_JOBS_UNPARK_PAGES` pages, each three statements in one round trip
/// within `ZN_JOBS_VISIT_MS`).
#[must_use]
pub fn unpark(mut unparking: Unparking, state: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            state.suspended_read().notified().await;
            match unparking.round(&state).await {
                None => tracing::debug!(
                    code = crate::error::code::SUSPENDED_UNREAD,
                    "no parked job made ready: the suspended tenants could not be read"
                ),
                Some(Err(e)) => tracing::warn!(
                    code = e.code(),
                    error = %e,
                    "parked jobs were not all made ready; the next round goes on"
                ),
                Some(Ok(done)) if done.jobs > 0 => tracing::info!(
                    jobs = done.jobs,
                    pages = done.pages,
                    pending = done.pending,
                    "parked jobs of tenants no longer suspended made ready"
                ),
                Some(Ok(_)) => {}
            }
        }
    })
}

/// The unparker of `worker`'s parked jobs with `config`, none without a worker.
///
/// # Errors
/// [`StartError::Jobs`] with `ZN-J747` or `ZN-J748` for a setting outside its range.
pub fn unparker(
    worker: Option<&zn_jobs::Worker>,
    config: zn_jobs::UnparkConfig,
) -> Result<Option<zn_jobs::Unparker>, StartError> {
    worker
        .map(|w| zn_jobs::Unparker::new(w.clone(), config))
        .transpose()
        .map_err(|e| StartError::Jobs(e.to_string()))
}

// ── a job page a delete job's reliance refused | #833 step 4, docs/decisions.md 2.2 part 3b ──

/// `ZN_JOBS_RELIED_GIVE_UP_H`'s default: a day. A job in `blocked` waits for an outside referrer and
/// can last that long; a page still refused past it is buried, so no page waits without bound.
pub const RELIED_GIVE_UP: Duration = Duration::from_hours(24);

/// The longest `ZN_JOBS_RELIED_GIVE_UP_H`: 30 days, the dead letter list's default keep.
pub const MAX_RELIED_GIVE_UP: Duration = Duration::from_hours(720);

/// The shortest wait of a page a delete job's reliance refused: a job runs for seconds to minutes.
const RELIED_WAIT_MIN: Duration = Duration::from_secs(15);

/// The spread added to [`RELIED_WAIT_MIN`] (full jitter), so pages refused by one job do not all
/// come back together.
const RELIED_WAIT_SPREAD: Duration = Duration::from_secs(30);

/// The wait of a page a delete job's reliance refused: 15 to 45 s.
fn relied_wait() -> Duration {
    RELIED_WAIT_MIN + zn_sql::db::jitter(RELIED_WAIT_SPREAD)
}

/// [`failure`] of a job `age` old: a page a delete job's reliance refused waits ([`Failure::Later`],
/// its attempt given back) until `give_up` after its enqueue, then is buried with the reason.
fn judged(e: &ApiError, age: Duration, give_up: Duration) -> Failure {
    match failure(e) {
        Failure::Later(_) if age >= give_up => Failure::Never(format!(
            "{}: {} (still refused {} h after the job was enqueued, ZN_JOBS_RELIED_GIVE_UP_H)",
            e.code,
            e.message,
            give_up.as_secs() / 3600
        )),
        judged => judged,
    }
}
