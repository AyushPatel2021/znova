//! The delete job's handler (docs/decisions.md 2.2 "The delete job, part 1", #833 step 5b): a
//! `zn_jobs::BulkHandler` of kind `zn.cascade.delete` whose every page is one transaction of the
//! job lane, started with the job read (`Tx::cascade_job`, which locks the job row and polls the
//! fence), then the one step the job's state and cursor ask for:
//!
//! - Edges this release does not hold: the adoption (`Tx::cascade_adopt`), +1 statement on that
//!   path only. No row (Postgres holds other keys than this release expects): the job waits, the
//!   wait counted (`zn_cascade_wrong_release_total`) and logged once a job.
//! - `walking`: the walk, level by level from the roots, one statement per walk edge, until the
//!   page read the lock cap of sources or children or the level ended (a page ends at each level).
//!   A level whose level before stamped nothing ends the generation: while the job's last fence
//!   has not passed (none yet, or one an adoption cut short) it starts the fence; after a passed
//!   one it first lets its escapees go in pages (`Tx::cascade_escape`), then fences again when it
//!   found new members, else waits for the move into `checking`.
//! - `fencing`: while the fence has not passed, the next page after the runner's pause for the
//!   fence's first second, then waits as long as the fence has (to 60 s, jittered); once it
//!   passed, the next generation walks from the roots in the same page. With the cursor `await`,
//!   the move into `checking` (`Tx::phase_entry`, then `Tx::cascade_phase`): the install holding
//!   the tenant's phase (the entry refuses) or another job ahead waits, each counted.
//! - `checking`, `deleting`, `blocked` (steps 6 and 7 are not built): waits 60 s at a time.
//! - `refused` (and `done`, step 7): the clean-up pages, its work rows then its values, at most the
//!   lock cap each; then kept until `ZN_JOBS_KEEP_DONE_H` after its last change, then its row goes
//!   and the queue job is done.
//!
//! The job runs as the framework: every access decision was taken by its starter at the start. No
//! record value is in a log line or an error: ids, states and codes only.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use zn_jobs::{BulkHandler, Failure, Job, Paging, Step};
use zn_sql::cascade::{Clean, Cursor, JobRow, JobState, PhaseMove, Walk, WalkEdge, Walked};
use zn_sql::query::TenantId;
use zn_sql::{DbError, Tx};

use super::edges::{Relied, relied_by_table};
use crate::error::ApiError;
use crate::state::AppState;

/// The fence's first stretch, polled at the runner's pause.
pub const FENCE_FAST: Duration = Duration::from_secs(1);

/// The longest wait of a fence that has not passed, and of a job in a step not built yet.
pub const LONGEST_WAIT: Duration = Duration::from_mins(1);

/// The wait of a job behind another one, or behind the install, or of a release that does not
/// hold the job's foreign keys: at least this, plus as much again at most (full jitter).
pub const BEHIND_WAIT: Duration = Duration::from_secs(5);

/// The operation number the guards name in their verdicts.
const OP: u32 = 0;

/// Most jobs the handler remembers having logged a wrong release for (then it forgets them all).
const LOGGED_MAX: usize = 1_024;

/// What the delete jobs did since the start, for the metrics (`zn_cascade_*`).
#[derive(Debug, Default)]
pub struct Counters {
    walk: AtomicU64,
    escape: AtomicU64,
    fence: AtomicU64,
    phase: AtomicU64,
    clean: AtomicU64,
    generations: AtomicU64,
    joiners: AtomicU64,
    escapees: AtomicU64,
    fence_wait_micros: AtomicU64,
    adoptions: AtomicU64,
    wrong_release: AtomicU64,
    install_waits: AtomicU64,
    ahead_waits: AtomicU64,
    refused_cleared: AtomicU64,
}

/// A copy of [`Counters`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CascadeJobStats {
    /// Pages by step: the walk, the escapee pages, the fence's polls and starts, the phase moves,
    /// the clean-up pages.
    pub walk: u64,
    pub escape: u64,
    pub fence: u64,
    pub phase: u64,
    pub clean: u64,
    /// Generations ended.
    pub generations: u64,
    /// Members a re-walk found new.
    pub joiners: u64,
    /// Rows a re-walk let go.
    pub escapees: u64,
    /// Seconds from a fence's start to its pass, summed.
    pub fence_wait: f64,
    pub adoptions: u64,
    /// Pages that found Postgres holding other foreign keys than this release expects.
    pub wrong_release: u64,
    /// Phase moves the install's hold made wait.
    pub install_waits: u64,
    /// Phase moves another job ahead made wait.
    pub ahead_waits: u64,
    /// Refused jobs whose row went once their clean-up ended.
    pub refused_cleared: u64,
}

