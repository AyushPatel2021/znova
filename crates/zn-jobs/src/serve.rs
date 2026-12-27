//! The worker's continuous loop (docs/decisions.md 2.3, audit2 F1-F4, audit 3 X1): it keeps up to one
//! job per writer connection running across tenants, never waits for a batch, and finds due work
//! without visiting every tenant.
//!
//! - **Due discovery** goes through [`Due`]: one statement per round, whatever the tenant count (in
//!   production the cross-tenant function `zn_due_tenants`, which returns only tenant ids and
//!   counts), in three halves (ready jobs, expired leases, due schedules), each resumed round robin
//!   from its own marker ([`Resume`]). The loop keeps the whole marker and moves each half's part
//!   only past tenants it served, and never past the half's own answer: a tenant left when every
//!   slot was taken comes first in that half next round ([`advance`]). A tenant at its share counts
//!   as served for the job halves (its jobs are running) and not for the schedule half (its tick is
//!   owed to its first job that ends).
//! - **Slots.** A visit takes up to [`crate::Config::per_tenant`] free slots of its tenant (enough for
//!   its due jobs), leases at most one job per slot and spawns each job holding its slot. A tenant at
//!   its share is skipped, never waited for; when every slot is taken the round ends, and the next one
//!   starts after the last tenant served. A job that ends gives its slot back and wakes the loop.
//! - **Bounds.** Each visit and each listing has a bound ([`crate::Config::visit`]): a visit that
//!   passes it is logged (`ZN-J709`), a listing (`ZN-J718`), and the loop moves on.
//! - **Schedule state is written where it is born** (the install executor, for a new tenant and for a
//!   module installed or upgraded: `zn_sql::queue::schedule_state`), so a tenant whose schedule has
//!   no firing yet is due by the listing's index too; the loop never walks every tenant.
//! - **Shutdown** (F3): no new lease; running jobs get the grace, then are cut and given back at
//!   once by their lease tokens, the attempt not counted, in one write per tenant under one visit
//!   bound (#663), so they run again without waiting for their leases. Effect jobs
//!   still running after the grace are told to stop: each records what finished (bounded by
//!   [`crate::effect::RECORD_TRIES`] tries of the visit bound), and only those still running after
//!   that are cut and given back like plain jobs.
//! - **Effect jobs** run on effect slots ([`crate::Config::effects`], a share per tenant), never on
//!   a writer slot while they perform: a visit takes the tenant's free effect slots after its tick,
//!   as many as its ready jobs (and the jobs the tick enqueued), and leases effect kinds on them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::ops::Bound;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::{Context, Waker};
use std::time::{Duration, Instant};

use tokio::task::{Id, JoinSet};
use zn_sql::DbError;
pub use zn_sql::across::Resume;
use zn_sql::query::TenantId;
use zn_sql::queue::Leased;

use crate::error::code;
use crate::metrics::Failure;
use crate::worker::{Admit, Outcome, Visit, Worker};

/// Tenants asked for per due listing.
pub const DUE_PAGE: u32 = 100;
/// A tenant with due work, as [`Due`] lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueTenant {
    pub tenant: TenantId,
    /// What the worker may run for it (the admission check applied by the listing's owner).
    pub admit: Admit,
    /// Ready jobs due now (capped by the listing).
    pub ready: u32,
    /// Schedules due now.
    pub schedules: u32,
}

/// One page of the due listing and where each half stopped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuePage {
    /// Each tenant once, whichever halves listed it (up to three times `limit`).
    pub tenants: Vec<DueTenant>,
    /// Where each half's walk stopped: the next `after` once every tenant it listed was served.
    pub resume: Resume,
}

/// Lists tenants with due work (jobs to lease, due schedules), at most `limit` per half, each half
/// after its part of `after` and wrapping round. One statement whatever the tenant count; never a
/// walk of tenants.
pub trait Due: Send + Sync {
    fn due(
        &self,
        after: Resume,
        limit: u32,
    ) -> impl Future<Output = Result<DuePage, DbError>> + Send;
}

/// What a round did for the tenants of a page: whose jobs it leased (a visit with slots), and whose
/// schedules it ticked.
#[derive(Debug, Default)]
struct Served {
    jobs: HashSet<TenantId>,
    schedules: HashSet<TenantId>,
}

