//! What the worker's jobs did, per kind (CLAUDE.md rule 20; docs/decisions.md section 8 "Job and
//! sandbox metrics"): how each leased job ended, its retries, its run time, its wait from due to
//! lease, the module logic time (engine run and queue wait) of the jobs that called logic, the
//! running jobs buried for a lease that ran out, the jobs buried for a kind no worker ran within the
//! grace, the listed tenants skipped after a visit that found nothing, and the queue's depth as last
//! read.
//!
//! The label `kind` is a closed set fixed when the worker is built: the kinds it has handlers for
//! (the framework's `zn.*` kinds first, then the rest by name), at most [`crate::Config::metric_kinds`]
//! of them (`ZN_JOBS_METRIC_KINDS`, [`DEFAULT_METRIC_KINDS`], 1 to [`MAX_METRIC_KINDS`]), then
//! [`OTHER_KIND`] for every kind past them. The worker leases only the kinds it handles, so the set
//! grows with the installed schedules and effect kinds, never with tenants, jobs or data; at the
//! maximum the families hold 65 x 68 series (under `zn_obs::MAX_SERIES`). No tenant id is a label:
//! the per-tenant view is the job's database counts, which its scope (`zn_obs::Channel::Job`) adds
//! to the process's per-channel counters.
//!
//! The families live in a registry of the worker's own ([`zn_obs::Source::registry`]), since their
//! label values exist only once the worker does. Recording is index arithmetic and relaxed atomic
//! adds on cells allocated at start: one hash lookup of the kind per job, no lock, no allocation.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use zn_obs::{Counter, Family, Finished, Gauge, Histogram, Label, Registry, RegistryLimits, Unit};
use zn_sql::across::QueueDepth;

use crate::job::FRAMEWORK_KINDS;
use crate::worker::{Admit, Outcome};

/// Kinds labelled by name by default (`ZN_JOBS_METRIC_KINDS`).
pub const DEFAULT_METRIC_KINDS: u32 = 32;
/// The most kinds labelled by name: with [`OTHER_KIND`], 65 kinds of 66 series each fit under
/// `zn_obs::MAX_SERIES` with room for the queue depth.
pub const MAX_METRIC_KINDS: u32 = 64;
/// The kind label of every kind past the ones labelled by name.
pub const OTHER_KIND: &str = "other";

/// How a leased job ended (the label `outcome`): [`Outcome`]'s variants, then `cut` for a job
/// stopped at shutdown after the grace and released.
pub const OUTCOMES: &[&str] = &[
    "done",
    "retried",
    "buried",
    "lease_lost",
    "abandoned",
    "later",
    "cut",
];
const CUT: usize = 6;

/// The queue counts of [`QueueDepth`] (the label `state`).
const STATES: &[&str] = &["ready", "running", "tenants_ready"];
const DEPTH_READS: &[&str] = &["ok", "failed"];
/// The label values of [`Failure`], in its order.
const FAILURES: &[&str] = &[
    "visit_timed_out",
    "due_listing",
    "tick",
    "release_at_shutdown",
    "record",
    "visit_failed",
    "unpark",
];

/// Why a firing was put off ([`Metrics::deferred`]).
const DEFERRALS: &[&str] = &["stale", "released"];

/// Bounds of a job's run time, in seconds (a lease is five minutes by default).
const RUN_SECONDS: &[f64] = &[
    0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0, 30.0, 60.0, 300.0,
];
/// Bounds of a job's wait from due to lease, in seconds (a poll is a second by default).
const WAIT_SECONDS: &[f64] = &[
    0.01, 0.1, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 300.0, 900.0, 3600.0,
];
/// Bounds of a job's module logic time, in seconds.
const SANDBOX_SECONDS: &[f64] = &[
    0.0001, 0.0005, 0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0,
];

