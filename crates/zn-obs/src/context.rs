//! The context of one unit of work (a request, a job run, a tick): its ids, channel, route, tenant,
//! user and company, and the [`Stats`] the database hooks count into it. It lives in a tokio
//! task-local for the duration of [`scope`]: plain `Cell`s, no atomics, no allocation.
//!
//! Work spawned onto another task is not counted (as with `zn_sql::meter`); [`carry`] moves the ids
//! (not the counts) onto it so its logs still correlate. Tokio drops a scoped future with the
//! task-local still set, so a guard inside the scope reads the counts of a cut request
//! ([`snapshot`]).

use std::cell::Cell;
use std::future::Future;
use std::time::{Duration, Instant};

use crate::ids::{Ids, SpanId, new_span, new_trace};

/// Where a unit of work came from. The process-wide statement counters add `other` for work outside
/// any scope ([`Channel::LABELS`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    /// An HTTP request from a client.
    Http,
    /// An in-process request through the server's own router (`zn_server::local`, the CLI).
    Local,
    /// A job run.
    Job,
    /// A schedule tick.
    Schedule,
    /// A module install or upgrade.
    Install,
    /// Startup work.
    Boot,
}

impl Channel {
    /// The label values of the process counters, in index order; the last is work outside a scope.
    pub const LABELS: &'static [&'static str] = &[
        "http", "local", "job", "schedule", "install", "boot", "other",
    ];

    /// The index of `other` in [`Channel::LABELS`].
    pub const OTHER: usize = 6;

    /// The channel's label value.
    #[must_use]
    pub fn name(self) -> &'static str {
        Self::LABELS[self.index()]
    }

    /// The channel's index in [`Channel::LABELS`].
    #[must_use]
    pub fn index(self) -> usize {
        match self {
            Self::Http => 0,
            Self::Local => 1,
            Self::Job => 2,
            Self::Schedule => 3,
            Self::Install => 4,
            Self::Boot => 5,
        }
    }
}

/// A route template's index in the caller's route table (a closed set fixed at startup).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RouteId(pub u16);

/// How a scope begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Begin {
    pub channel: Channel,
    /// The caller's trace, when it is trusted (`ZN_TRACE_TRUST_PARENT`): the scope joins it.
    pub parent: Option<Ids>,
    pub tenant: Option<i64>,
}

impl Begin {
    #[must_use]
    pub fn new(channel: Channel) -> Self {
        Self {
            channel,
            parent: None,
            tenant: None,
        }
    }

    #[must_use]
    pub fn parent(mut self, parent: Option<Ids>) -> Self {
        self.parent = parent;
        self
    }

    #[must_use]
    pub fn tenant(mut self, tenant: Option<i64>) -> Self {
        self.tenant = tenant;
        self
    }
}

/// What one unit of work sent to the database: the same counts as `zn_sql::meter`, plus the time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stats {
    /// SQL statements the server ran.
    pub statements: u32,
    /// Requests that each waited for the server's ready answer.
    pub syncs: u32,
    /// Statements prepared.
    pub prepares: u32,
    /// Waves: requests sent while nothing else of the unit was in flight.
    pub round_trips: u32,
    /// Time with at least one request in flight.
    pub db: Duration,
    /// The longest wave.
    pub slowest_wave: Duration,
}

/// What one unit of work's module logic calls took on the engine threads ([`sandbox`]); kept apart
/// from [`Stats`], which the database hooks copy on every send.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sandbox {
    /// Calls answered by an engine thread; a call refused at submission never reached one.
    pub calls: u32,
    /// Time those calls ran on their engine thread.
    pub ran: Duration,
    /// Time those calls waited in their engine thread's queue before it took them.
    pub waited: Duration,
}

/// What one unit of work's aggregate reads met at the request pool's aggregate share
/// ([`aggregate`]; docs/decisions.md 8 "Aggregate share"): kept apart from [`Stats`] like
/// [`Sandbox`]. All zero for work that read no aggregate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Aggregates {
    /// Aggregate reads let through.
    pub admitted: u32,
    /// Aggregate reads refused because the tenant held its share for the whole wait.
    pub refused_tenant: u32,
    /// Aggregate reads refused because every slot was in use for the whole wait.
    pub refused_total: u32,
    /// Time those reads waited for a slot, admitted or refused.
    pub waited: Duration,
}

