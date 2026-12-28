//! The lanes of a [`super::Db`] (`docs/decisions.md` section 8, "Lanes"): who waits for a connection,
//! for how long, and how fairly across tenants; what each lane counts for metrics; and how a lane
//! reopens connections without a storm.
//!
//! - [`Gate`]: the permits of a leased lane (writers, scanners) with a per-tenant share. A tenant
//!   already holding its share waits for one of its own to come back, never for the last free
//!   connection, and only that tenant's waiters are woken when one does; every wait ends after
//!   [`super::Waits::connection`] with `ZN-S327`. The share map holds only tenants that hold a
//!   permit, so it never has more entries than the lane has connections; the wake map only tenants
//!   with a caller waiting (each wait is bounded, so it empties as they end). Entries go at zero.
//! - [`Backoff`]: after a failed reopen the lane waits 100 ms, doubling to 5 s, with full jitter,
//!   before it tries again; callers in that window fail fast (`ZN-S320`) instead of each opening a
//!   connection of its own.
//! - [`Counters`]: waits, refusals, statement and lock timeouts, reopens; read through
//!   [`super::Db::lanes`].

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::BuildHasher;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

use tokio_postgres::Client;

use super::generic::Slots;
use super::{Owned, lock};
use crate::error::{DEADLOCK_DETECTED, DbError, LOCK_NOT_AVAILABLE};
use crate::query::TenantId;

/// A lane of connections, as errors, logs and metrics name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    /// The shared, pipelined readers: primary-key probes (form reads, sign-in).
    Point,
    /// The leased scanners: searches, lists, counts, groups.
    Range,
    /// The leased writers: one transaction each.
    Write,
}

impl Lane {
    /// The lane's name in logs and metric labels.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Point => "point",
            Self::Range => "range",
            Self::Write => "write",
        }
    }
}

impl fmt::Display for Lane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Point => "reader",
            Self::Range => "scanner",
            Self::Write => "writer",
        })
    }
}

/// What one lane did since the pool opened, for metrics (rule 20): `lane_wait_seconds` is
/// `wait_total` over `waits`, `statement_timeouts_total` is `statement_timeouts`. The lane is the only
/// label: never the tenant, never the route.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LaneStat {
    /// Connections of the lane (0: range reads share the readers).
    pub size: usize,
    /// Connections leased now (writers, scanners), or statements in flight (readers).
    pub in_use: usize,
    /// Connections open now: on a leased lane those that exist or are being opened, on the readers
    /// those the server has not closed (never more than `size`).
    pub open: usize,
    /// Leases that had to wait for a connection or for the tenant's share.
    pub waits: u64,
    /// Time spent in those waits, summed.
    pub wait_total: Duration,
    /// Leases refused after the wait (`ZN-S327`).
    pub busy: u64,
    /// Statements ended by `statement_timeout` (`57014`).
    pub statement_timeouts: u64,
    /// Lock waits ended by `lock_timeout` (`55P03`).
    pub lock_timeouts: u64,
    /// Transactions Postgres rolled back to end a deadlock (`40P01`, #762).
    pub deadlocks: u64,
    /// Connections opened after the pool started (a lost or closed one replaced).
    pub reopens: u64,
    /// Scanners dropped in the middle of an answer (a page the answer budget cut, or a read
    /// stopped on this side), each replaced by a reopen (`docs/decisions.md` section 3 "Bytes and
    /// memory in flight").
    pub cut_drops: u64,
    /// Delete walks run again because the walk before read another tally than its lock (#741,
    /// docs/decisions.md 2.2 "Rows attached during a walk").
    pub walk_redos: u64,
    /// Deletes refused because no walk of `WALK_TRIES` settled (`ZN-S333`).
    pub walk_refusals: u64,
}

/// Every lane's [`LaneStat`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LaneStats {
    pub point: LaneStat,
    pub range: LaneStat,
    pub write: LaneStat,
}