/// The next marker of one half: the half's answer when the round served every tenant it listed,
/// else the last tenant served before the first one left, in the half's walk order (after `before`,
/// then from the start), or `before` itself when the first was left. So a marker never passes a
/// tenant the round did not serve, and never passes the half's own answer: listed tenants after it
/// in the walk order came from another half (the ready and lease halves share their tenants), and
/// counting them could carry this half's marker past tenants it never walked (review of #54).
fn advance_half(
    before: Option<TenantId>,
    answer: Option<TenantId>,
    listed: &[TenantId],
    served: &HashSet<TenantId>,
) -> Option<TenantId> {
    let key = |t: TenantId| (before.is_some_and(|b| t.0 <= b.0), t.0);
    let mut order: Vec<TenantId> = listed
        .iter()
        .copied()
        .filter(|&t| answer.is_some_and(|a| key(t) <= key(a)))
        .collect();
    order.sort_by_key(|&t| key(t));
    let mut last = before;
    for t in order {
        if !served.contains(&t) {
            return last;
        }
        last = Some(t);
    }
    answer
}

/// The marker for the next round, half by half ([`advance_half`]): a tenant with jobs to lease
/// belongs to the ready and lease halves, one with due schedules to the schedule half.
fn advance(before: Resume, page: &DuePage, served: &Served) -> Resume {
    let jobs: Vec<TenantId> = page
        .tenants
        .iter()
        .filter(|d| d.ready > 0)
        .map(|d| d.tenant)
        .collect();
    let schedules: Vec<TenantId> = page
        .tenants
        .iter()
        .filter(|d| d.schedules > 0)
        .map(|d| d.tenant)
        .collect();
    Resume {
        ready: advance_half(before.ready, page.resume.ready, &jobs, &served.jobs),
        leases: advance_half(before.leases, page.resume.leases, &jobs, &served.jobs),
        schedules: advance_half(
            before.schedules,
            page.resume.schedules,
            &schedules,
            &served.schedules,
        ),
    }
}

/// The jobs running now, by task, so the ones cut at shutdown can be released: plain jobs and
/// effect jobs apart (effects are told to stop and record before they are cut).
#[derive(Default)]
struct Running {
    tasks: JoinSet<(i64, Outcome)>,
    jobs: HashMap<Id, (TenantId, Leased)>,
    effects: JoinSet<(i64, Outcome)>,
}

impl Running {
    fn ended(&mut self, joined: Result<(Id, (i64, Outcome)), tokio::task::JoinError>) {
        match joined {
            Ok((id, _)) => {
                self.jobs.remove(&id);
            }
            Err(e) => {
                let job = self.jobs.remove(&e.id()).map(|(_, row)| row.id);
                if e.is_panic() {
                    tracing::error!(code = code::PANICKED, job, "a job handler panicked");
                }
            }
        }
    }

    fn reap(&mut self) {
        while let Some(joined) = self.tasks.try_join_next_with_id() {
            self.ended(joined);
        }
        while let Some(joined) = self.effects.try_join_next_with_id() {
            self.ended(joined);
        }
    }
}

/// What [`Worker::visit_listed`] did.
enum Visited {
    /// It ran the tenant's visit (leasing on its slots), and its tick when `ticked`.
    Served { ticked: bool },
    /// The tenant held its share: no lease, and its tick is owed to its first job to end.
    AtShare,
    /// Every slot was taken: nothing ran, and the round ends here.
    Full,
}

/// Whether `shutdown` has completed, without waiting.
fn fired<F: Future<Output = ()>>(shutdown: Pin<&mut F>) -> bool {
    shutdown
        .poll(&mut Context::from_waker(Waker::noop()))
        .is_ready()
}

impl Worker {
    /// Runs the tenants `due` lists, round after round, until `shutdown` completes. Then it
    /// leases nothing more and gives the jobs already running [`crate::Config::grace`] to finish;
    /// those still running after it are cut and released at once.
    pub async fn serve<D: Due>(&self, due: &D, shutdown: impl Future<Output = ()>) {
        let mut shutdown = std::pin::pin!(shutdown);
        let mut running = Running::default();
        let mut cursor = Resume::default();
        let mut budget = RelistBudget::default();
        let mut down = false;
        while !down {
            running.reap();
            let mut round = self
                .round(due, &mut cursor, &mut running, shutdown.as_mut())
                .await;
            // A page of skipped tenants lists again at once, within the budget (#733); only the
            // first decision of a chain may refill it (#772).
            let mut first = true;
            while !round.down && self.relists(&mut budget, round.relist.as_ref(), first) {
                first = false;
                running.reap();
                round = self
                    .round(due, &mut cursor, &mut running, shutdown.as_mut())
                    .await;
            }
            down = round.down;
            if down {
                break;
            }
            tokio::select! {
                () = &mut shutdown => down = true,
                () = tokio::time::sleep(self.inner.config.poll) => {}
                () = self.inner.wake.notified() => {}
                Some(joined) = running.tasks.join_next_with_id(), if !running.tasks.is_empty() => {
                    running.ended(joined);
                }
                Some(joined) = running.effects.join_next_with_id(), if !running.effects.is_empty() => {
                    running.ended(joined);
                }
            }
        }
        self.stop(running).await;
    }