const JOBS: Family = Family {
    name: "zn_jobs_total",
    help: "Leased jobs by kind and how they ended (done; retried: failed, ready again after its \
           backoff; buried: failed for good or could not run, dead; lease_lost: the lease was no \
           longer this worker's, its work rolled back; abandoned: a panic or a queue write that \
           failed, left to its lease; later: an effect job waiting without spending an attempt; \
           cut: stopped at shutdown after the grace and given back).",
};
const RETRIES: Family = Family {
    name: "zn_job_retries_total",
    help: "Leased jobs on their second or later attempt, by kind.",
};
const RUN: Family = Family {
    name: "zn_job_run_seconds",
    help: "Time from a job's lease to its outcome, by kind.",
};
const WAIT: Family = Family {
    name: "zn_job_queue_wait_seconds",
    help: "Time from a job being due (its run_at, a retry's backoff included) to its lease, by kind.",
};
const SANDBOX: Family = Family {
    name: "zn_job_sandbox_seconds",
    help: "Module logic run time of one job, on the engine threads, by kind (jobs that called logic).",
};
const SANDBOX_WAIT: Family = Family {
    name: "zn_job_sandbox_wait_seconds",
    help: "Time one job's module logic calls waited in the engine threads' queues, by kind (jobs that \
           called logic).",
};
const EXPIRED: Family = Family {
    name: "zn_jobs_expired_total",
    help: "Running jobs buried by a visit because their lease ran out on their last attempt (ZN-J704).",
};
const DEPTH: Family = Family {
    name: "zn_job_queue",
    help: "The job queue across tenants as last read (ready and running jobs, tenants holding a \
           ready job), each counted up to zn_job_queue_cap.",
};
const DEPTH_CAPPED: Family = Family {
    name: "zn_job_queue_capped",
    help: "1 when the count reached zn_job_queue_cap at the last read (there may be more).",
};
const DEPTH_CAP: Family = Family {
    name: "zn_job_queue_cap",
    help: "How far each queue count goes (ZN_JOBS_DEPTH_CAP).",
};
const DEPTH_READ: Family = Family {
    name: "zn_job_queue_reads_total",
    help: "Reads of the queue depth, by outcome.",
};
const UNHANDLED: Family = Family {
    name: "zn_jobs_unhandled_total",
    help: "Jobs buried by a visit because no worker ran their kind within the grace \
           (ZN_JOBS_UNHANDLED_GRACE_H, ZN-J820).",
};
const SKIPPED: Family = Family {
    name: "zn_jobs_visits_skipped_total",
    help: "Listed tenants the worker did not visit because their last visits found nothing it \
           could lease, bury or tick (jobs of kinds it does not run, or rows other workers hold): \
           skipped a poll, doubled per such visit up to ZN_JOBS_BARREN_MAX_MS, or to the first \
           burial of jobs no worker here runs (#776).",
};
const BARREN: Family = Family {
    name: "zn_jobs_barren_tenants",
    help: "Tenants the worker keeps a skip for (listed tenants whose visits found nothing it runs), \
           as last set.",
};
const BACKED_OFF: Family = Family {
    name: "zn_jobs_barren_backed_off",
    help: "Of zn_jobs_barren_tenants, those whose skip had not ended at the last walk of the skips \
           (at most once a poll).",
};
const RELISTS: Family = Family {
    name: "zn_jobs_relists_total",
    help: "Due listings made at once after a full page of skipped tenants (ZN_JOBS_RELIST_MAX).",
};
const FAILED: Family = Family {
    name: "zn_jobs_failures_total",
    help: "Failures the worker logs and goes on past, by kind: a visit step past the visit bound \
           (ZN-J709), a due listing that failed or timed out (ZN-J718), a schedule tick that failed, \
           jobs cut at shutdown not given back (ZN-J710), an effect job's outcomes not recorded \
           (ZN-J714), a visit whose lease or commit failed, and a listing or a page that should have \
           made a reactivated tenant's parked jobs ready.",
};
const OWED: Family = Family {
    name: "zn_jobs_owed_ticks",
    help: "Tenants owed a schedule tick (listed with a due schedule while at their share), as last \
           set after a round.",
};
const RELIST_CAPPED: Family = Family {
    name: "zn_jobs_relist_capped_total",
    help: "Full pages of skipped tenants not listed again because ZN_JOBS_RELIST_MAX was spent for \
           the poll: when it grows, the cap is low for the tenants skipped.",
};