/// The counters behind a [`LaneStat`].
#[derive(Default)]
pub(crate) struct Counters {
    waits: AtomicU64,
    wait_micros: AtomicU64,
    busy: AtomicU64,
    statement_timeouts: AtomicU64,
    lock_timeouts: AtomicU64,
    deadlocks: AtomicU64,
    reopens: AtomicU64,
    in_flight: AtomicUsize,
    cut_drops: AtomicU64,
    walk_redos: AtomicU64,
    walk_refusals: AtomicU64,
}

impl Counters {
    pub(crate) fn snapshot(&self, size: usize, in_use: usize, open: usize) -> LaneStat {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        LaneStat {
            size,
            in_use,
            open,
            waits: get(&self.waits),
            wait_total: Duration::from_micros(get(&self.wait_micros)),
            busy: get(&self.busy),
            statement_timeouts: get(&self.statement_timeouts),
            lock_timeouts: get(&self.lock_timeouts),
            deadlocks: get(&self.deadlocks),
            reopens: get(&self.reopens),
            cut_drops: get(&self.cut_drops),
            walk_redos: get(&self.walk_redos),
            walk_refusals: get(&self.walk_refusals),
        }
    }

    pub(crate) fn reopened(&self) {
        self.reopens.fetch_add(1, Ordering::Relaxed);
    }

    /// A scanner dropped in the middle of an answer.
    pub(crate) fn cut_dropped(&self) {
        self.cut_drops.fetch_add(1, Ordering::Relaxed);
    }

    /// A delete's walk run again ([`LaneStat::walk_redos`]).
    pub(crate) fn walk_redone(&self) {
        self.walk_redos.fetch_add(1, Ordering::Relaxed);
    }

    /// A delete refused for a walk that never settled ([`LaneStat::walk_refusals`]).
    pub(crate) fn walk_refused(&self) {
        self.walk_refusals.fetch_add(1, Ordering::Relaxed);
    }

    fn waited(&self, d: Duration) {
        self.waits.fetch_add(1, Ordering::Relaxed);
        let micros = u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        self.wait_micros.fetch_add(micros, Ordering::Relaxed);
    }

    /// Statements in flight on a shared lane.
    pub(crate) fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Relaxed)
    }

    /// Counts one statement in flight until the guard drops.
    pub(crate) fn flying(&self) -> Flying<'_> {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        Flying(self)
    }

    /// Counts a timeout or a lost deadlock of `lane` and logs it with the lane and the SQLSTATE
    /// (never the tenant, the statement or Postgres's detail, which names relations, rule 19);
    /// passes the result on.
    pub(crate) fn seen<T>(&self, lane: Lane, r: Result<T, DbError>) -> Result<T, DbError> {
        // Counted before a read's is mapped below, which reads as a lock timeout after.
        let deadlocked = matches!(&r, Err(e) if e.sqlstate() == Some(DEADLOCK_DETECTED));
        // A read waits only behind a schema change (it takes `AccessShareLock`), also when it
        // loses a deadlock there: say so, so the answer is "busy", never "another change holds
        // the record".
        let r = r.map_err(|e| match e {
            DbError::Query {
                sqlstate: Some(s),
                message,
                ..
            } if (s == LOCK_NOT_AVAILABLE || s == DEADLOCK_DETECTED) && lane != Lane::Write => {
                let sqlstate = if s == DEADLOCK_DETECTED {
                    DEADLOCK_DETECTED
                } else {
                    LOCK_NOT_AVAILABLE
                };
                DbError::ReadLocked {
                    lane,
                    sqlstate,
                    message,
                }
            }
            other => other,
        });
        if deadlocked {
            self.deadlocks.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                lane = lane.name(),
                sqlstate = DEADLOCK_DETECTED,
                "a transaction lost a deadlock and was rolled back"
            );
        } else if let Err(e) = &r {
            match e.sqlstate() {
                Some("57014") => {
                    self.statement_timeouts.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(
                        lane = lane.name(),
                        sqlstate = "57014",
                        "a statement ran past its statement_timeout"
                    );
                }
                Some("55P03") => {
                    self.lock_timeouts.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(
                        lane = lane.name(),
                        sqlstate = "55P03",
                        "a lock wait ran past its lock_timeout"
                    );
                }
                _ => {}
            }
        }
        r
    }
}