    /// One round: one due listing, then a visit per listed tenant while slots are free; the marker
    /// moves only past the tenants served. Whether shutdown came meanwhile, and what the listing
    /// tells [`relist`] (none when nothing was listed).
    async fn round<D: Due, F: Future<Output = ()>>(
        &self,
        due: &D,
        cursor: &mut Resume,
        running: &mut Running,
        mut shutdown: Pin<&mut F>,
    ) -> Round {
        let idle = Round {
            down: false,
            relist: None,
        };
        let stats = self.inner.slots.stats();
        if stats.in_use >= stats.total {
            return idle;
        }
        let bound = self.inner.config.visit;
        let page = match tokio::time::timeout(bound, due.due(*cursor, self.inner.config.due_page))
            .await
        {
            Ok(Ok(page)) => page,
            Ok(Err(e)) => {
                tracing::warn!(code = code::DUE_LISTING, error = %e, "cannot list tenants with due work; retrying next poll");
                self.inner.metrics.failed(Failure::DueListing);
                return idle;
            }
            Err(_) => {
                self.inner.metrics.failed(Failure::DueListing);
                tracing::warn!(
                    code = code::DUE_LISTING,
                    "listing tenants with due work timed out; retrying next poll"
                );
                return idle;
            }
        };
        let mut served = Served::default();
        let mut down = false;
        // Every listed tenant skipped so far (none visited, none at its share, no full break).
        let mut skips_only = !page.tenants.is_empty();
        self.listed_barren(*cursor, &page);
        // Ready walk order: the tenants after the ready marker first, then from the start.
        let mut order = page.tenants.clone();
        let after = cursor.ready;
        order.sort_by_key(|d| (after.is_some_and(|a| d.tenant.0 <= a.0), d.tenant.0));
        for d in &order {
            if fired(shutdown.as_mut()) {
                down = true;
                break;
            }
            // Its last visits found nothing to lease, bury or tick: it waits out its skip, like a
            // tenant served (#598, #718). A due schedule is always ticked (decisions 7.1's invariant).
            if d.schedules == 0 && self.is_barren(d) {
                self.inner.metrics.skipped();
                served.jobs.insert(d.tenant);
                continue;
            }
            skips_only = false;
            match self.visit_listed(d, running).await {
                Visited::Served { ticked } => {
                    served.jobs.insert(d.tenant);
                    if ticked {
                        served.schedules.insert(d.tenant);
                    }
                }
                // Its jobs run already (it holds its share): the job halves move past it, so the
                // tenants after it are never pinned behind it; its tick is owed
                // ([`Worker::owe_tick`]), so the schedule half waits for it.
                Visited::AtShare => {
                    served.jobs.insert(d.tenant);
                }
                Visited::Full => break,
            }
        }
        let before = *cursor;
        *cursor = advance(*cursor, &page, &served);
        self.inner.metrics.owed(self.owed_ticks());
        Round {
            down,
            relist: Some(Relist::of(
                before,
                &page,
                skips_only,
                self.inner.config.due_page,
            )),
        }
    }

    /// Visits one listed tenant: on free slots of its own, its tick (when a schedule is due) and a
    /// lease; at its share, nothing now, but its tick is owed to the first of its jobs that ends,
    /// on the connection that job frees ([`Worker::owe_tick`]); with every slot taken, nothing.
    async fn visit_listed(&self, d: &DueTenant, running: &mut Running) -> Visited {
        let wanted = d
            .ready
            .saturating_add(d.schedules)
            .clamp(1, self.inner.per_tenant);
        let slots = self.take_slots(d.tenant, wanted);
        if slots.is_empty() {
            let stats = self.inner.slots.stats();
            if stats.in_use >= stats.total {
                return Visited::Full;
            }
            if d.schedules > 0 {
                self.owe_tick(d.tenant, d.admit);
            }
            return Visited::AtShare;
        }
        let tick = d.schedules > 0;
        // Effect slots only for ready jobs (the visit adds the ones its tick enqueues), taken after
        // the tick, so a schedule-only visit sends no effect lease.
        let effects = d.ready.min(self.effects_per_tenant());
        // Each step of the visit is bounded inside it (its tick, its lease); its commit is not, so
        // rows it leased are always spawned.
        match self.visit(d.tenant, d.admit, slots, effects, tick).await {
            Ok(visit) => {
                self.mark_barren(d, &visit);
                for (row, slot) in visit.jobs {
                    let job = self
                        .clone()
                        .job(d.tenant, row.clone(), slot, visit.deadline);
                    let handle = running.tasks.spawn(job);
                    running.jobs.insert(handle.id(), (d.tenant, row));
                }
                for (row, slot) in visit.effects {
                    let job = self
                        .clone()
                        .job(d.tenant, row.clone(), slot, visit.deadline);
                    let handle = running.effects.spawn(job);
                    running.jobs.insert(handle.id(), (d.tenant, row));
                }
                Visited::Served {
                    ticked: tick && visit.tick_error.is_none() && visit.ticked.ran,
                }
            }
            Err(e) => {
                self.inner
                    .metrics
                    .failed(crate::metrics::Failure::VisitFailed);
                tracing::warn!(code = e.code(), tenant = d.tenant.0, error = %e, "job visit failed");
                Visited::Served { ticked: false }
            }
        }
    }

