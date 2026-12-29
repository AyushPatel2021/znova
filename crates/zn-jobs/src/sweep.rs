//! The framework sweep, bounded (docs/decisions.md 2.3 "The session sweep"): a `zn.sweep` job deletes
//! at most one page of each of its parts (spent sessions, spent failed sign-ins, finished jobs past
//! their retention, expired request keys) and revisits one page of dead delete jobs, and when a page came back full it enqueues one follow-up
//! job for the full parts alone, keyed by its own id, committed with it. A backlog (the first run
//! after an outage, a burst of a million jobs) drains job by job, each a short transaction under the
//! tenant's fair share, instead of one long transaction holding row locks.
//!
//! The parts' statements live with their tables (zn-auth's store, zn-sql's queue and request keys);
//! the host's handler runs them through [`Swept`], which counts the pages and enqueues the follow-up.

use std::time::Duration;

use serde_json::{Value as Json, json};
use zn_sql::Tx;

use crate::SWEEP_KIND;
use crate::error::JobsError;
use crate::job::{Job, NewJob, RunAs, enqueue};

/// The part that deletes spent sessions.
pub const SWEEP_SESSIONS: &str = "sessions";
/// The part that deletes spent failed sign-ins.
pub const SWEEP_FAILURES: &str = "failures";
/// The part that deletes finished jobs past their retention.
pub const SWEEP_JOBS: &str = "jobs";
/// The part that deletes expired request keys.
pub const SWEEP_KEYS: &str = "keys";
/// The part that revisits the tenant's delete jobs whose queue job is dead (docs/decisions.md 2.2
/// "Dead queue jobs at the phase move", #934): refuses those before their point of no return and
/// makes the dead queue jobs of refused or finished ones ready again.
pub const SWEEP_CASCADE: &str = "cascade";
/// Every part, in the order a scheduled sweep runs them.
pub const SWEEP_PARTS: [&str; 5] = [
    SWEEP_SESSIONS,
    SWEEP_FAILURES,
    SWEEP_JOBS,
    SWEEP_KEYS,
    SWEEP_CASCADE,
];
/// The payload key of a follow-up: the parts it runs.
pub const PARTS_KEY: &str = "parts";
/// The payload key of a follow-up enqueued before the parts were named (`{"keys": true}`): expired
/// request keys alone. Read so that such a job still queued after an upgrade runs as it meant.
pub const LEGACY_KEYS_ONLY: &str = "keys";

/// How long `done` jobs are kept by default (`ZN_JOBS_KEEP_DONE_H`): a week.
pub const KEEP_DONE: Duration = Duration::from_hours(7 * 24);
/// How long `dead` jobs are kept by default (`ZN_JOBS_KEEP_DEAD_H`): thirty days, a dead letter list
/// an administrator can read.
pub const KEEP_DEAD: Duration = Duration::from_hours(30 * 24);
/// The shortest keep period: a day, since a finished job's row is also what keeps its enqueue
/// idempotency key taken (docs/decisions.md 2.3 "Idempotency keys").
pub const MIN_KEEP: Duration = Duration::from_hours(24);
/// The longest keep period: a year (the queue is history, not an archive; the job log is).
pub const MAX_KEEP: Duration = Duration::from_hours(365 * 24);
/// Rows one page of a part deletes by default (`ZN_JOBS_SWEEP_PAGE`). Finished jobs are read through
/// their index; sessions and failed sign-ins have none for their filter yet and read the tenant's
/// primary key range (#578).
pub const SWEEP_PAGE: u32 = 1_000;
/// The smallest page (`ZN_JOBS_SWEEP_PAGE`): every follow-up leaves a `done` row of its own, so a
/// tiny page could chain for ever on the rows it makes itself.
pub const MIN_SWEEP_PAGE: u32 = 100;
/// The largest page (`ZN_JOBS_SWEEP_PAGE`).
pub const MAX_SWEEP_PAGE: u32 = 10_000;

/// The sweep's settings (rule 18), checked with the worker's (`ZN-J721`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweepConfig {
    /// How long `done` jobs are kept ([`KEEP_DONE`], [`MIN_KEEP`] to [`MAX_KEEP`]).
    pub keep_done: Duration,
    /// How long `dead` jobs are kept ([`KEEP_DEAD`], [`MIN_KEEP`] to [`MAX_KEEP`]).
    pub keep_dead: Duration,
    /// Rows one page of the sessions, failures and jobs parts deletes ([`SWEEP_PAGE`],
    /// [`MIN_SWEEP_PAGE`] to [`MAX_SWEEP_PAGE`]); request keys keep their own batch (`ZN_IDEMPOTENCY_SWEEP_BATCH`).
    pub page: u32,
}