const PARKED: Family = Family {
    name: "zn_jobs_parked_total",
    help: "Jobs a visit set aside because their tenant is suspended (#753): out of the due listing \
           until the tenant is admitted again.",
};
const UNPARKED: Family = Family {
    name: "zn_jobs_unparked_total",
    help: "Parked jobs made ready again because their tenant is no longer suspended (#753).",
};
const PARKED_TENANTS: Family = Family {
    name: "zn_jobs_parked_tenants",
    help: "Tenants holding parked jobs, as of the last full pass (ZN_JOBS_UNPARK_PASS_S), suspended \
           ones and those still to unpark alike.",
};
const DEFERRED: Family = Family {
    name: "zn_jobs_firings_deferred_total",
    help: "Schedule firings put off for half a minute to a minute instead of missed (#994), by why: \
           stale (this worker's view of the suspended or the held tenants could not be read) or \
           released (the view still held a tenant whose hold had ended). A growing stale says the \
           view's reads fail.",
};
const BULK_PAGES: Family = Family {
    name: "zn_job_bulk_pages_total",
    help: "Pages a bulk job committed (each in its own transaction inside one lease), by kind.",
};
const BULK_YIELDS: Family = Family {
    name: "zn_job_bulk_yields_total",
    help: "Runs of a bulk job that gave the job back at a page boundary, its slice spent \
           (ZN_BULK_RUN_S, or too little of it left for its longest page), its pause long enough \
           to free the slot (ZN_BULK_PAUSE_MS), the worker stopping or the tenant no longer \
           admitted, by kind.",
};

/// The label sets of one list of kinds, made once per process and kept (label values are
/// `&'static str`): as many as there are different kind lists, once in a serving process.
struct Labels {
    kind: [Label; 1],
    kind_outcome: [Label; 2],
}

const OUTCOME: Label = Label {
    name: "outcome",
    values: OUTCOMES,
};
const STATE: Label = Label {
    name: "state",
    values: STATES,
};
const READ: Label = Label {
    name: "outcome",
    values: DEPTH_READS,
};
const FAILURE: Label = Label {
    name: "failure",
    values: FAILURES,
};
const REASON: Label = Label {
    name: "reason",
    values: DEFERRALS,
};

/// The labels of `values`, made the first time this process sees that list.
fn labels(values: &[String]) -> &'static Labels {
    static SEEN: OnceLock<Mutex<HashMap<Vec<String>, &'static Labels>>> = OnceLock::new();
    let mut seen = SEEN
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(found) = seen.get(values) {
        return found;
    }
    let names: Vec<&'static str> = values
        .iter()
        .map(|v| -> &'static str { Box::leak(v.clone().into_boxed_str()) })
        .collect();
    let names: &'static [&'static str] = Box::leak(names.into_boxed_slice());
    let kind = Label {
        name: "kind",
        values: names,
    };
    let made: &'static Labels = Box::leak(Box::new(Labels {
        kind: [kind],
        kind_outcome: [kind, OUTCOME],
    }));
    seen.insert(values.to_vec(), made);
    made
}

/// The kinds labelled by name: `kinds` with the framework's first, then by name, at most `cap`,
/// then [`OTHER_KIND`].
#[must_use]
pub fn labelled(mut kinds: Vec<String>, cap: u32) -> Vec<String> {
    kinds.sort_by(|a, b| {
        let key = |k: &String| (!k.starts_with(FRAMEWORK_KINDS), k.clone());
        key(a).cmp(&key(b))
    });
    kinds.dedup();
    kinds.retain(|k| k != OTHER_KIND);
    kinds.truncate(usize::try_from(cap).unwrap_or(usize::MAX));
    kinds.push(OTHER_KIND.to_owned());
    kinds
}