    /// Stops: no new lease, the grace for every running job, then plain jobs cut (freeing their
    /// writer slots for the effects' records), effects told to stop and record, and every job
    /// still listed given back ([`Worker::release_cuts`]).
    async fn stop(&self, mut running: Running) {
        self.inner.stopping.store(true, Ordering::Release);
        let grace = tokio::time::Instant::now() + self.inner.config.grace;
        // Both sets run meanwhile: waiting for one, then the other, until the same instant gives
        // each the whole grace.
        grace_for(&mut running, false, grace).await;
        grace_for(&mut running, true, grace).await;
        if !running.tasks.is_empty() {
            tracing::warn!(
                jobs = running.tasks.len(),
                "jobs still running after the shutdown grace are cut and released"
            );
            running.tasks.abort_all();
            while let Some(joined) = running.tasks.join_next_with_id().await {
                // A job that finished just before the cut keeps its outcome; only the cut ones
                // stay listed.
                if let Ok((id, _)) = joined {
                    running.jobs.remove(&id);
                }
            }
        }
        self.stop_effects(&mut running).await;
        // Every job still listed, given back in one write per tenant under one bound (#663).
        self.release_cuts(running.jobs.into_values().collect())
            .await;
    }

    /// Effect jobs still running after the grace are told to stop: each records what finished (a
    /// perform stops at once; its record is bounded by the record tries of the visit bound), and
    /// those still running after that are cut and stay listed for release.
    async fn stop_effects(&self, running: &mut Running) {
        if running.effects.is_empty() {
            return;
        }
        self.cut_effects();
        let tries = crate::effect::RECORD_TRIES.saturating_add(1);
        let bound = tokio::time::Instant::now() + self.inner.config.visit.saturating_mul(tries);
        while !running.effects.is_empty() {
            match tokio::time::timeout_at(bound, running.effects.join_next_with_id()).await {
                Ok(Some(joined)) => running.ended(joined),
                Ok(None) => return,
                Err(_) => {
                    tracing::warn!(
                        jobs = running.effects.len(),
                        "effect jobs still recording after the shutdown bound are cut and released"
                    );
                    running.effects.abort_all();
                    while let Some(joined) = running.effects.join_next_with_id().await {
                        if let Ok((id, _)) = joined {
                            running.jobs.remove(&id);
                        }
                    }
                    return;
                }
            }
        }
    }
}

/// Collects the jobs of one set (`effects` or the plain ones) that end before `grace`.
async fn grace_for(running: &mut Running, effects: bool, grace: tokio::time::Instant) {
    loop {
        let set = if effects {
            &mut running.effects
        } else {
            &mut running.tasks
        };
        if set.is_empty() {
            return;
        }
        match tokio::time::timeout_at(grace, set.join_next_with_id()).await {
            Ok(Some(joined)) => running.ended(joined),
            Ok(None) | Err(_) => return,
        }
    }
}

// ── listed tenants with nothing for this worker | lease kinds (#598), back-off (#718) ──

impl Worker {
    /// Whether the loop skips the tenant listed as `d` now ([`skipped`]).
    fn is_barren(&self, d: &DueTenant) -> bool {
        skipped(&mut self.barren(), d, Instant::now())
    }

    /// After a listing that started at `before` and answered `page`: drops the skips that ended
    /// more than [`crate::Config::barren_max`] ago, at most once a poll ([`forget`]), and lowers
    /// to 0 the count kept by the skips of the tenants it walked past without listing ([`emptied`]).
    fn listed_barren(&self, before: Resume, page: &DuePage) {
        let config = &self.inner.config;
        let mut barren = self.barren();
        let now = Instant::now();
        if let Some(n) = forget(&mut barren, now, config.poll, config.barren_max) {
            barren.backed_off = n;
        }
        emptied(&mut barren, before, page, now);
        self.barren_gauges(&barren);
    }