impl Counters {
    /// A copy of the counts.
    #[must_use]
    pub fn cascade_jobs(&self) -> CascadeJobStats {
        let n = |c: &AtomicU64| c.load(Ordering::Relaxed);
        #[expect(clippy::cast_precision_loss, reason = "exact below 2^53 microseconds")]
        let fence_wait = n(&self.fence_wait_micros) as f64 / 1e6;
        CascadeJobStats {
            walk: n(&self.walk),
            escape: n(&self.escape),
            fence: n(&self.fence),
            phase: n(&self.phase),
            clean: n(&self.clean),
            generations: n(&self.generations),
            joiners: n(&self.joiners),
            escapees: n(&self.escapees),
            fence_wait,
            adoptions: n(&self.adoptions),
            wrong_release: n(&self.wrong_release),
            install_waits: n(&self.install_waits),
            ahead_waits: n(&self.ahead_waits),
            refused_cleared: n(&self.refused_cleared),
        }
    }
}

fn add(c: &AtomicU64, n: u64) {
    c.fetch_add(n, Ordering::Relaxed);
}

/// The delete job's handler.
pub struct Delete {
    state: AppState,
    /// How long a refused or finished job is kept after its last change (`ZN_JOBS_KEEP_DONE_H`).
    keep: Duration,
    /// What a job of each root table relies on, built once per table.
    relied: Mutex<HashMap<String, Arc<Relied>>>,
    /// Jobs a wrong release was logged for, `(tenant, job)`.
    logged: Mutex<HashSet<(i64, i64)>>,
}

impl Delete {
    /// The handler on `state`, keeping a refused job `keep` after its last change.
    #[must_use]
    pub fn new(state: AppState, keep: Duration) -> Self {
        Self {
            state,
            keep,
            relied: Mutex::new(HashMap::new()),
            logged: Mutex::new(HashSet::new()),
        }
    }

    fn counters(&self) -> &Counters {
        self.state.cascade_jobs()
    }

    /// What a job of root table `table` relies on; `None` when no model has that table.
    fn relied(&self, table: &str) -> Option<Arc<Relied>> {
        let mut cache = self.relied.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(r) = cache.get(table) {
            return Some(Arc::clone(r));
        }
        let built = Arc::new(relied_by_table(
            self.state.registry(),
            self.state.plan(),
            self.state.held_keys(),
            table,
        )?);
        cache.insert(table.to_owned(), Arc::clone(&built));
        Some(built)
    }

    async fn run(&self, job: &Job, tx: &Tx) -> Result<Step, Failure> {
        let id = job
            .payload
            .get("job")
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| Failure::Never("a delete job's payload names no job".to_owned()))?;
        self.page_for(job.tenant, id, tx).await
    }
}

impl BulkHandler for Delete {
    fn page<'a>(&'a self, job: &'a Job, tx: &'a Tx) -> Paging<'a> {
        Box::pin(self.run(job, tx))
    }
}

impl Delete {
    /// One page of delete job `id` of `tenant` on `tx` (the transaction of `tenant`): the job
    /// read, then the step its state and cursor ask for. The queue job's page after its payload
    /// is read, and the seam a test measures one page through.
    ///
    /// # Errors
    /// As a page of the handler: [`Failure::Never`] for an impossible state, a retried failure for
    /// a database one.
    pub async fn page_for(&self, tenant: TenantId, id: i64, tx: &Tx) -> Result<Step, Failure> {
        let Some(row) = tx.cascade_job(id).await.map_err(|e| failed(&e))? else {
            // Its row went (its retention ended in a page whose completion was lost): done.
            return Ok(Step::Done);
        };
        let page = Page {
            handler: self,
            tx,
            tenant: tenant.0,
            id,
        };
        if matches!(row.state, JobState::Refused | JobState::Done) {
            return page.clean(&row).await;
        }
        let relied = self.relied(&row.model).ok_or_else(|| {
            Failure::Never(format!(
                "a delete job's root table {} is no model of this release",
                row.model
            ))
        })?;
        if row.edges != relied.digest {
            return page.adopt(&row, &relied).await;
        }
        page.live(&row, &relied).await
    }
}

/// One page of one job.
struct Page<'a> {
    handler: &'a Delete,
    tx: &'a Tx,
    tenant: i64,
    id: i64,
}