/// One statement in flight on a shared lane.
pub(crate) struct Flying<'a>(&'a Counters);

impl Drop for Flying<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The permits of a leased lane and the per-tenant share.
pub(crate) struct Gate {
    lane: Lane,
    size: usize,
    permits: Arc<Semaphore>,
    /// Permits held per tenant; only tenants holding one have an entry.
    held: Mutex<HashMap<i64, usize>>,
    /// Per tenant with a caller waiting for its share: woken when that tenant gives a permit back.
    waiting: Mutex<HashMap<i64, Waiting>>,
    per_tenant: usize,
    wait: Duration,
    pub(crate) counters: Counters,
}

/// The wake of one tenant's waiters, and how many there are.
struct Waiting {
    notify: Arc<Notify>,
    waiters: usize,
}

/// One caller waiting for its tenant's share; dropping it leaves the wake map.
struct Watch<'a> {
    gate: &'a Gate,
    tenant: i64,
    notify: Arc<Notify>,
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        let mut waiting = lock(&self.gate.waiting);
        if let Some(w) = waiting.get_mut(&self.tenant) {
            w.waiters -= 1;
            if w.waiters == 0 {
                waiting.remove(&self.tenant);
            }
        }
    }
}

/// A permit of the lane held by one tenant; dropping it gives both back.
pub(crate) struct Share {
    gate: Arc<Gate>,
    tenant: i64,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Share {
    fn drop(&mut self) {
        {
            let mut held = lock(&self.gate.held);
            if let Some(n) = held.get_mut(&self.tenant) {
                *n -= 1;
                if *n == 0 {
                    held.remove(&self.tenant);
                }
            }
        }
        // The permit goes back when `_permit` drops right after this; a waiter of this tenant woken
        // now and finding none queues on the semaphore, which hands it over first come, first
        // served. Other tenants' waiters wait for permits, not for this tenant's share: no wake.
        let wake = lock(&self.gate.waiting)
            .get(&self.tenant)
            .map(|w| w.notify.clone());
        if let Some(notify) = wake {
            notify.notify_waiters();
        }
    }
}

impl Gate {
    pub(crate) fn new(lane: Lane, size: usize, per_tenant: usize, wait: Duration) -> Self {
        Self {
            lane,
            size,
            permits: Arc::new(Semaphore::new(size)),
            held: Mutex::new(HashMap::new()),
            waiting: Mutex::new(HashMap::new()),
            per_tenant: per_tenant.max(1),
            wait,
            counters: Counters::default(),
        }
    }

    pub(crate) fn size(&self) -> usize {
        self.size
    }

    /// Permits held now.
    pub(crate) fn in_use(&self) -> usize {
        self.size - self.permits.available_permits()
    }

    /// Tenants holding a permit now (at most the lane size).
    #[cfg(test)]
    pub(crate) fn tenants(&self) -> usize {
        lock(&self.held).len()
    }

    /// Tenants with a caller waiting for their share now.
    #[cfg(test)]
    pub(crate) fn watched(&self) -> usize {
        lock(&self.waiting).len()
    }

    /// Joins `tenant`'s waiters.
    fn watch(&self, tenant: i64) -> Watch<'_> {
        let mut waiting = lock(&self.waiting);
        let w = waiting.entry(tenant).or_insert_with(|| Waiting {
            notify: Arc::new(Notify::new()),
            waiters: 0,
        });
        w.waiters += 1;
        Watch {
            gate: self,
            tenant,
            notify: w.notify.clone(),
        }
    }

    fn holding(&self, tenant: i64) -> usize {
        lock(&self.held).get(&tenant).copied().unwrap_or(0)
    }