    /// After a visit of `d`: skipped ([`mark`]) when it was listed with due jobs and leased, buried
    /// and enqueued nothing (every due job is of a kind this worker does not run, or held by another
    /// worker), which would otherwise visit it again on every round a job's end starts (the review
    /// of 2026-12-25b measured 10 a second); else no longer skipped. Never skipped after a visit
    /// short of effect slots ([`Visit::starved`]): its effect jobs may wait only for a slot, and the
    /// round a freed slot starts must lease them. When every due job it saw is of a kind outside the
    /// worker's own, the skip keeps doubling up to the first burial of one of them ([`skip_cap`]),
    /// unless a drop of its due count since cut the skip before ([`Skip::past_max`]).
    fn mark_barren(&self, d: &DueTenant, visit: &Visit) {
        let found = !visit.jobs.is_empty()
            || !visit.effects.is_empty()
            || visit.expired > 0
            || visit.unhandled > 0
            || visit.parked > 0
            || !visit.ticked.enqueued.is_empty();
        let barren = d.ready > 0 && !found && !visit.starved;
        let config = &self.inner.config;
        let mut skips = self.barren();
        mark(
            &mut skips,
            d,
            barren,
            Instant::now(),
            config.poll,
            (config.barren_max, visit.bury_in),
        );
        self.barren_gauges(&skips);
    }

    fn barren(&self) -> std::sync::MutexGuard<'_, Barren> {
        self.inner
            .barren
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Both barren gauges together, from the same map (#772): the backed-off count of the last walk,
    /// never above the tenants kept now (a skip dropped since then is not backed off).
    fn barren_gauges(&self, barren: &Barren) {
        let metrics = &self.inner.metrics;
        let (kept, backed_off) = gauges(barren);
        metrics.barren(kept);
        metrics.backed_off(backed_off);
    }
}

/// A listed tenant the loop skips after visits that found nothing it runs (#598), backed off
/// (#718, docs/decisions.md 2.3 "Leases").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Skip {
    /// Until when the loop skips it.
    pub(crate) until: Instant,
    /// How long this skip is: the next barren visit doubles it ([`next_skip`]).
    pub(crate) length: Duration,
    /// The fewest due jobs it was listed with since that visit: a listing with more ends the skip.
    pub(crate) ready: u32,
    /// What the worker could run for it at that visit: a listing with another admission (released,
    /// reactivated, or the admission view read again) ends the skip (#732).
    pub(crate) admit: Admit,
    /// The longest skip (`ZN_JOBS_BARREN_MAX_MS`) while this one runs past it to a burial (#776).
    /// A listing with fewer due jobs than [`Skip::ready`], or a walk that lowers it to 0
    /// ([`emptied`]), cuts the skip to end at most that long after it ([`cut`]): another worker
    /// draining the tenant's jobs would otherwise hide a job enqueued meanwhile until the burial.
    pub(crate) past_max: Option<Duration>,
    /// Set by such a cut: the next barren visit's skip is held to the longest skip ([`mark`]).
    pub(crate) capped: bool,
}

/// The skips of the barren tenants, and when [`forget`] last walked them.
#[derive(Debug, Default)]
pub(crate) struct Barren {
    /// By tenant id, in order, so a listing reads only the skips in the range it walked
    /// ([`emptied`]); keyed by the id itself, since `zn_sql`'s `TenantId` has no order (a shared
    /// type, left as it is).
    pub(crate) skips: BTreeMap<i64, Skip>,
    /// When [`forget`] last dropped the ended skips: it walks the map at most once a poll.
    pub(crate) forgot: Option<Instant>,
    /// How many skips had not ended at that walk (`zn_jobs_barren_backed_off`).
    pub(crate) backed_off: usize,
}

/// The skip after a barren visit: one `poll` after the first (no `last`), twice `last` after the
/// next ones, at most `max`; a `max` below the poll gives one poll each time (no back-off).
pub(crate) fn next_skip(last: Option<Duration>, poll: Duration, max: Duration) -> Duration {
    let max = max.max(poll);
    last.map_or(poll, |l| l.saturating_mul(2)).clamp(poll, max)
}

/// Whether the tenant listed as `d` is skipped at `now`: its skip has not ended and it is listed
/// with no more due jobs than the fewest seen since its barren visit, under the same admission.
/// More (a job enqueued for it, or come due, since, from any process) or another admission (#732:
/// released, reactivated, or the admission view read again, so jobs it could not run may run now)
/// drops the skip, so it is visited now and its back-off starts over. Fewer (jobs another worker
/// leased) lowers the count kept, so a job enqueued after them still shows as one more, and cuts a
/// skip past the longest one ([`cut`]).
pub(crate) fn skipped(barren: &mut Barren, d: &DueTenant, now: Instant) -> bool {
    match barren.skips.get_mut(&d.tenant.0) {
        Some(skip) if d.ready > skip.ready || d.admit != skip.admit => {
            barren.skips.remove(&d.tenant.0);
            false
        }
        Some(skip) => {
            if d.ready < skip.ready {
                cut(skip, now);
            }
            skip.ready = d.ready;
            now < skip.until
        }
        None => false,
    }
}