/// The index of `o` in [`OUTCOMES`].
fn outcome_index(o: Outcome) -> usize {
    match o {
        Outcome::Done => 0,
        Outcome::Retried => 1,
        Outcome::Buried => 2,
        Outcome::LeaseLost => 3,
        Outcome::Abandoned => 4,
        Outcome::Later => 5,
    }
}

/// Keeps a registered family, or logs why it was refused (`ZN-V902`) and goes on without it.
fn kept<T>(registered: Result<T, zn_obs::ObsError>) -> Option<T> {
    registered
        .map_err(|e| tracing::error!(code = e.code(), "{e}"))
        .ok()
}

/// The worker's families and the kind each label index stands for.
pub(crate) struct Metrics {
    pub(crate) registry: Registry,
    /// Kind to its label index; a kind not here is [`Metrics::other`].
    index: HashMap<String, usize>,
    other: usize,
    jobs: Option<Counter>,
    retries: Option<Counter>,
    run: Option<Histogram>,
    wait: Option<Histogram>,
    sandbox: Option<Histogram>,
    sandbox_wait: Option<Histogram>,
    expired: Option<Counter>,
    depth: Option<Gauge>,
    depth_capped: Option<Gauge>,
    depth_cap: Option<Gauge>,
    depth_reads: Option<Counter>,
    unhandled: Option<Counter>,
    skipped: Option<Counter>,
    barren: Option<Gauge>,
    backed_off: Option<Gauge>,
    relists: Option<Counter>,
    relist_capped: Option<Counter>,
    failures: Option<Counter>,
    owed: Option<Gauge>,
    parked: Option<Counter>,
    unparked: Option<Counter>,
    parked_tenants: Option<Gauge>,
    deferred: Option<Counter>,
    bulk_pages: Option<Counter>,
    bulk_yields: Option<Counter>,
}

/// A failure the worker logs and goes on past (#665), the label of `zn_jobs_failures_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// `ZN-J709`: a visit step (a lease, a writer slot) passed the visit bound.
    VisitTimedOut,
    /// `ZN-J718`: the due listing failed or timed out.
    DueListing,
    /// A schedule tick failed or timed out, at a visit or when owed.
    Tick,
    /// `ZN-J710`: jobs cut at shutdown were not given back.
    ReleaseAtShutdown,
    /// `ZN-J714`: an effect job's outcomes could not be recorded.
    Record,
    /// A visit's lease or its commit failed (a database error, "job visit failed"; #772).
    VisitFailed,
    /// An unpark round's full pass failed, or one of its pages (each counted once; #825).
    Unpark,
}

impl Metrics {
    /// The families for the handled `kinds`, at most `cap` of them by name.
    pub(crate) fn new(kinds: Vec<String>, cap: u32) -> Self {
        let names = labelled(kinds, cap);
        let other = names.len() - 1;
        let index = names
            .iter()
            .take(other)
            .enumerate()
            .map(|(i, k)| (k.clone(), i))
            .collect();
        let l = labels(&names);
        let registry = Registry::new(RegistryLimits::default());
        let seconds =
            |family, bounds| kept(registry.histogram(family, &l.kind, bounds, Unit::Seconds));
        Self {
            jobs: kept(registry.counter(JOBS, &l.kind_outcome)),
            retries: kept(registry.counter(RETRIES, &l.kind)),
            run: seconds(RUN, RUN_SECONDS),
            wait: seconds(WAIT, WAIT_SECONDS),
            sandbox: seconds(SANDBOX, SANDBOX_SECONDS),
            sandbox_wait: seconds(SANDBOX_WAIT, SANDBOX_SECONDS),
            expired: kept(registry.counter(EXPIRED, &[])),
            depth: kept(registry.gauge(DEPTH, &[STATE])),
            depth_capped: kept(registry.gauge(DEPTH_CAPPED, &[STATE])),
            depth_cap: kept(registry.gauge(DEPTH_CAP, &[])),
            depth_reads: kept(registry.counter(DEPTH_READ, &[READ])),
            unhandled: kept(registry.counter(UNHANDLED, &[])),
            skipped: kept(registry.counter(SKIPPED, &[])),
            barren: kept(registry.gauge(BARREN, &[])),
            backed_off: kept(registry.gauge(BACKED_OFF, &[])),
            relists: kept(registry.counter(RELISTS, &[])),
            relist_capped: kept(registry.counter(RELIST_CAPPED, &[])),
            failures: kept(registry.counter(FAILED, &[FAILURE])),
            owed: kept(registry.gauge(OWED, &[])),
            parked: kept(registry.counter(PARKED, &[])),
            unparked: kept(registry.counter(UNPARKED, &[])),
            parked_tenants: kept(registry.gauge(PARKED_TENANTS, &[])),
            deferred: kept(registry.counter(DEFERRED, &[REASON])),
            bulk_pages: kept(registry.counter(BULK_PAGES, &l.kind)),
            bulk_yields: kept(registry.counter(BULK_YIELDS, &l.kind)),
            registry,
            index,
            other,
        }
    }

