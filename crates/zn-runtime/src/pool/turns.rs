//! Turns between tenants on one engine thread, by the run time each has used (RT-2; docs/decisions.md
//! 2.1 "Turns by run time").
//!
//! Each tenant waiting on the thread has its own queue, first in first out. The thread runs one call
//! at a time and gives the next turn to the waiting tenant whose turn starts earliest on a clock of run
//! time (start-time fair queueing): a turn that started at `s` and ran for `d` ends at `s + d`, and the
//! tenant's next turn starts there. A tenant that starts waiting starts at the clock's present, the
//! start of the turn taken last, or where its last turn ended if that is later (its debt). So a tenant
//! with one call waits behind at most the turn running and turns of tenants as far behind as it, never
//! behind another tenant's whole backlog, and tenants that keep the thread busy share its time in
//! equal parts whatever the length of their calls.
//!
//! What it keeps is bounded by the calls queued (one queue and one entry in the order per waiting
//! tenant, both kept for reuse) and by the debts: the tenants whose last turn ended ahead of the
//! present, dropped by [`Turns::prune`] once the present passes them, and never more than the thread's
//! queue places (the operator's `queue`). The present moves only when a turn starts ahead of it, so
//! tenants that each come once leave debts it never passes; at the cap the half nearest the present
//! goes in one pass, which gains each of those tenants at most one turn's run time. A thread idle for a whole tick forgives
//! every debt ([`Turns::forgive`]): time nobody else wanted is no one's debt. Nothing here allocates per
//! call once the thread has seen its tenants: the queues, the order and the debts keep their room.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::time::Duration;

/// Spare queues kept for reuse, so a tenant that starts waiting again takes one instead of
/// allocating; more than this go back to the allocator.
const SPARE_QUEUES: usize = 16;

/// The calls waiting on one engine thread, per tenant, and whose turn is next.
pub(super) struct Turns<J> {
    /// The waiting calls of each tenant with any, oldest first.
    queues: ByTenant<VecDeque<J>>,
    /// The waiting tenants not running now, earliest start first: (start, arrival, tenant). A tenant
    /// is here exactly once while it has calls queued and is not the one running.
    order: BinaryHeap<Reverse<(u64, u64, i64)>>,
    /// Where each tenant's next turn starts, for tenants not waiting whose last turn ended ahead of
    /// the present.
    debts: ByTenant<u64>,
    /// The clock's present: the start of the turn taken last, in nanoseconds of run time.
    now: u64,
    /// The tenant whose turn runs now, and where that turn started.
    running: Option<(i64, u64)>,
    /// Arrivals so far, to break ties between equal starts in arrival order.
    arrivals: u64,
    /// Calls queued, every tenant together.
    len: usize,
    spare: Vec<VecDeque<J>>,
    /// The most debts kept (at least one).
    max_debts: usize,
}

impl<J> Turns<J> {
    /// Turns keeping at most `max_debts` debts (the thread's queue places; at least one).
    pub(super) fn new(max_debts: usize) -> Self {
        Self {
            queues: ByTenant::default(),
            order: BinaryHeap::new(),
            debts: ByTenant::default(),
            now: 0,
            running: None,
            arrivals: 0,
            len: 0,
            spare: Vec::new(),
            max_debts: max_debts.max(1),
        }
    }

    /// Queues a call of `tenant` behind its others.
    pub(super) fn push(&mut self, tenant: i64, job: J) {
        self.len += 1;
        if let Some(queue) = self.queues.get_mut(&tenant) {
            queue.push_back(job);
            return;
        }
        let mut queue = self.spare.pop().unwrap_or_default();
        queue.push_back(job);
        self.queues.insert(tenant, queue);
        // The running tenant takes its next place when its turn ends ([`Turns::done`]).
        if self.running.is_none_or(|(t, _)| t != tenant) {
            let start = self
                .debts
                .remove(&tenant)
                .map_or(self.now, |d| d.max(self.now));
            self.enter(tenant, start);
        }
    }

    /// The next call to run, and its tenant: the oldest call of the tenant whose turn starts
    /// earliest. Its turn runs until [`Turns::done`]; `None` while one runs or none waits.
    pub(super) fn take(&mut self) -> Option<(i64, J)> {
        if self.running.is_some() {
            return None;
        }
        let Reverse((start, _, tenant)) = self.order.pop()?;
        // A tenant in the order always has a call queued; were that ever broken, the entry would be
        // dropped and `len` would keep the thread waking for nothing, so tests stop there.
        let job = self.queues.get_mut(&tenant).and_then(VecDeque::pop_front);
        debug_assert!(job.is_some(), "a tenant in the order has no call queued");
        let job = job?;
        let queue = self.queues.get_mut(&tenant)?;
        if queue.is_empty()
            && let Some(queue) = self.queues.remove(&tenant)
            && self.spare.len() < SPARE_QUEUES
        {
            self.spare.push(queue);
        }
        self.len -= 1;
        self.now = self.now.max(start);
        self.running = Some((tenant, start));
        Some((tenant, job))
    }