/// Drops the skips that ended `max` or more before `now`, at most once a `poll` (the last walk at
/// [`Barren::forgot`]), so a round a job's end starts never walks the map. An ended skip stays that
/// long, so the next barren visit doubles it even when the due listing reaches the tenant late (its
/// walk round robin over many such tenants); after it the tenant starts over. So the map holds at
/// most the tenants marked within the last two `max` and a poll. When it walked, how many of the
/// skips it kept have not ended (`zn_jobs_barren_backed_off`, counted in the same walk).
pub(crate) fn forget(
    barren: &mut Barren,
    now: Instant,
    poll: Duration,
    max: Duration,
) -> Option<usize> {
    if barren
        .forgot
        .and_then(|last| last.checked_add(poll))
        .is_some_and(|next| now < next)
    {
        return None;
    }
    barren.forgot = Some(now);
    let mut backed_off = 0;
    barren.skips.retain(|_, skip| {
        let keep = skip.until.checked_add(max).is_none_or(|end| now < end);
        if keep && now < skip.until {
            backed_off += 1;
        }
        keep
    });
    Some(backed_off)
}

/// After a visit of the tenant listed as `d` at `now`: when `barren`, skipped for [`next_skip`]
/// after the skip it had (kept by [`forget`]), up to [`skip_cap`] of `max` and the visit's
/// `bury_in`, or up to `max` alone after a cut ([`Skip::capped`]); else no longer skipped, its
/// back-off over. Listed at the due listing's count cap (`zn_sql::across::READY_CAP`), its count
/// can never rise, so a job enqueued for it would wait out a long skip: it is skipped one poll each
/// time, never backed off.
pub(crate) fn mark(
    barren: &mut Barren,
    d: &DueTenant,
    is_barren: bool,
    now: Instant,
    poll: Duration,
    (max, bury_in): (Duration, Option<Duration>),
) {
    let skips = &mut barren.skips;
    if !is_barren {
        skips.remove(&d.tenant.0);
        return;
    }
    // Under another admission than its last skip's, the back-off starts over (#732).
    let last = if d.ready >= zn_sql::across::READY_CAP {
        None
    } else {
        skips
            .get(&d.tenant.0)
            .filter(|s| s.admit == d.admit)
            .map(|s| s.length)
    };
    // After a cut, held to the longest skip once (#776 review).
    let cap = if skips.get(&d.tenant.0).is_some_and(|s| s.capped) {
        max
    } else {
        skip_cap(max, bury_in)
    };
    let length = next_skip(last, poll, cap);
    // The longest skip as `next_skip` holds it: never below a poll (rv790), so a poll above `max`
    // is no skip past the longest one.
    let longest = max.max(poll);
    // A skip past the clock's range is no skip: the tenant is visited, never lost.
    let Some(until) = now.checked_add(length) else {
        skips.remove(&d.tenant.0);
        return;
    };
    skips.insert(
        d.tenant.0,
        Skip {
            until,
            length,
            ready: d.ready,
            admit: d.admit,
            past_max: (length > longest).then_some(longest),
            capped: false,
        },
    );
}

// ── a tenant whose due jobs all left the due set | its count to 0 (#732) ──

/// After a listing that started at `before` and answered `page`: the skip of every tenant both job
/// halves walked past without listing it with a due job (no ready job due, no lease expired; the
/// due listing's count is their sum) keeps 0 as its fewest count, so a job enqueued or come due for
/// it later shows as more and ends the skip. Without it a tenant whose due jobs all left the set
/// (leased by another worker, say) is never listed, keeps its old count, and a later job waits out
/// the whole skip. It reads only the skips inside the narrower of the two halves' walked ranges
/// (either bounds the answer: a tenant must be in both), at most two ranges of the map in tenant
/// order, and sends nothing; it reads the whole map only when both halves walked every id (each
/// found no row of its state, or fewer tenants than its page and went round to its marker). A
/// skip past the longest one whose count it lowers is cut at `now` ([`cut`]).
pub(crate) fn emptied(barren: &mut Barren, before: Resume, page: &DuePage, now: Instant) {
    let listed: HashSet<i64> = page
        .tenants
        .iter()
        .filter(|d| d.ready > 0)
        .map(|d| d.tenant.0)
        .collect();
    let ready = (before.ready, page.resume.ready);
    let leases = (before.leases, page.resume.leases);
    let (walk, other) = if span(leases.0, leases.1) < span(ready.0, ready.1) {
        (leases, ready)
    } else {
        (ready, leases)
    };
    for range in walked(walk.0, walk.1).into_iter().flatten() {
        for (&id, skip) in barren.skips.range_mut(range) {
            if skip.ready > 0 && !listed.contains(&id) && passed(other.0, other.1, id) {
                skip.ready = 0;
                cut(skip, now);
            }
        }
    }
}