    /// The label index of `kind`: its own, or `other`.
    pub(crate) fn kind(&self, kind: &str) -> usize {
        self.index.get(kind).copied().unwrap_or(self.other)
    }

    /// A job of label `kind` was leased `waited` after it was due, on a later attempt when `retry`.
    pub(crate) fn leased(&self, kind: usize, waited: Duration, retry: bool) {
        if let Some(w) = &self.wait {
            w.observe_duration(&[kind], waited);
        }
        if retry && let Some(r) = &self.retries {
            r.add(&[kind], 1);
        }
    }

    /// A job of label `kind` ended as `outcome`; `done` is its scope (its time and logic calls).
    pub(crate) fn ended(&self, kind: usize, outcome: Outcome, done: &Finished) {
        if let Some(j) = &self.jobs {
            j.add(&[kind, outcome_index(outcome)], 1);
        }
        if let Some(r) = &self.run {
            r.observe_duration(&[kind], done.elapsed);
        }
        let s = done.sandbox;
        if s.calls > 0 {
            if let Some(h) = &self.sandbox {
                h.observe_duration(&[kind], s.ran);
            }
            if let Some(h) = &self.sandbox_wait {
                h.observe_duration(&[kind], s.waited);
            }
        }
    }

    /// A job of label `kind` was cut at shutdown.
    pub(crate) fn cut(&self, kind: usize) {
        if let Some(j) = &self.jobs {
            j.add(&[kind, CUT], 1);
        }
    }

    /// A visit buried `n` running jobs whose lease ran out on their last attempt.
    pub(crate) fn expired(&self, n: u64) {
        if n > 0
            && let Some(e) = &self.expired
        {
            e.add(&[], n);
        }
    }

    /// The queue depth read with `cap`, or a failed read (the last counts stay).
    pub(crate) fn depth(&self, read: Option<&QueueDepth>, cap: u32) {
        if let Some(c) = &self.depth_cap {
            c.set(&[], i64::from(cap));
        }
        if let Some(r) = &self.depth_reads {
            r.add(&[usize::from(read.is_none())], 1);
        }
        let Some(d) = read else {
            return;
        };
        for (i, counted) in [d.ready, d.running, d.tenants].iter().enumerate() {
            if let Some(g) = &self.depth {
                g.set(&[i], counted.n);
            }
            if let Some(g) = &self.depth_capped {
                g.set(&[i], i64::from(counted.capped));
            }
        }
    }

    // ── jobs no worker ran and skipped visits | lease kinds (#598) ──

    /// A visit buried `n` jobs of a kind no worker ran within the grace.
    pub(crate) fn unhandled(&self, n: u64) {
        if n > 0
            && let Some(c) = &self.unhandled
        {
            c.add(&[], n);
        }
    }