impl Page<'_> {
    fn counters(&self) -> &Counters {
        self.handler.counters()
    }

    /// The step of a live job whose edges are this release's.
    async fn live(&self, row: &JobRow, relied: &Relied) -> Result<Step, Failure> {
        match (row.state, &row.cursor) {
            (JobState::Walking, None) => self.walk(walk_from(1), relied, row.fenced).await,
            (JobState::Walking, Some(Cursor::Walk(at))) => self.walk(*at, relied, row.fenced).await,
            // A passed fence's page with no edges lets its escapees go while still `fencing`.
            (
                JobState::Walking | JobState::Fencing,
                Some(Cursor::Escape {
                    s0,
                    joined,
                    escapees,
                }),
            ) => self.escape(*s0, *joined, *escapees).await,
            (JobState::Fencing, Some(Cursor::Fence)) => self.fence(row, relied).await,
            (JobState::Fencing, Some(Cursor::Await)) => self.phase().await,
            (JobState::Fencing, Some(Cursor::Clear)) => {
                add(&self.counters().clean, 1);
                self.tx
                    .cascade_clean_values(self.id, Some(&Cursor::Await))
                    .await
                    .map_err(|e| failed(&e))?;
                Ok(Step::More)
            }
            (JobState::Checking | JobState::Deleting | JobState::Blocked, _) => {
                tracing::debug!(
                    tenant = self.tenant,
                    job = self.id,
                    state = row.state.as_str(),
                    "a delete job waits for a step this release does not run"
                );
                Ok(Step::Wait(longest_wait()))
            }
            (state, cursor) => Err(Failure::Never(format!(
                "a delete job {} with the cursor {} cannot go on",
                state.as_str(),
                cursor.as_ref().map_or("none", Cursor::phase)
            ))),
        }
    }

    /// Walk pages from `at` (see the module text); `fenced` whether the job's last fence passed
    /// (`JobRow::fenced`).
    async fn walk(&self, mut at: Walk, relied: &Relied, fenced: bool) -> Result<Step, Failure> {
        let edges = relied.edges();
        let mut left = self.tx.lock_cap();
        add(&self.counters().walk, 1);
        loop {
            let level_start = at.edge == 0 && at.after.is_none();
            if edges.is_empty() || (level_start && at.level > 0 && at.found == 0) {
                return self.generation_end(&at, fenced).await;
            }
            if level_start {
                at.found = 0;
            }
            let (edge, next) = walk_next(&edges, &at)?;
            let walked = self
                .tx
                .cascade_walk(self.id, edge, &at, left, &Cursor::Walk(next))
                .await
                .map_err(|e| failed(&e))?;
            left = left_after(left, &walked);
            let level = at.level;
            at = walked_to(at, next, &walked);
            if !walked.written || left == 0 || at.level > level {
                return Ok(Step::More);
            }
        }
    }

    /// A generation ended at `at`. While the job's last fence has not passed (`fenced` false: none
    /// started yet, or one an adoption cut short is still open) it is a first generation and
    /// fences; after a passed fence it lets its escapees go first (docs/decisions.md 2.2, #933).
    async fn generation_end(&self, at: &Walk, fenced: bool) -> Result<Step, Failure> {
        add(&self.counters().generations, 1);
        if !fenced {
            return self.fence_start().await;
        }
        add(
            &self.counters().joiners,
            u64::try_from(at.joined).unwrap_or(0),
        );
        self.escape(at.s0, at.joined, 0).await
    }

    /// One escapee page of the re-walk whose first round was `s0`; once none is left, a fence
    /// again when it found new members, else the wait for the move into `checking`.
    async fn escape(&self, s0: i64, joined: i64, escapees: i64) -> Result<Step, Failure> {
        add(&self.counters().escape, 1);
        let gone = self
            .tx
            .cascade_escape(
                self.id,
                &Cursor::Escape {
                    s0,
                    joined,
                    escapees,
                },
            )
            .await
            .map_err(|e| failed(&e))?;
        add(&self.counters().escapees, gone);
        if gone >= u64::from(self.tx.lock_cap()) {
            return Ok(Step::More);
        }
        if joined > 0 {
            return self.fence_start().await;
        }
        let moved = self
            .tx
            .cascade_move(
                self.id,
                &[JobState::Walking, JobState::Fencing],
                JobState::Fencing,
                &Cursor::Await,
            )
            .await
            .map_err(|e| failed(&e))?;
        // Unreachable, so untested: the page holds the job row (`FOR NO KEY UPDATE`) and only
        // reaches here from `walking` or `fencing`, the states the move takes it from.
        if !moved {
            return Err(Failure::Never(format!(
                "a delete job {} could not wait for its phase: it is no longer walking or fencing",
                self.id
            )));
        }
        Ok(Step::More)
    }

    /// The fence's start. Never a silent no-op: the page holds the job row, and every caller is in
    /// a walking page, so a job that is no longer `walking` is an impossible state.
    async fn fence_start(&self) -> Result<Step, Failure> {
        add(&self.counters().fence, 1);
        let started = self
            .tx
            .cascade_fence(self.id, &Cursor::Fence)
            .await
            .map_err(|e| failed(&e))?;
        if started.is_none() {
            return Err(Failure::Never(format!(
                "a delete job {} could not start its fence: it is no longer walking",
                self.id
            )));
        }
        Ok(Step::More)
    }

    /// The fence: the next generation once it passed, else a poll later.
    async fn fence(&self, row: &JobRow, relied: &Relied) -> Result<Step, Failure> {
        add(&self.counters().fence, 1);
        if row.fenced {
            add(
                &self.counters().fence_wait_micros,
                u64::try_from(row.idle.as_micros()).unwrap_or(u64::MAX),
            );
            return self
                .walk(walk_from(row.round.saturating_add(1)), relied, true)
                .await;
        }
        Ok(fence_poll(row.idle))
    }

    /// The move into `checking`, behind the install's phase key and the jobs ahead.
    async fn phase(&self) -> Result<Step, Failure> {
        add(&self.counters().phase, 1);
        match self.tx.phase_entry(OP).await {
            Ok(()) => {}
            Err(DbError::Verdict { .. }) => {
                // The transaction failed: the page rolls back and waits.
                add(&self.counters().install_waits, 1);
                return Err(Failure::Later(behind_wait()));
            }
            Err(e) => return Err(failed(&e)),
        }
        let phased = self
            .tx
            .cascade_phase(self.id, &Cursor::Zero)
            .await
            .map_err(|e| failed(&e))?;
        match phased.moved {
            PhaseMove::Moved | PhaseMove::Stayed => Ok(Step::More),
            PhaseMove::Behind(_) => {
                add(&self.counters().ahead_waits, 1);
                Ok(Step::Wait(behind_wait()))
            }
        }
    }

    /// Another release's edges: adopt the job, or wait while Postgres holds other keys.
    async fn adopt(&self, row: &JobRow, relied: &Relied) -> Result<Step, Failure> {
        let Some(schema) = self.handler.state.cascade_schema() else {
            return Err(failed_api(&ApiError::internal(
                "the planner's schema was never read",
            )));
        };
        let adopted = self
            .tx
            .cascade_adopt(
                self.id,
                &row.edges,
                &relied.digest,
                &relied.reach(schema),
                &Cursor::start(),
                &Cursor::Recount,
            )
            .await
            .map_err(|e| failed(&e))?;
        if adopted.is_some() {
            add(&self.counters().adoptions, 1);
            return Ok(Step::More);
        }
        add(&self.counters().wrong_release, 1);
        let first = {
            let mut logged = self
                .handler
                .logged
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if logged.len() >= LOGGED_MAX {
                logged.clear();
            }
            logged.insert((self.tenant, self.id))
        };
        if first {
            tracing::warn!(
                tenant = self.tenant,
                job = self.id,
                "a delete job waits: Postgres holds other foreign keys than this release expects"
            );
        }
        Ok(Step::Wait(behind_wait()))
    }

    /// A refused (or finished) job: its clean-up pages, its retention, then its row goes.
    async fn clean(&self, row: &JobRow) -> Result<Step, Failure> {
        let (refusal, clean) = match &row.cursor {
            Some(Cursor::Refused { refusal, clean }) => (refusal.clone(), *clean),
            // The breaker or a dead queue job refused it in another phase: from its work rows.
            _ => (None, Clean::Work),
        };
        let next = |clean| Cursor::Refused {
            refusal: refusal.clone(),
            clean,
        };
        match clean {
            Clean::Work => {
                add(&self.counters().clean, 1);
                self.tx
                    .cascade_clean_work(self.id, Some(&next(Clean::Value)))
                    .await
                    .map_err(|e| failed(&e))?;
                Ok(Step::More)
            }
            Clean::Value => {
                add(&self.counters().clean, 1);
                self.tx
                    .cascade_clean_values(self.id, Some(&next(Clean::Kept)))
                    .await
                    .map_err(|e| failed(&e))?;
                Ok(Step::More)
            }
            Clean::Kept => self.retention(row).await,
        }
    }

    /// A cleared job is kept until `keep` after its last change, then its row goes.
    async fn retention(&self, row: &JobRow) -> Result<Step, Failure> {
        if let Some(left) = self
            .handler
            .keep
            .checked_sub(row.idle)
            .filter(|d| !d.is_zero())
        {
            return Ok(Step::Wait(left.min(zn_jobs::MAX_LATER)));
        }
        if self
            .tx
            .cascade_forget(self.id)
            .await
            .map_err(|e| failed(&e))?
        {
            add(&self.counters().refused_cleared, 1);
            return Ok(Step::Done);
        }
        // Rows of it are left (written after its clean-up): clear them, then forget it again.
        add(&self.counters().clean, 1);
        self.tx
            .cascade_clean_work(self.id, None)
            .await
            .map_err(|e| failed(&e))?;
        self.tx
            .cascade_clean_values(self.id, None)
            .await
            .map_err(|e| failed(&e))?;
        Ok(Step::More)
    }
}