/// How many tenant ids the half that started after `before` and stopped at `answer` walked past
/// ([`walked`]): every id (2^64) when it found no tenant or went round to its marker.
fn span(before: Option<TenantId>, answer: Option<TenantId>) -> u128 {
    const ALL: u128 = 1 << 64;
    let from = |b: Option<TenantId>| b.map_or(i128::from(i64::MIN) - 1, |b| i128::from(b.0));
    match answer {
        None => ALL,
        Some(a) => {
            let width = i128::from(a.0) - from(before);
            let width = if width > 0 || before.is_none() {
                width
            } else {
                width + ALL.cast_signed()
            };
            width.unsigned_abs()
        }
    }
}

/// The tenant ids a half walked that started after `before` and stopped at `answer`, in the walk
/// order of [`advance_half`]: from `before` (exclusive; from the first tenant when `None`) to
/// `answer`, wrapping round past the last tenant when `answer` is not after `before`; every id
/// when the half found no tenant (`answer` `None`: no row of its state at all).
fn walked(
    before: Option<TenantId>,
    answer: Option<TenantId>,
) -> [Option<(Bound<i64>, Bound<i64>)>; 2] {
    match (before, answer) {
        (_, None) => [Some((Bound::Unbounded, Bound::Unbounded)), None],
        (None, Some(a)) => [Some((Bound::Unbounded, Bound::Included(a.0))), None],
        (Some(b), Some(a)) if a.0 > b.0 => {
            [Some((Bound::Excluded(b.0), Bound::Included(a.0))), None]
        }
        (Some(b), Some(a)) => [
            Some((Bound::Excluded(b.0), Bound::Unbounded)),
            Some((Bound::Unbounded, Bound::Included(a.0))),
        ],
    }
}

/// Whether the half that started after `before` and stopped at `answer` walked past tenant `id`
/// ([`walked`]).
fn passed(before: Option<TenantId>, answer: Option<TenantId>, id: i64) -> bool {
    walked(before, answer)
        .into_iter()
        .flatten()
        .any(|range| std::ops::RangeBounds::contains(&range, &id))
}

// ── a page of skipped tenants lists again at once, within a bound (#733) ──

/// What [`Worker::round`] did: whether shutdown came, and what its listing tells [`relist`].
struct Round {
    down: bool,
    relist: Option<Relist>,
}

/// What one listing tells [`relist`] (docs/decisions.md 2.3 "Leases", the relist).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Relist {
    /// Every tenant listed was skipped: none visited, none at its share, no round cut short by
    /// full slots, and the page not empty.
    pub(crate) skips_only: bool,
    /// The page lists at least the page size of tenants with due jobs, so a job half may have
    /// stopped on its limit with more after it.
    pub(crate) full: bool,
    /// The ready and lease halves' markers before the listing.
    pub(crate) before: [Option<TenantId>; 2],
    /// Where the ready and lease halves stopped.
    pub(crate) answer: [Option<TenantId>; 2],
}

impl Relist {
    fn of(before: Resume, page: &DuePage, skips_only: bool, due_page: u32) -> Self {
        let jobs = page.tenants.iter().filter(|d| d.ready > 0).count();
        Self {
            skips_only,
            full: jobs >= usize::try_from(due_page).unwrap_or(usize::MAX),
            before: [before.ready, before.leases],
            answer: [page.resume.ready, page.resume.leases],
        }
    }
}

/// The relist's budget and the series of listings since it refilled.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RelistBudget {
    /// When the budget last refilled: it refills a poll after, whatever woke the loop.
    pub(crate) refilled: Option<Instant>,
    /// Extra listings since the refill.
    pub(crate) used: u32,
    /// Listings in the series: the pages of skipped tenants in a row since the refill or since the
    /// last listing that found a tenant to visit, extra or not.
    pub(crate) listings: u32,
    /// Each job half's marker before the series' first listing (`None`: from the first tenant).
    pub(crate) start: [Option<TenantId>; 2],
    /// Each job half has walked past its start since the series' first listing.
    pub(crate) came_round: [bool; 2],
}

/// What [`relist`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    /// List again at once.
    Relist,
    /// Wait for the poll, a wake or a job's end, as before.
    Wait,
    /// It would list again, but the budget is spent (`zn_jobs_relist_capped_total`).
    Capped,
}