impl Aggregates {
    /// Whether the work met the aggregate share at all.
    #[must_use]
    pub fn any(&self) -> bool {
        self.admitted > 0 || self.refused()
    }

    /// Whether the share refused one of its reads.
    #[must_use]
    pub fn refused(&self) -> bool {
        self.refused_tenant > 0 || self.refused_total > 0
    }
}

/// How the aggregate share answered one read ([`aggregate`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Admitted,
    /// The tenant held its share for the whole wait.
    RefusedTenant,
    /// Every slot was in use for the whole wait.
    RefusedTotal,
}

/// What one unit of work's delete walks read ([`walk`]; #743): kept apart from [`Stats`] like
/// [`Sandbox`]. All zero for work that walked no delete.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Walk {
    /// Delete walks run, settled or not.
    pub walks: u32,
    /// Rows those walks reached past their roots (each walk's last try).
    pub rows: u64,
    /// Pages those walks read, every try and every empty last page counted.
    pub pages: u32,
}

/// A unit of work as it ended (or as it stands, from [`snapshot`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Finished {
    pub ids: Ids,
    /// The caller's span, when the scope joined a trusted parent.
    pub parent: Option<SpanId>,
    pub channel: Channel,
    pub route: Option<RouteId>,
    pub tenant: Option<i64>,
    pub user: Option<i64>,
    pub company: Option<i64>,
    pub stats: Stats,
    /// Its module logic calls.
    pub sandbox: Sandbox,
    /// Its aggregate reads at the aggregate share.
    pub aggregates: Aggregates,
    /// Its delete walks.
    pub walk: Walk,
    /// Time since the scope began.
    pub elapsed: Duration,
}

pub(crate) struct Ctx {
    ids: Ids,
    parent: Option<SpanId>,
    channel: Channel,
    start: Instant,
    route: Cell<Option<RouteId>>,
    tenant: Cell<Option<i64>>,
    user: Cell<Option<i64>>,
    company: Cell<Option<i64>>,
    stats: Cell<Stats>,
    in_flight: Cell<u32>,
    wave_start: Cell<Option<Instant>>,
    sandbox: Cell<Sandbox>,
    aggregates: Cell<Aggregates>,
    walk: Cell<Walk>,
}

tokio::task_local! {
    pub(crate) static CTX: Ctx;
}

impl Ctx {
    fn new(begin: Begin) -> Self {
        let (ids, parent) = match begin.parent {
            Some(p) => (
                Ids {
                    trace: p.trace,
                    span: new_span(),
                    sampled: p.sampled,
                },
                Some(p.span),
            ),
            None => (
                Ids {
                    trace: new_trace(),
                    span: new_span(),
                    sampled: false,
                },
                None,
            ),
        };
        Self {
            ids,
            parent,
            channel: begin.channel,
            start: Instant::now(),
            route: Cell::new(None),
            tenant: Cell::new(begin.tenant),
            user: Cell::new(None),
            company: Cell::new(None),
            stats: Cell::new(Stats::default()),
            in_flight: Cell::new(0),
            wave_start: Cell::new(None),
            sandbox: Cell::new(Sandbox::default()),
            aggregates: Cell::new(Aggregates::default()),
            walk: Cell::new(Walk::default()),
        }
    }

    /// The same ids and who, fresh counts.
    fn carried(&self) -> Self {
        Self {
            ids: self.ids,
            parent: self.parent,
            channel: self.channel,
            start: Instant::now(),
            route: Cell::new(self.route.get()),
            tenant: Cell::new(self.tenant.get()),
            user: Cell::new(self.user.get()),
            company: Cell::new(self.company.get()),
            stats: Cell::new(Stats::default()),
            in_flight: Cell::new(0),
            wave_start: Cell::new(None),
            sandbox: Cell::new(Sandbox::default()),
            aggregates: Cell::new(Aggregates::default()),
            walk: Cell::new(Walk::default()),
        }
    }

    fn finished(&self) -> Finished {
        self.finished_after(self.start.elapsed())
    }

    /// What [`Ctx::finished`] says, with `elapsed` given (no clock read).
    fn finished_after(&self, elapsed: Duration) -> Finished {
        Finished {
            ids: self.ids,
            parent: self.parent,
            channel: self.channel,
            route: self.route.get(),
            tenant: self.tenant.get(),
            user: self.user.get(),
            company: self.company.get(),
            stats: self.stats.get(),
            sandbox: self.sandbox.get(),
            aggregates: self.aggregates.get(),
            walk: self.walk.get(),
            elapsed,
        }
    }