/// The walk edge `at` names and the place after it: the next edge of the level, or the next
/// level's first.
///
/// # Errors
/// [`Failure::Never`] when `at` names no edge of `edges` (a cursor of another walk).
fn walk_next<'e>(edges: &[WalkEdge<'e>], at: &Walk) -> Result<(WalkEdge<'e>, Walk), Failure> {
    let ix = usize::try_from(at.edge).unwrap_or(usize::MAX);
    let Some(edge) = edges.get(ix) else {
        return Err(Failure::Never(format!(
            "a delete job's cursor names walk edge {} of {}",
            at.edge,
            edges.len()
        )));
    };
    let next = if ix + 1 < edges.len() {
        Walk {
            edge: at.edge + 1,
            after: None,
            ..*at
        }
    } else {
        Walk {
            level: at.level + 1,
            edge: 0,
            after: None,
            ..*at
        }
    };
    Ok((*edge, next))
}

/// A generation from the roots whose first round is `s0` (as `Cursor::walk_from`).
fn walk_from(s0: i64) -> Walk {
    Walk {
        s0,
        level: 0,
        edge: 0,
        after: None,
        joined: 0,
        found: 0,
    }
}

/// Where the walk is after `walked` from `at` (`next` once the edge ended), as the statement
/// wrote it.
fn walked_to(at: Walk, next: Walk, walked: &Walked) -> Walk {
    let joined = at.joined + i64::from(walked.joined);
    let found = at.found + i64::from(walked.stamped);
    if walked.ended {
        Walk {
            joined,
            found,
            ..next
        }
    } else {
        Walk {
            after: walked.at,
            joined,
            found,
            ..at
        }
    }
}