    /// Ends the running turn after `ran`: its tenant's next turn starts where this one ended, now
    /// if it still has calls queued, else as a debt kept while ahead of the present.
    pub(super) fn done(&mut self, ran: Duration) {
        let Some((tenant, start)) = self.running.take() else {
            return;
        };
        // At least one nanosecond, so a tenant of instant calls still moves behind the others.
        let nanos = u64::try_from(ran.as_nanos()).unwrap_or(u64::MAX).max(1);
        let end = start.saturating_add(nanos);
        if self.queues.contains_key(&tenant) {
            self.enter(tenant, end);
        } else if end > self.now {
            if self.debts.len() >= self.max_debts && !self.debts.contains_key(&tenant) {
                self.halve_debts();
            }
            self.debts.insert(tenant, end);
        }
    }

    /// Drops the debts the present has passed: a tenant starting then starts at the present anyway.
    pub(super) fn prune(&mut self) {
        let now = self.now;
        self.debts.retain(|_, end| *end > now);
    }

    /// Forgives every debt: called when the thread was idle a whole tick, so the time a tenant used
    /// then was time nobody else waited for.
    pub(super) fn forgive(&mut self) {
        if self.running.is_none() && self.len == 0 {
            self.debts.clear();
        }
    }

    /// Calls queued, every tenant together.
    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// Debts kept now.
    #[cfg(test)]
    pub(super) fn debts(&self) -> usize {
        self.debts.len()
    }

    /// Takes every queued call out and forgets the turns: for a thread that ends with calls queued.
    pub(super) fn drain(&mut self) -> Vec<J> {
        self.order.clear();
        self.debts.clear();
        self.running = None;
        self.len = 0;
        self.queues.drain().flat_map(|(_, q)| q).collect()
    }

    /// At the cap: keeps the half of the debts furthest ahead of the present, in one pass, so the
    /// next half of the cap's inserts cost nothing (amortized, against a scan per call). The ones
    /// dropped are the nearest: each tenant gains at most one turn's run time.
    fn halve_debts(&mut self) {
        let mut ends: Vec<u64> = self.debts.values().copied().collect();
        let half = ends.len() / 2;
        let (_, &mut keep_above, _) = ends.select_nth_unstable(half);
        let now = self.now;
        self.debts.retain(|_, end| *end > keep_above && *end > now);
    }

    fn enter(&mut self, tenant: i64, start: u64) {
        self.arrivals += 1;
        self.order.push(Reverse((start, self.arrivals, tenant)));
    }
}

/// A map keyed by tenant id, hashed by [`Mix`].
type ByTenant<V> = HashMap<i64, V, BuildHasherDefault<Mix>>;

/// A multiply hash for tenant ids. They are assigned by the server, never chosen by a caller, so
/// `SipHash`'s resistance to chosen keys buys nothing here, and it cost most of a turn's bookkeeping
/// (measured: about 3 % of a cached pool call); collisions would only slow this thread's own maps,
/// which hold at most its queued calls and recent debts.
#[derive(Default)]
struct Mix(u64);