    /// Takes the share for a permit already held; `false` when the tenant reached its share
    /// meanwhile (two of its leases queued at once).
    fn claim(&self, tenant: i64) -> bool {
        let mut held = lock(&self.held);
        let n = held.get(&tenant).copied().unwrap_or(0);
        if n >= self.per_tenant {
            return false;
        }
        held.insert(tenant, n + 1);
        true
    }

    /// A permit for `tenant`, within the lane's wait: first until the tenant is below its share
    /// (holding nothing meanwhile, so the free permits stay with other tenants), then first come,
    /// first served on the permits.
    ///
    /// # Errors
    /// `ZN-S327` after the wait, `ZN-S320` when the lane is closed.
    pub(crate) async fn acquire(self: &Arc<Self>, tenant: TenantId) -> Result<Share, DbError> {
        if self.holding(tenant.0) < self.per_tenant
            && let Ok(permit) = self.permits.clone().try_acquire_owned()
        {
            if self.claim(tenant.0) {
                return Ok(self.share(tenant, permit));
            }
            drop(permit);
        }
        let started = Instant::now();
        let r = self.wait_for(tenant, started).await;
        self.counters.waited(started.elapsed());
        if r.is_err() {
            self.counters.busy.fetch_add(1, Ordering::Relaxed);
        }
        r
    }

    async fn wait_for(
        self: &Arc<Self>,
        tenant: TenantId,
        started: Instant,
    ) -> Result<Share, DbError> {
        let deadline = tokio::time::Instant::from_std(started + self.wait);
        let watch = self.watch(tenant.0);
        loop {
            loop {
                let notified = watch.notify.notified();
                let mut notified = pin!(notified);
                notified.as_mut().enable();
                if self.holding(tenant.0) < self.per_tenant {
                    break;
                }
                if tokio::time::timeout_at(deadline, notified).await.is_err() {
                    return Err(self.busy(started));
                }
            }
            let permit =
                match tokio::time::timeout_at(deadline, self.permits.clone().acquire_owned()).await
                {
                    Ok(Ok(p)) => p,
                    Ok(Err(_)) => {
                        return Err(DbError::Connect("the connection set is closed".to_owned()));
                    }
                    Err(_) => return Err(self.busy(started)),
                };
            if self.claim(tenant.0) {
                return Ok(self.share(tenant, permit));
            }
            // Another lease of this tenant took the last of its share while this one queued: give
            // the permit to the next in line and wait for one of the tenant's own.
            drop(permit);
        }
    }

    fn share(self: &Arc<Self>, tenant: TenantId, permit: OwnedSemaphorePermit) -> Share {
        Share {
            gate: self.clone(),
            tenant: tenant.0,
            _permit: permit,
        }
    }

    fn busy(&self, started: Instant) -> DbError {
        DbError::Busy {
            lane: self.lane,
            waited_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        }
    }
}

/// The connections of a leased lane that exist or are being opened, at most its size. Every
/// connection of the lane is a [`Pooled`] (or a [`Reserved`] while it opens), and dropping either
/// gives its place back, so no path can leak one: a refill, a lazy open and a lease returned all
/// count against the same number.
pub(crate) struct Census {
    live: AtomicUsize,
    size: usize,
    /// Woken when a place or an idle connection comes back.
    pub(crate) freed: Notify,
}

impl Census {
    pub(crate) fn new(size: usize) -> Self {
        Self {
            live: AtomicUsize::new(0),
            size,
            freed: Notify::new(),
        }
    }

    /// Connections that exist or are being opened now.
    pub(crate) fn live(&self) -> usize {
        self.live.load(Ordering::Acquire)
    }

    /// A place for one more connection, while the lane has fewer than its size.
    pub(crate) fn reserve(self: &Arc<Self>) -> Option<Reserved> {
        self.live
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.size).then_some(n + 1)
            })
            .ok()
            .map(|_| Reserved {
                census: self.clone(),
                filled: false,
            })
    }

    fn release(&self) {
        self.live.fetch_sub(1, Ordering::AcqRel);
        self.freed.notify_waiters();
    }
}