    /// The loop skipped a listed tenant whose last visit found nothing.
    pub(crate) fn skipped(&self) {
        if let Some(c) = &self.skipped {
            c.add(&[], 1);
        }
    }

    // ── the barren skips and the relist | #733 ──

    /// The worker keeps `n` skips.
    pub(crate) fn barren(&self, n: usize) {
        if let Some(g) = &self.barren {
            g.set(&[], i64::try_from(n).unwrap_or(i64::MAX));
        }
    }

    /// `n` skips had not ended at the last walk of the skips.
    pub(crate) fn backed_off(&self, n: usize) {
        if let Some(g) = &self.backed_off {
            g.set(&[], i64::try_from(n).unwrap_or(i64::MAX));
        }
    }

    /// The loop listed again at once after a full page of skipped tenants.
    pub(crate) fn relisted(&self) {
        if let Some(c) = &self.relists {
            c.add(&[], 1);
        }
    }

    /// A full page of skipped tenants was not listed again: the poll's relist budget was spent.
    pub(crate) fn relist_capped(&self) {
        if let Some(c) = &self.relist_capped {
            c.add(&[], 1);
        }
    }

    // ── failures logged and gone past, owed ticks | #665 ──

    /// The worker logged `failure` and went on.
    pub(crate) fn failed(&self, failure: Failure) {
        if let Some(c) = &self.failures {
            c.add(&[failure as usize], 1);
        }
    }

    /// `n` tenants are owed a tick.
    pub(crate) fn owed(&self, n: usize) {
        if let Some(g) = &self.owed {
            g.set(&[], i64::try_from(n).unwrap_or(i64::MAX));
        }
    }

    // ── a suspended tenant's jobs set aside | parked jobs (#753) ──

    /// A visit parked `n` jobs of a suspended tenant.
    pub(crate) fn parked(&self, n: u64) {
        if n > 0
            && let Some(c) = &self.parked
        {
            c.add(&[], n);
        }
    }

    /// An unpark page made `n` jobs ready again.
    pub(crate) fn unparked(&self, n: u64) {
        if n > 0
            && let Some(c) = &self.unparked
        {
            c.add(&[], n);
        }
    }

    /// A full pass listed `n` tenants holding parked jobs.
    pub(crate) fn parked_tenants(&self, n: usize) {
        if let Some(g) = &self.parked_tenants {
            g.set(&[], i64::try_from(n).unwrap_or(i64::MAX));
        }
    }

    // ── firings put off (#994) ──

    /// A tick under `admit` put `n` firings off: on a stale view ([`Admit::Unknown`]), else on one
    /// that still held a released tenant.
    pub(crate) fn deferred(&self, admit: Admit, n: u32) {
        if n > 0
            && let Some(c) = &self.deferred
        {
            c.add(&[usize::from(admit != Admit::Unknown)], u64::from(n));
        }
    }

    // ── bulk jobs (#833 step 5a) ──

    /// A bulk job of label `kind` committed a page.
    pub(crate) fn bulk_page(&self, kind: usize) {
        if let Some(c) = &self.bulk_pages {
            c.add(&[kind], 1);
        }
    }

    /// A bulk job of label `kind` gave the job back at a page boundary.
    pub(crate) fn bulk_yield(&self, kind: usize) {
        if let Some(c) = &self.bulk_yields {
            c.add(&[kind], 1);
        }
    }
}