impl Mix {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.add(u64::from(*byte));
        }
    }

    fn write_i64(&mut self, n: i64) {
        self.add(n.cast_unsigned());
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{SPARE_QUEUES, Turns};

    fn ns(n: u64) -> Duration {
        Duration::from_nanos(n)
    }

    /// Runs `turns` until empty, each call lasting what it holds: the tenants in run order.
    fn run_all(turns: &mut Turns<u64>) -> Vec<i64> {
        let mut order = Vec::new();
        while let Some((tenant, cost)) = turns.take() {
            order.push(tenant);
            turns.done(ns(cost));
        }
        order
    }

    #[test]
    fn a_lone_call_goes_before_a_backlog() {
        let mut turns = Turns::new(1024);
        turns.push(1, 10);
        assert_eq!(turns.take(), Some((1, 10)));
        // Tenant 1 queues 100 more while its first call runs; tenant 2 queues one.
        for _ in 0..100 {
            turns.push(1, 10);
        }
        turns.push(2, 10);
        assert_eq!(turns.take(), None, "one turn at a time");
        turns.done(ns(10));
        let order = run_all(&mut turns);
        assert_eq!(order.first(), Some(&2), "{order:?}");
        assert_eq!(order.len(), 101);
        assert_eq!(turns.len(), 0);
    }

    #[test]
    fn busy_tenants_share_run_time_not_turns() {
        // Tenant 1's calls last 10, tenant 2's last 1, 50 each queued: while both wait, each gets
        // the same run time within one call of tenant 1.
        let mut turns = Turns::new(1024);
        for _ in 0..50 {
            turns.push(1, 10);
            turns.push(2, 1);
        }
        let (mut used1, mut used2) = (0u64, 0u64);
        while let Some((tenant, cost)) = turns.take() {
            turns.done(ns(cost));
            if tenant == 1 {
                used1 += cost;
            } else {
                used2 += cost;
            }
            if used2 == 50 {
                break;
            }
            assert!(used1.abs_diff(used2) <= 10, "{used1} vs {used2}");
        }
        // Tenant 2 used its 50 while tenant 1 used about the same, not its 500.
        assert!(used1 <= 60, "{used1}");
    }

    #[test]
    fn a_tenants_calls_run_oldest_first() {
        let mut turns = Turns::new(1024);
        for cost in 1..=5 {
            turns.push(7, cost);
        }
        let mut costs = Vec::new();
        while let Some((_, cost)) = turns.take() {
            costs.push(cost);
            turns.done(ns(cost));
        }
        assert_eq!(costs, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn equal_starts_go_in_arrival_order() {
        let mut turns = Turns::new(1024);
        turns.push(3, 1);
        turns.push(1, 1);
        turns.push(2, 1);
        assert_eq!(run_all(&mut turns), [3, 1, 2]);
    }

    #[test]
    fn a_debt_is_kept_until_the_present_passes_it_or_the_thread_idles() {
        let mut turns = Turns::new(1024);
        // Tenant 1 runs 100 alone and stops waiting: its next turn starts at 100.
        turns.push(1, 100);
        assert_eq!(run_all(&mut turns), [1]);
        // Tenant 2 starts at the present (0) and runs ten calls of 10 before tenant 1 again.
        turns.push(1, 1);
        for _ in 0..12 {
            turns.push(2, 10);
        }
        let order = run_all(&mut turns);
        let first1 = order.iter().position(|t| *t == 1);
        assert_eq!(first1, Some(10), "{order:?}");
        // A whole idle tick forgives: tenant 1 runs 100 again, then starts level with tenant 2.
        turns.push(1, 100);
        assert_eq!(run_all(&mut turns), [1]);
        turns.forgive();
        assert!(turns.debts.is_empty());
        turns.push(2, 10);
        turns.push(1, 10);
        assert_eq!(run_all(&mut turns), [2, 1]);
    }

    #[test]
    fn forgiving_waits_for_an_empty_thread() {
        let mut turns = Turns::new(1024);
        turns.push(1, 100);
        assert_eq!(run_all(&mut turns), [1]);
        turns.push(2, 1);
        turns.forgive();
        assert_eq!(turns.debts.len(), 1, "a call waits: nothing is forgiven");
    }

    #[test]
    fn debts_the_present_passed_are_pruned() {
        let mut turns = Turns::new(1024);
        for tenant in 1..=100 {
            turns.push(tenant, 1);
        }
        run_all(&mut turns);
        // All started at the present (0) and ended at 1: every debt is still ahead of it.
        turns.prune();
        assert_eq!(turns.debts.len(), 100);
        // Tenant 1 comes back at its debt (1) and runs: the present passes the others' debts.
        turns.push(1, 1);
        assert_eq!(run_all(&mut turns), [1]);
        turns.prune();
        assert_eq!(turns.debts.keys().copied().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn a_call_of_the_running_tenant_waits_for_its_turn_to_end() {
        let mut turns = Turns::new(1024);
        turns.push(1, 5);
        assert_eq!(turns.take(), Some((1, 5)));
        turns.push(1, 6);
        assert_eq!(turns.order.len(), 0, "not entered while running");
        turns.done(ns(5));
        assert_eq!(turns.order.len(), 1);
        assert_eq!(turns.take(), Some((1, 6)));
    }

    #[test]
    fn queues_are_reused_up_to_the_spare_limit() {
        let mut turns = Turns::new(1024);
        for tenant in 0..40 {
            turns.push(tenant, 1);
        }
        run_all(&mut turns);
        assert_eq!(turns.spare.len(), SPARE_QUEUES);
        assert!(turns.queues.is_empty());
        let room = turns.spare.last().map(std::collections::VecDeque::capacity);
        turns.push(99, 1);
        assert_eq!(
            turns.spare.len(),
            SPARE_QUEUES - 1,
            "one taken, none allocated"
        );
        assert_eq!(
            turns
                .queues
                .get(&99)
                .map(std::collections::VecDeque::capacity),
            room
        );
    }

    #[test]
    fn a_turn_of_no_measurable_time_still_moves_its_tenant_back() {
        let mut turns = Turns::new(1024);
        turns.push(1, 0);
        turns.push(1, 0);
        turns.push(2, 0);
        assert_eq!(run_all(&mut turns), [1, 2, 1]);
    }

    #[test]
    fn debts_stay_within_their_cap_dropping_the_nearest() {
        // 100 tenants come once each: all start at the present, which never moves, so every one
        // would leave a debt; with a cap of 8 the half nearest the present goes at the cap.
        let mut turns = Turns::new(8);
        for tenant in 1..=100 {
            turns.push(tenant, u64::try_from(tenant).unwrap_or(0));
            assert_eq!(run_all(&mut turns), [tenant]);
            assert!(turns.debts.len() <= 8, "{}", turns.debts.len());
        }
        // Each cut keeps the half furthest ahead: the last tenants, the furthest ahead.
        assert!(turns.debts.contains_key(&100));
        assert!(turns.debts.keys().all(|t| *t > 90), "{:?}", turns.debts);
    }
}