/// A place reserved for a connection being opened; dropped unfilled (the open failed or was
/// cancelled), it is given back.
pub(crate) struct Reserved {
    census: Arc<Census>,
    filled: bool,
}

impl Reserved {
    pub(crate) fn fill(mut self, conn: Owned) -> Pooled {
        self.filled = true;
        Pooled {
            conn,
            census: self.census.clone(),
            prepared: Slots::default(),
        }
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        if !self.filled {
            self.census.release();
        }
    }
}

/// A connection of a leased lane; dropping it closes it ([`Owned`]) and gives its place back.
pub(crate) struct Pooled {
    conn: Owned,
    census: Arc<Census>,
    /// The generic statements prepared on it (docs/decisions.md 2.3 *Prepared lease*).
    prepared: Slots,
}

impl std::ops::Deref for Pooled {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.conn
    }
}

impl Drop for Pooled {
    fn drop(&mut self) {
        self.census.release();
    }
}

/// The first wait after a failed reopen, doubled after each further failure.
pub const BACKOFF_FIRST: Duration = Duration::from_millis(100);
/// The longest wait between reopens.
pub const BACKOFF_MAX: Duration = Duration::from_secs(5);

/// When a lane may next try to open a connection after a failure.
#[derive(Debug, Default)]
pub(crate) struct Backoff {
    failures: u32,
    until: Option<Instant>,
    /// When the last failure was counted: an open that started before it failed in the same
    /// window, so it does not double the wait again.
    counted: Option<Instant>,
}

impl Backoff {
    /// `ZN-S320` while the lane waits after a failed reopen.
    pub(crate) fn ready(&self, now: Instant) -> Result<(), DbError> {
        match self.until {
            Some(until) if now < until => Err(DbError::Connect(format!(
                "the last reconnect failed; the next try is in {} ms",
                until.duration_since(now).as_millis()
            ))),
            _ => Ok(()),
        }
    }

    /// An open that started at `started` failed at `now`. Concurrent opens that fail together count
    /// once: only an open started after the last counted failure doubles the wait.
    pub(crate) fn failed(&mut self, started: Instant, now: Instant) {
        if self.counted.is_some_and(|c| started <= c) {
            return;
        }
        let window = backoff_window(self.failures);
        self.failures = self.failures.saturating_add(1);
        self.until = Some(now + jitter(window));
        self.counted = Some(now);
    }

    pub(crate) fn succeeded(&mut self) {
        *self = Self::default();
    }
}

/// The upper end of the wait after `failures` earlier failures: 100 ms doubling, at most 5 s.
pub(crate) fn backoff_window(failures: u32) -> Duration {
    BACKOFF_FIRST
        .saturating_mul(2u32.saturating_pow(failures.min(16)))
        .min(BACKOFF_MAX)
}

/// A uniformly spread duration from 0 to `max` (full jitter), from the standard library's
/// per-process random hash keys; good enough to spread retries, never used for secrets.
#[must_use]
pub fn jitter(max: Duration) -> Duration {
    static DRAWS: AtomicU64 = AtomicU64::new(0);
    let draw = RandomState::new().hash_one(DRAWS.fetch_add(1, Ordering::Relaxed));
    let nanos = u64::try_from(max.as_nanos()).unwrap_or(u64::MAX);
    if nanos == 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos(draw % (nanos + 1).max(1))
}

/// The reopen of one shared connection: one at a time, with the lane's backoff.
pub(crate) struct Reopen {
    one: tokio::sync::Mutex<()>,
}

impl Reopen {
    pub(crate) fn new() -> Self {
        Self {
            one: tokio::sync::Mutex::new(()),
        }
    }