    /// Counts a request; returns the channel and whether it opened a wave.
    pub(crate) fn start_send(&self, statements: u32, prepare: bool) -> (Channel, bool) {
        let mut s = self.stats.get();
        let opens = self.in_flight.get() == 0;
        if opens {
            s.round_trips = s.round_trips.saturating_add(1);
            self.wave_start.set(Some(Instant::now()));
        }
        s.statements = s.statements.saturating_add(statements);
        s.syncs = s.syncs.saturating_add(1);
        s.prepares = s.prepares.saturating_add(u32::from(prepare));
        self.stats.set(s);
        self.in_flight.set(self.in_flight.get().saturating_add(1));
        (self.channel, opens)
    }

    /// Opens a wave of requests sent without waiting for each other ([`crate::db::hold`]): a round
    /// trip unless one is in flight already, and in flight itself (no statement, no sync) until its
    /// [`Ctx::end_send`]. Returns the channel and whether it opened a wave.
    pub(crate) fn start_hold(&self) -> (Channel, bool) {
        let opens = self.in_flight.get() == 0;
        if opens {
            let mut s = self.stats.get();
            s.round_trips = s.round_trips.saturating_add(1);
            self.stats.set(s);
            self.wave_start.set(Some(Instant::now()));
        }
        self.in_flight.set(self.in_flight.get().saturating_add(1));
        (self.channel, opens)
    }

    /// Ends a request; the last one in flight closes the wave and adds its time.
    pub(crate) fn end_send(&self) {
        let left = self.in_flight.get().saturating_sub(1);
        self.in_flight.set(left);
        if left == 0
            && let Some(started) = self.wave_start.take()
        {
            let wave = started.elapsed();
            let mut s = self.stats.get();
            s.db = s.db.saturating_add(wave);
            s.slowest_wave = s.slowest_wave.max(wave);
            self.stats.set(s);
        }
    }
}

/// Runs `f` as one unit of work and returns what it counted.
pub async fn scope<F: Future>(begin: Begin, f: F) -> (F::Output, Finished) {
    let ctx = Ctx::new(begin);
    let start = ctx.start;
    // Built without a clock read: the clock is read only if it is ever used.
    let fallback = ctx.finished_after(Duration::ZERO);
    CTX.scope(ctx, async move {
        let out = f.await;
        // Always inside the scope here; the fallback only keeps this free of a panic path.
        let done = CTX.try_with(Ctx::finished).unwrap_or_else(|_| Finished {
            elapsed: start.elapsed(),
            ..fallback
        });
        (out, done)
    })
    .await
}

/// The ids of the unit of work this task runs, if any.
#[must_use]
pub fn current() -> Option<Ids> {
    CTX.try_with(|c| c.ids).ok()
}

/// The unit of work as it stands now, if this task runs one.
#[must_use]
pub fn snapshot() -> Option<Finished> {
    CTX.try_with(Ctx::finished).ok()
}

/// Names the route of the current unit of work (no-op outside a scope).
pub fn set_route(route: RouteId) {
    let _ = CTX.try_with(|c| c.route.set(Some(route)));
}

/// Names the tenant of the current unit of work (no-op outside a scope).
pub fn set_tenant(tenant: i64) {
    let _ = CTX.try_with(|c| c.tenant.set(Some(tenant)));
}

/// Names the user of the current unit of work (no-op outside a scope).
pub fn set_user(user: i64) {
    let _ = CTX.try_with(|c| c.user.set(Some(user)));
}

/// Names the company the user works in for the current unit of work (no-op outside a scope).
pub fn set_company(company: i64) {
    let _ = CTX.try_with(|c| c.company.set(Some(company)));
}

/// Runs `f` (for another task) with the current ids, tenant, user and company, and counts of its
/// own that are dropped: its logs correlate, its statements are not added to the caller's.
pub async fn carry<F: Future>(f: F) -> F::Output {
    match CTX.try_with(Ctx::carried) {
        Ok(ctx) => CTX.scope(ctx, f).await,
        Err(_) => f.await,
    }
}