/// `ZN-J721` unless `n` kinds labelled by name is 1 to [`MAX_METRIC_KINDS`].
///
/// # Errors
/// `ZN-J721` naming `ZN_JOBS_METRIC_KINDS`, its value and its range.
pub(crate) fn check_kinds(n: u32) -> Result<(), crate::JobsError> {
    if (1..=MAX_METRIC_KINDS).contains(&n) {
        return Ok(());
    }
    Err(crate::JobsError::Poll {
        setting: "ZN_JOBS_METRIC_KINDS",
        value: u64::from(n),
        min: 1,
        max: u64::from(MAX_METRIC_KINDS),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(list: &[&str]) -> Vec<String> {
        list.iter().map(|k| (*k).to_owned()).collect()
    }

    #[test]
    fn framework_kinds_come_first_and_the_rest_past_the_cap_are_other() {
        let all = kinds(&[
            "sales:b", "zn.sweep", "sales:a", "crm:z", "zn.mail", "sales:a",
        ]);
        assert_eq!(
            labelled(all.clone(), 64),
            kinds(&[
                "zn.mail", "zn.sweep", "crm:z", "sales:a", "sales:b", "other"
            ])
        );
        assert_eq!(
            labelled(all, 3),
            kinds(&["zn.mail", "zn.sweep", "crm:z", "other"])
        );
        assert_eq!(labelled(Vec::new(), 8), kinds(&["other"]));
        // A kind literally named like the bucket never doubles it.
        assert_eq!(
            labelled(kinds(&["other", "a:b"]), 8),
            kinds(&["a:b", "other"])
        );
    }

    #[test]
    fn the_kind_cap_is_checked_at_its_limits() {
        assert!(check_kinds(1).is_ok() && check_kinds(MAX_METRIC_KINDS).is_ok());
        for n in [0, MAX_METRIC_KINDS + 1] {
            let e = check_kinds(n).map_err(|e| e.to_string());
            assert!(
                e.as_ref()
                    .is_err_and(|e| e.starts_with("ZN-J721: ZN_JOBS_METRIC_KINDS ")),
                "{n}: {e:?}"
            );
        }
    }

    #[test]
    fn the_same_kinds_share_their_labels_and_others_get_their_own() {
        let a = labels(&kinds(&["zn.sweep", "other"]));
        let b = labels(&kinds(&["zn.sweep", "other"]));
        assert!(std::ptr::eq(a, b));
        let c = labels(&kinds(&["zn.sweep", "x:y", "other"]));
        assert!(!std::ptr::eq(a, c));
        assert_eq!(c.kind_outcome[1].values, OUTCOMES);
    }

    #[test]
    fn at_the_maximum_every_family_fits_the_series_limit() {
        let many: Vec<String> = (0..200).map(|i| format!("m:k{i:03}")).collect();
        let m = Metrics::new(many, MAX_METRIC_KINDS);
        assert!(m.jobs.is_some() && m.run.is_some() && m.sandbox_wait.is_some());
        assert!(m.depth.is_some() && m.depth_reads.is_some());
        assert!(
            m.registry.series() <= zn_obs::MAX_SERIES,
            "{}",
            m.registry.series()
        );
        assert_eq!(m.kind("m:k000"), 0);
        assert_eq!(m.kind("m:k063"), 63);
        assert_eq!(m.kind("m:k064"), 64, "past the cap: other");
        assert_eq!(m.kind("nobody"), 64);
    }

    fn rendered(m: &Metrics) -> String {
        let mut out = String::new();
        zn_obs::text::render(&m.registry, &[], &mut out);
        out
    }

    #[tokio::test]
    async fn logic_time_cuts_and_expiries_land_in_their_series() {
        let m = Metrics::new(kinds(&["zn.sweep", "a:b"]), 8);
        let sweep = m.kind("zn.sweep");
        let begin = zn_obs::Begin::new(zn_obs::Channel::Job);
        // A job that called logic twice, and one that called none.
        let ((), with) = zn_obs::scope(begin, async {
            zn_obs::sandbox(Duration::from_millis(2), Duration::from_millis(30));
            zn_obs::sandbox(Duration::from_millis(1), Duration::from_millis(20));
        })
        .await;
        m.ended(sweep, Outcome::Done, &with);
        let ((), without) = zn_obs::scope(begin, async {}).await;
        m.ended(m.kind("a:b"), Outcome::Abandoned, &without);
        m.cut(m.kind("a:b"));
        m.expired(0);
        m.expired(3);
        m.unhandled(0);
        m.unhandled(2);
        m.skipped();
        m.barren(250);
        m.backed_off(7);
        m.relisted();
        m.relisted();
        m.relist_capped();
        for f in [
            Failure::VisitTimedOut,
            Failure::DueListing,
            Failure::DueListing,
            Failure::Tick,
            Failure::ReleaseAtShutdown,
            Failure::Record,
            Failure::VisitFailed,
            Failure::Unpark,
        ] {
            m.failed(f);
        }
        m.owed(3);
        m.parked(0);
        m.parked(5);
        m.unparked(0);
        m.unparked(4);
        m.parked_tenants(2);
        m.deferred(Admit::Unknown, 3);
        m.deferred(Admit::Held, 0);
        m.deferred(Admit::Held, 1);
        m.leased(m.kind("unknown:kind"), Duration::from_secs(4), true);
        let text = rendered(&m);
        for line in [
            "zn_job_sandbox_seconds_count{kind=\"zn.sweep\"} 1\n",
            "zn_job_sandbox_seconds_sum{kind=\"zn.sweep\"} 0.05\n",
            "zn_job_sandbox_wait_seconds_sum{kind=\"zn.sweep\"} 0.003\n",
            "zn_job_sandbox_seconds_count{kind=\"a:b\"} 0\n",
            "zn_job_run_seconds_count{kind=\"a:b\"} 1\n",
            "zn_jobs_total{kind=\"a:b\",outcome=\"abandoned\"} 1\n",
            "zn_jobs_total{kind=\"a:b\",outcome=\"cut\"} 1\n",
            "zn_jobs_total{kind=\"zn.sweep\",outcome=\"done\"} 1\n",
            "zn_jobs_expired_total 3\n",
            "zn_jobs_unhandled_total 2\n",
            "zn_jobs_visits_skipped_total 1\n",
            "zn_jobs_barren_tenants 250\n",
            "zn_jobs_barren_backed_off 7\n",
            "zn_jobs_relists_total 2\n",
            "zn_jobs_relist_capped_total 1\n",
            "zn_jobs_failures_total{failure=\"visit_timed_out\"} 1\n",
            "zn_jobs_failures_total{failure=\"due_listing\"} 2\n",
            "zn_jobs_failures_total{failure=\"tick\"} 1\n",
            "zn_jobs_failures_total{failure=\"release_at_shutdown\"} 1\n",
            "zn_jobs_failures_total{failure=\"record\"} 1\n",
            "zn_jobs_failures_total{failure=\"visit_failed\"} 1\n",
            "zn_jobs_failures_total{failure=\"unpark\"} 1\n",
            "zn_jobs_owed_ticks 3\n",
            "zn_jobs_parked_total 5\n",
            "zn_jobs_unparked_total 4\n",
            "zn_jobs_parked_tenants 2\n",
            "zn_jobs_firings_deferred_total{reason=\"stale\"} 3\n",
            "zn_jobs_firings_deferred_total{reason=\"released\"} 1\n",
            "zn_job_retries_total{kind=\"other\"} 1\n",
            "zn_job_queue_wait_seconds_bucket{kind=\"other\",le=\"5\"} 1\n",
            "zn_job_queue_wait_seconds_bucket{kind=\"other\",le=\"2.5\"} 0\n",
        ] {
            assert!(text.contains(line), "{line} in {text}");
        }
        // Nothing read yet: no depth but the families, at zero.
        assert!(
            text.contains("zn_job_queue_reads_total{outcome=\"ok\"} 0\n"),
            "{text}"
        );
    }

    #[test]
    fn every_outcome_has_its_own_label() {
        let all = [
            Outcome::Done,
            Outcome::Retried,
            Outcome::Buried,
            Outcome::LeaseLost,
            Outcome::Abandoned,
            Outcome::Later,
        ];
        let named: Vec<&str> = all.iter().map(|o| OUTCOMES[outcome_index(*o)]).collect();
        assert_eq!(named, OUTCOMES[..CUT]);
        assert_eq!(OUTCOMES[CUT], "cut");
    }
}