/// A fence not passed after `idle`: the next page after the runner's pause during its first
/// [`FENCE_FAST`], then a wait as long as it has waited (so the waits double), at most
/// [`LONGEST_WAIT`], jittered.
fn fence_poll(idle: Duration) -> Step {
    if idle < FENCE_FAST {
        return Step::More;
    }
    let wait = idle.min(LONGEST_WAIT);
    Step::Wait(wait / 2 + zn_sql::db::jitter(wait / 2))
}

/// [`LONGEST_WAIT`], jittered by up to a quarter either way.
fn longest_wait() -> Duration {
    LONGEST_WAIT * 3 / 4 + zn_sql::db::jitter(LONGEST_WAIT / 2)
}

/// [`BEHIND_WAIT`] plus up to as much again.
fn behind_wait() -> Duration {
    BEHIND_WAIT + zn_sql::db::jitter(BEHIND_WAIT)
}

/// A database failure as a job failure: retried when the server caused it, as a page of a plain
/// job is.
fn failed(e: &DbError) -> Failure {
    failed_api(&ApiError::db(e))
}

fn failed_api(e: &ApiError) -> Failure {
    crate::jobs::failure(e)
}

/// The page's rows left after `walked`: a walk statement reads at most `left` sources and at most
/// `left` children, so taking the larger of both ends the page after a statement that did not end
/// its edge (it read `left` of one or the other), and a page sends at most one statement per walk
/// edge (#935).
fn left_after(left: u32, walked: &Walked) -> u32 {
    left.saturating_sub(walked.hits.max(walked.sources))
}

#[cfg(test)]
mod tests;