/// Counts one module logic call answered by an engine thread for the current unit of work: `waited`
/// in its thread's queue, `ran` on the thread (no-op outside a scope). The logic runtime calls it in
/// the caller's task once the answer is back, so it costs a few cell updates, no lock.
pub fn sandbox(waited: Duration, ran: Duration) {
    let _ = CTX.try_with(|c| {
        let mut s = c.sandbox.get();
        s.calls = s.calls.saturating_add(1);
        s.ran = s.ran.saturating_add(ran);
        s.waited = s.waited.saturating_add(waited);
        c.sandbox.set(s);
    });
}

// ── the aggregate share's answers per unit of work (#606) ──

/// Counts one aggregate read's answer from the aggregate share for the current unit of work, after
/// `waited` for a slot (no-op outside a scope). zn-sql calls it in the caller's task once the share
/// answered, so it costs a few cell updates, no lock.
pub fn aggregate(waited: Duration, admission: Admission) {
    let _ = CTX.try_with(|c| {
        let mut a = c.aggregates.get();
        match admission {
            Admission::Admitted => a.admitted = a.admitted.saturating_add(1),
            Admission::RefusedTenant => a.refused_tenant = a.refused_tenant.saturating_add(1),
            Admission::RefusedTotal => a.refused_total = a.refused_total.saturating_add(1),
        }
        a.waited = a.waited.saturating_add(waited);
        c.aggregates.set(a);
    });
}

// ── the delete walks per unit of work (#743) ──