impl Default for SweepConfig {
    fn default() -> Self {
        Self {
            keep_done: KEEP_DONE,
            keep_dead: KEEP_DEAD,
            page: SWEEP_PAGE,
        }
    }
}

/// The parts a sweep job runs: those its payload names (a follow-up), expired request keys alone for
/// a follow-up of the earlier form, else every part (a scheduled run). Names it does not know are
/// left out, so a follow-up written by a later release runs what this one has.
#[must_use]
pub fn sweep_parts(payload: &Json) -> Vec<&'static str> {
    if let Some(named) = payload.get(PARTS_KEY) {
        let named: Vec<&str> = named
            .as_array()
            .map_or_else(Vec::new, |a| a.iter().filter_map(Json::as_str).collect());
        return SWEEP_PARTS
            .into_iter()
            .filter(|p| named.contains(p))
            .collect();
    }
    if payload.get(LEGACY_KEYS_ONLY).and_then(Json::as_bool) == Some(true) {
        return vec![SWEEP_KEYS];
    }
    SWEEP_PARTS.to_vec()
}

/// What one sweep job deleted, part by part, and which parts came back with a full page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Swept {
    deleted: Vec<(&'static str, u64)>,
    full: Vec<&'static str>,
}

impl Swept {
    /// Records one page of `part`: `deleted` rows. `full` when the page read as many rows as it may,
    /// so more may be left (decided by the rows read: a row changed meanwhile is not deleted).
    pub fn page(&mut self, part: &'static str, deleted: u64, full: bool) {
        self.deleted.push((part, deleted));
        if full {
            self.full.push(part);
        }
    }

    /// The rows `part` deleted (0 when it did not run).
    #[must_use]
    pub fn deleted(&self, part: &str) -> u64 {
        self.deleted
            .iter()
            .filter(|(p, _)| *p == part)
            .map(|(_, n)| n)
            .sum()
    }

    /// The parts whose page was full, in run order.
    #[must_use]
    pub fn full(&self) -> &[&'static str] {
        &self.full
    }

    /// Enqueues the follow-up of `job` for the full parts, in `tx`, keyed by the job's id so a
    /// retried attempt never enqueues a second one; nothing when no page was full. Whether there is
    /// one.
    ///
    /// # Errors
    /// As [`enqueue`].
    pub async fn follow_up(&self, tx: &Tx, job: &Job) -> Result<bool, JobsError> {
        if self.full.is_empty() {
            return Ok(false);
        }
        let next = NewJob::new(
            SWEEP_KIND,
            json!({ PARTS_KEY: self.full }),
            RunAs::Framework,
        )
        .key(follow_up_key(job.id));
        enqueue(tx, &next).await?;
        Ok(true)
    }
}

/// The idempotency key of the follow-up of sweep job `id`.
#[must_use]
pub fn follow_up_key(id: i64) -> String {
    format!("{SWEEP_KIND}:more:{id}")
}

/// Deletes one page of the tenant's jobs finished longer ago than `config.keep_done` (`done`) or
/// `config.keep_dead` (`dead`), at most `config.page`, in one statement; how many.
///
/// # Errors
/// `ZN-J701`.
pub async fn purge_page(tx: &Tx, config: &SweepConfig) -> Result<u64, JobsError> {
    let secs = |d: Duration| u32::try_from(d.as_secs()).unwrap_or(u32::MAX);
    Ok(zn_sql::queue::purge(
        tx,
        secs(config.keep_done),
        secs(config.keep_dead),
        config.page,
    )
    .await?)
}

/// `ZN-J721` unless both keep periods are [`MIN_KEEP`] to [`MAX_KEEP`] and the page
/// [`MIN_SWEEP_PAGE`] to [`MAX_SWEEP_PAGE`] rows.
///
/// # Errors
/// `ZN-J721` naming the setting, its value (hours for the keep periods) and its range.
pub(crate) fn check_sweep(config: &SweepConfig) -> Result<(), JobsError> {
    let hours = |d: Duration| d.as_secs() / 3600;
    for (setting, keep) in [
        ("ZN_JOBS_KEEP_DONE_H", config.keep_done),
        ("ZN_JOBS_KEEP_DEAD_H", config.keep_dead),
    ] {
        if !(MIN_KEEP..=MAX_KEEP).contains(&keep) {
            return Err(JobsError::Poll {
                setting,
                value: hours(keep),
                min: hours(MIN_KEEP),
                max: hours(MAX_KEEP),
            });
        }
    }
    let page = u64::from(config.page);
    if !(u64::from(MIN_SWEEP_PAGE)..=u64::from(MAX_SWEEP_PAGE)).contains(&page) {
        return Err(JobsError::Poll {
            setting: "ZN_JOBS_SWEEP_PAGE",
            value: page,
            min: u64::from(MIN_SWEEP_PAGE),
            max: u64::from(MAX_SWEEP_PAGE),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