    /// Waits for any reopen in flight (at most `bound`) and holds the next one.
    ///
    /// # Errors
    /// `ZN-S320` when the reopen in flight takes longer than `bound`.
    pub(crate) async fn hold(
        &self,
        bound: Duration,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, DbError> {
        tokio::time::timeout(bound, self.one.lock())
            .await
            .map_err(|_| {
                DbError::Connect(format!(
                    "a reconnect in flight took longer than {} ms",
                    bound.as_millis()
                ))
            })
    }
}

// ── the generic statements a connection prepared | prepared lease (#661) ──

impl Pooled {
    /// The generic statements prepared on this connection ([`super::generic`]).
    pub(crate) fn slots(&self) -> &Slots {
        &self.prepared
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(size: usize, per_tenant: usize, wait_ms: u64) -> Arc<Gate> {
        Arc::new(Gate::new(
            Lane::Write,
            size,
            per_tenant,
            Duration::from_millis(wait_ms),
        ))
    }

    async fn take(g: &Arc<Gate>, tenant: i64) -> Result<Share, DbError> {
        g.acquire(TenantId(tenant)).await
    }

    #[tokio::test]
    async fn a_tenant_at_its_share_waits_while_another_gets_the_last_permit() {
        let g = gate(3, 2, 2000);
        let a1 = take(&g, 1).await;
        let a2 = take(&g, 1).await;
        assert!(a1.is_ok() && a2.is_ok());
        let waiting = tokio::spawn({
            let g = g.clone();
            async move { g.acquire(TenantId(1)).await.map(|s| s.tenant) }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished(), "tenant 1 holds its share of 2");
        let b = take(&g, 2).await;
        assert!(b.is_ok(), "tenant 2 gets the last permit at once");
        assert_eq!((g.in_use(), g.tenants()), (3, 2));
        drop(a1);
        let got = waiting.await.ok().and_then(Result::ok);
        assert_eq!(got, Some(1), "one of its own came back");
        let stat = g.counters.snapshot(g.size(), g.in_use(), g.size());
        assert_eq!((stat.waits, stat.busy), (1, 0));
        assert!(stat.wait_total >= Duration::from_millis(90), "{stat:?}");
    }

    #[tokio::test]
    async fn every_permit_leased_refuses_after_the_wait() {
        let g = gate(2, 1, 150);
        let (a, b) = (take(&g, 1).await, take(&g, 2).await);
        assert!(a.is_ok() && b.is_ok());
        let started = Instant::now();
        let refused = take(&g, 3).await.err();
        let took = started.elapsed();
        assert_eq!(refused.as_ref().map(DbError::code), Some("ZN-S327"));
        assert!(
            took >= Duration::from_millis(150) && took < Duration::from_millis(1000),
            "{took:?}"
        );
        assert!(refused.is_some_and(
            |e| matches!(e, DbError::Busy { lane: Lane::Write, waited_ms } if waited_ms >= 150)
        ));
        // The tenant at its share is refused after the same wait.
        let own = take(&g, 1).await.err().map(|e| e.code());
        assert_eq!(own, Some("ZN-S327"));
        let stat = g.counters.snapshot(g.size(), g.in_use(), g.size());
        assert_eq!((stat.busy, stat.in_use, stat.size), (2, 2, 2));
    }

    #[tokio::test]
    async fn the_share_map_holds_only_tenants_with_a_permit() {
        let g = gate(4, 3, 1000);
        let mut held = Vec::new();
        for t in 1..=4 {
            held.push(take(&g, t).await);
        }
        assert_eq!(g.tenants(), 4);
        held.clear();
        assert_eq!((g.tenants(), g.in_use()), (0, 0), "entries go at zero");
        // A lane of one: the whole lane is the share.
        let one = gate(1, 1, 50);
        let first = take(&one, 1).await;
        assert!(first.is_ok());
        assert_eq!(take(&one, 2).await.err().map(|e| e.code()), Some("ZN-S327"));
        drop(first);
        assert!(take(&one, 2).await.is_ok());
    }

    #[tokio::test]
    async fn two_leases_of_one_tenant_queued_at_once_keep_its_share() {
        // Share 1 of 3: both of tenant 1's leases queue behind the holders of tenants 2, 3 and 4.
        let g = gate(3, 1, 2000);
        let (x, y, z) = (take(&g, 2).await, take(&g, 3).await, take(&g, 4).await);
        assert!(x.is_ok() && y.is_ok() && z.is_ok());
        let lease = || {
            let g = g.clone();
            tokio::spawn(async move { g.acquire(TenantId(1)).await })
        };
        let (mut first, mut second) = (lease(), lease());
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop((x, y));
        tokio::time::sleep(Duration::from_millis(100)).await;
        // One of the two got a permit; the other waits for tenant 1's own, though a permit is free.
        assert_eq!(
            (g.tenants(), g.in_use()),
            (2, 2),
            "tenant 1 once, and tenant 4"
        );
        assert_ne!(first.is_finished(), second.is_finished());
        if second.is_finished() {
            std::mem::swap(&mut first, &mut second);
        }
        let held = first.await.ok().and_then(Result::ok);
        assert!(held.is_some());
        drop(held);
        let next = second.await.ok().and_then(Result::ok);
        assert_eq!(next.map(|s| s.tenant), Some(1));
    }

    #[test]
    fn the_census_never_counts_more_than_the_lane() {
        let c = Arc::new(Census::new(2));
        let (a, b) = (c.reserve(), c.reserve());
        assert!(a.is_some() && b.is_some());
        assert!(c.reserve().is_none(), "two places of two");
        assert_eq!(c.live(), 2);
        drop(a);
        assert_eq!(c.live(), 1, "an unfilled reservation gives its place back");
        assert!(c.reserve().is_some_and(|r| {
            drop(r);
            true
        }));
        drop(b);
        assert_eq!(c.live(), 0);
    }

    #[tokio::test]
    async fn only_the_tenant_whose_share_came_back_is_woken() {
        let g = gate(4, 1, 2000);
        let (a, b) = (take(&g, 1).await, take(&g, 2).await);
        assert!(a.is_ok() && b.is_ok());
        let wait = |t: i64| {
            let g = g.clone();
            tokio::spawn(async move { g.acquire(TenantId(t)).await })
        };
        let (one, two) = (wait(1), wait(2));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(g.watched(), 2, "each tenant has its own wake");
        drop(a);
        let woken = one.await.ok().and_then(Result::ok);
        assert!(woken.is_some(), "tenant 1 got its share back");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!two.is_finished(), "tenant 2 was not woken by tenant 1");
        assert_eq!(g.watched(), 1);
        drop(b);
        assert!(two.await.ok().and_then(Result::ok).is_some());
        assert_eq!(g.watched(), 0, "the wake map empties");
        drop(woken);
    }

    #[test]
    fn backoff_doubles_to_a_cap_with_full_jitter() {
        assert_eq!(backoff_window(0), Duration::from_millis(100));
        assert_eq!(backoff_window(1), Duration::from_millis(200));
        assert_eq!(backoff_window(5), Duration::from_millis(3200));
        assert_eq!(backoff_window(6), BACKOFF_MAX);
        assert_eq!(backoff_window(u32::MAX), BACKOFF_MAX);
        let max = Duration::from_millis(10);
        let draws: Vec<Duration> = (0..200).map(|_| jitter(max)).collect();
        assert!(draws.iter().all(|d| *d <= max));
        assert!(
            draws.windows(2).any(|w| w[0] != w[1]),
            "spread, not constant"
        );
        assert_eq!(jitter(Duration::ZERO), Duration::ZERO);
        let now = Instant::now();
        let mut b = Backoff::default();
        assert!(b.ready(now).is_ok());
        b.failed(now, now);
        // Opens that started before that failure was counted fail in the same window: no doubling.
        b.failed(now, now + Duration::from_millis(5));
        b.failed(now, now + Duration::from_millis(9));
        assert_eq!(b.failures, 1, "three concurrent failures double once");
        // An open started after it is a new failure.
        b.failed(
            now + Duration::from_millis(10),
            now + Duration::from_millis(11),
        );
        assert_eq!(b.failures, 2);
        let mut b = Backoff::default();
        b.failed(now, now);
        // Within the jittered window callers fail fast; after the window's end they may try.
        assert!(
            b.ready(now + BACKOFF_FIRST + Duration::from_millis(1))
                .is_ok()
        );
        b.until = Some(now + Duration::from_secs(1));
        assert_eq!(b.ready(now).err().map(|e| e.code()), Some("ZN-S320"));
        b.succeeded();
        assert!(b.ready(now).is_ok() && b.failures == 0);
    }

    #[test]
    fn counters_count_timeouts_by_sqlstate() {
        let c = Counters::default();
        let failed = |s: &str| -> Result<(), DbError> {
            Err(DbError::Query {
                sqlstate: Some(s.to_owned()),
                constraint: None,
                message: "x".into(),
            })
        };
        let _ = c.seen(Lane::Point, failed("57014"));
        let read = c.seen(Lane::Point, failed("55P03")).err();
        assert!(
            matches!(
                read,
                Some(DbError::ReadLocked {
                    lane: Lane::Point,
                    sqlstate: "55P03",
                    ..
                })
            ),
            "{read:?}"
        );
        let write = c.seen(Lane::Write, failed("55P03")).err();
        assert!(matches!(write, Some(DbError::Query { .. })), "{write:?}");
        let _ = c.seen(Lane::Point, failed("23505"));
        let _ = c.seen(Lane::Point, Ok(()));
        c.reopened();
        {
            let _one = c.flying();
            assert_eq!(c.in_flight(), 1);
        }
        let s = c.snapshot(2, c.in_flight(), 1);
        assert_eq!(
            (
                s.statement_timeouts,
                s.lock_timeouts,
                s.reopens,
                s.in_use,
                s.size
            ),
            (1, 2, 1, 0, 2)
        );
        assert_eq!(
            [Lane::Point, Lane::Range, Lane::Write].map(Lane::name),
            ["point", "range", "write"]
        );
        assert_eq!(Lane::Range.to_string(), "scanner");
    }

    // ── a delete walk's redo and refusal | rows attached during a walk (#741) ──

    #[test]
    fn counters_count_walk_redos_and_refusals_apart() {
        let c = Counters::default();
        assert_eq!(
            (
                c.snapshot(1, 0, 1).walk_redos,
                c.snapshot(1, 0, 1).walk_refusals
            ),
            (0, 0)
        );
        c.walk_redone();
        c.walk_redone();
        c.walk_refused();
        let s = c.snapshot(1, 0, 1);
        assert_eq!((s.walk_redos, s.walk_refusals), (2, 1));
        assert_eq!((s.lock_timeouts, s.waits), (0, 0));
    }

    // ── a transaction lost to a deadlock | #762 ──

    #[test]
    fn counters_count_a_lost_deadlock_apart_from_lock_timeouts() {
        let c = Counters::default();
        let failed = |s: &str| -> Result<(), DbError> {
            Err(DbError::Query {
                sqlstate: Some(s.to_owned()),
                constraint: None,
                message: "x".into(),
            })
        };
        let write = c.seen(Lane::Write, failed("40P01")).err();
        assert_eq!(write.as_ref().and_then(DbError::sqlstate), Some("40P01"));
        // A read's is mapped as a lock wait behind a schema change, and still counted a deadlock.
        let read = c.seen(Lane::Point, failed("40P01")).err();
        assert!(
            matches!(
                read,
                Some(DbError::ReadLocked {
                    lane: Lane::Point,
                    sqlstate: "40P01",
                    ..
                })
            ),
            "{read:?}"
        );
        // A serialization failure is no deadlock.
        let _ = c.seen(Lane::Write, failed("40001"));
        let s = c.snapshot(1, 0, 1);
        assert_eq!((s.deadlocks, s.lock_timeouts), (2, 0));
    }
}