/// Counts one delete walk for the current unit of work: `rows` reached past its roots, `pages`
/// read over all its tries (no-op outside a scope). zn-logic calls it once per walk, settled,
/// failed or unsettled alike, so it costs a few cell updates, no lock.
pub fn walk(rows: u64, pages: u32) {
    let _ = CTX.try_with(|c| {
        let mut w = c.walk.get();
        w.walks = w.walks.saturating_add(1);
        w.rows = w.rows.saturating_add(rows);
        w.pages = w.pages.saturating_add(pages);
        c.walk.set(w);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::parse_traceparent;

    #[tokio::test]
    async fn a_scope_counts_and_names_its_work() {
        let (out, done) = scope(Begin::new(Channel::Http).tenant(Some(7)), async {
            set_route(RouteId(3));
            set_user(11);
            set_company(5);
            assert!(current().is_some());
            let now = snapshot().map(|f| (f.tenant, f.user, f.company, f.route));
            assert_eq!(now, Some((Some(7), Some(11), Some(5), Some(RouteId(3)))));
            42
        })
        .await;
        assert_eq!(out, 42);
        assert_eq!(done.channel, Channel::Http);
        assert_eq!(
            (done.tenant, done.user, done.company),
            (Some(7), Some(11), Some(5))
        );
        assert_eq!(done.parent, None);
        assert!(!done.ids.sampled);
        // Outside a scope nothing is current and the setters are no-ops.
        assert_eq!(current(), None);
        assert_eq!(snapshot(), None);
        set_user(1);
        set_tenant(1);
        set_company(1);
        set_route(RouteId(1));
    }

    #[tokio::test]
    async fn a_trusted_parent_is_joined() {
        let parent = parse_traceparent(b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
        let ((), done) = scope(Begin::new(Channel::Http).parent(parent), async {}).await;
        assert_eq!(Some(done.ids.trace), parent.map(|p| p.trace));
        assert_eq!(done.parent, parent.map(|p| p.span));
        assert_ne!(Some(done.ids.span), parent.map(|p| p.span));
        assert!(done.ids.sampled);
    }

    #[tokio::test]
    async fn carry_moves_ids_not_counts() {
        let ((), done) = scope(Begin::new(Channel::Job), async {
            set_tenant(9);
            let outer = current();
            let inner = carry(async {
                drop(crate::db::sent(1, false));
                (
                    current(),
                    snapshot().map(|f| (f.tenant, f.stats.statements)),
                )
            })
            .await;
            assert_eq!(inner.0, outer);
            assert_eq!(inner.1, Some((Some(9), 1)));
        })
        .await;
        assert_eq!(done.stats.statements, 0, "the carried work counted apart");
        assert_eq!(carry(async { current() }).await, None);
    }

    #[test]
    fn channel_labels_line_up() {
        for c in [
            Channel::Http,
            Channel::Local,
            Channel::Job,
            Channel::Schedule,
            Channel::Install,
            Channel::Boot,
        ] {
            assert_eq!(Channel::LABELS[c.index()], c.name());
        }
        assert_eq!(Channel::LABELS[Channel::OTHER], "other");
    }

    #[tokio::test]
    async fn a_dropped_scope_still_sees_its_counts_in_a_guard() {
        struct Guard(std::rc::Rc<Cell<Option<u32>>>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.set(snapshot().map(|f| f.stats.statements));
            }
        }
        let seen = std::rc::Rc::new(Cell::new(None));
        let guard_seen = seen.clone();
        let fut = scope(Begin::new(Channel::Http), async move {
            let _guard = Guard(guard_seen);
            let _held = crate::db::sent(2, false);
            std::future::pending::<()>().await;
        });
        // Polled once (the guard and the request exist), then dropped like a cut request.
        let mut fut = Box::pin(fut);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        drop(fut);
        assert_eq!(
            seen.get(),
            Some(2),
            "tokio drops the inner future inside the scope"
        );
    }

    #[tokio::test]
    async fn sandbox_calls_add_up_in_their_scope_only() {
        let ((), done) = scope(Begin::new(Channel::Job), async {
            sandbox(Duration::from_millis(2), Duration::from_millis(5));
            sandbox(Duration::from_millis(1), Duration::from_millis(3));
        })
        .await;
        let s = done.sandbox;
        assert_eq!(
            (s.calls, s.ran, s.waited),
            (2, Duration::from_millis(8), Duration::from_millis(3))
        );
        // Outside a scope it is a no-op, and a scope without calls counts none.
        sandbox(Duration::from_secs(1), Duration::from_secs(1));
        let ((), idle) = scope(Begin::new(Channel::Http), async {}).await;
        assert_eq!(idle.sandbox, Sandbox::default());
    }

    #[tokio::test]
    async fn aggregate_answers_add_up_in_their_scope_only() {
        let ms = Duration::from_millis;
        let ((), done) = scope(Begin::new(Channel::Http), async {
            aggregate(ms(0), Admission::Admitted);
            aggregate(ms(4), Admission::RefusedTenant);
            aggregate(ms(6), Admission::RefusedTotal);
            aggregate(ms(1), Admission::Admitted);
        })
        .await;
        let a = done.aggregates;
        assert_eq!(
            (a.admitted, a.refused_tenant, a.refused_total, a.waited),
            (2, 1, 1, ms(11))
        );
        assert!(a.any() && a.refused());
        // Admitted only: met the share, refused nothing.
        let ((), let_through) = scope(Begin::new(Channel::Http), async {
            aggregate(ms(0), Admission::Admitted);
        })
        .await;
        assert!(let_through.aggregates.any() && !let_through.aggregates.refused());
        // Outside a scope it is a no-op, and a scope without aggregates counts none.
        aggregate(Duration::from_secs(1), Admission::RefusedTotal);
        let ((), idle) = scope(Begin::new(Channel::Http), async {}).await;
        assert_eq!(idle.aggregates, Aggregates::default());
        assert!(!idle.aggregates.any() && !idle.aggregates.refused());
        // A carried scope starts from none.
        let ((), outer) = scope(Begin::new(Channel::Http), async {
            aggregate(ms(2), Admission::Admitted);
            carry(async { aggregate(ms(3), Admission::RefusedTotal) }).await;
        })
        .await;
        assert_eq!(
            (outer.aggregates.admitted, outer.aggregates.refused_total),
            (1, 0)
        );
    }

    #[tokio::test]
    async fn delete_walks_add_up_in_their_scope_only() {
        let ((), done) = scope(Begin::new(Channel::Http), async {
            walk(249, 2);
            walk(0, 1);
            // A nested scope counts its own walks, not its parent's, and a carried one too.
            let ((), inner) = scope(Begin::new(Channel::Job), async { walk(5, 3) }).await;
            assert_eq!(
                (inner.walk.walks, inner.walk.rows, inner.walk.pages),
                (1, 5, 3)
            );
            let carried = carry(async {
                walk(7, 1);
                snapshot().map(|f| f.walk.rows)
            })
            .await;
            assert_eq!(carried, Some(7));
        })
        .await;
        let w = done.walk;
        assert_eq!((w.walks, w.rows, w.pages), (2, 249, 3));
        // Outside a scope it is a no-op, and a scope without walks counts none.
        walk(1, 1);
        let ((), idle) = scope(Begin::new(Channel::Http), async {}).await;
        assert_eq!(idle.walk, Walk::default());
    }
}