/// Whether the loop lists again at once after a listing that told `r` (`None`: nothing listed, an
/// error or a timeout), at `now`, with at most `max` extra listings per `poll`. It relists when the
/// page was all skipped tenants, it was full, a job half has not yet walked round past where the
/// series started, and the budget has room. The budget refills once `poll` has passed since the
/// last refill, so job ends and wakes never multiply it, and only on the `first` decision after the
/// loop's wait (#772): a chain of listings that each take a long time never crosses a refill, so one
/// chain is at most `max` extra listings and one wrap. The series starts over with the refill and
/// after a page with a tenant to visit: the wrap bounds a run of skipped pages, and the walk past a
/// visited tenant is new ground (the budget still bounds the listings of a poll).
pub(crate) fn relist(
    state: &mut RelistBudget,
    r: Option<&Relist>,
    now: Instant,
    poll: Duration,
    max: u32,
    first: bool,
) -> Next {
    let Some(r) = r else {
        return Next::Wait;
    };
    let due = first
        && state
            .refilled
            .and_then(|at| at.checked_add(poll))
            .is_none_or(|next| now >= next);
    if due {
        state.refilled = Some(now);
        state.used = 0;
        state.listings = 0;
    }
    if !r.skips_only {
        state.listings = 0;
        return Next::Wait;
    }
    if state.listings == 0 {
        state.start = r.before;
        state.came_round = [false; 2];
    }
    state.listings = state.listings.saturating_add(1);
    // From the series' second listing on: a half whose walk passed its start has wrapped. (The
    // first listing starts at the start itself, and a `None` start reads as the first id, which a
    // walk from the first tenant always passes.)
    if state.listings > 1 {
        for half in 0..2 {
            let start = state.start[half].map_or(i64::MIN, |t| t.0);
            if passed(r.before[half], r.answer[half], start) {
                state.came_round[half] = true;
            }
        }
    }
    if max == 0 || !r.full || state.came_round.iter().all(|&w| w) {
        return Next::Wait;
    }
    if state.used >= max {
        return Next::Capped;
    }
    state.used = state.used.saturating_add(1);
    Next::Relist
}

impl Worker {
    /// [`relist`] with this worker's settings, counted (`zn_jobs_relists_total`,
    /// `zn_jobs_relist_capped_total`).
    fn relists(&self, budget: &mut RelistBudget, r: Option<&Relist>, first: bool) -> bool {
        let config = &self.inner.config;
        match relist(
            budget,
            r,
            Instant::now(),
            config.poll,
            config.relist_max,
            first,
        ) {
            Next::Relist => {
                self.inner.metrics.relisted();
                true
            }
            Next::Capped => {
                self.inner.metrics.relist_capped();
                false
            }
            Next::Wait => false,
        }
    }
}

#[cfg(test)]
mod tests;

// ── a tenant whose due jobs are all of kinds no worker here runs | back-off to the burial (#776) ──

/// The longest skip after a barren visit: `max` (`ZN_JOBS_BARREN_MAX_MS`), or the time until the
/// visit's first burial of a job no worker runs when that is longer (`bury_in`, set only when every
/// due job it saw is of a kind outside the worker's own). Nothing this worker runs can come due for
/// the tenant before then without the listing counting more due jobs or another admission, and
/// either ends the skip ([`skipped`]); at that time the visit buries the job, which ends it too.
/// Without it 5,000 such tenants were visited 84 times a second for the whole grace (#776).
pub(crate) fn skip_cap(max: Duration, bury_in: Option<Duration>) -> Duration {
    bury_in.map_or(max, |b| b.max(max))
}

/// A drop of the due count of a tenant skipped past the longest skip ([`Skip::past_max`]), seen at
/// `now`: the skip ends at most the longest skip from now, and the next barren visit is held to it
/// ([`Skip::capped`]). Another worker leasing the tenant's jobs of a kind it runs could hide a job
/// enqueued in the same while (one out, one in: the count stays), which then waits at most this
/// long; only one out and one in within a single listing interval, with no drop seen after, still
/// waits up to the burial (docs/decisions.md 2.3 "To the burial").
pub(crate) fn cut(skip: &mut Skip, now: Instant) {
    let Some(max) = skip.past_max.take() else {
        return;
    };
    if let Some(end) = now.checked_add(max) {
        skip.until = skip.until.min(end);
    }
    skip.capped = true;
}

/// The two barren gauges from one map (#772): the skips kept, and the backed-off count of the last
/// walk never above them (a skip dropped since then is not backed off).
pub(crate) fn gauges(barren: &Barren) -> (usize, usize) {
    let kept = barren.skips.len();
    (kept, barren.backed_off.min(kept))
}
