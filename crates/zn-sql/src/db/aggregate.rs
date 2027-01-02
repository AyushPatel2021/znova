//! The aggregate share: how many aggregate reads one request pool runs at once, and how many of them
//! one tenant holds (CLAUDE.md rule 18, "a fair share per tenant"; `docs/decisions.md` section 8
//! "Aggregate share", #606).
//!
//! An aggregate read must read every row its filter matches before it answers (a group, an exact
//! count: [`crate::query::Whole`]). Without a share of its
//! own one tenant's aggregates could hold every scanner the tenant may lease for the whole range
//! statement bound, leaving every other tenant's lists one scanner. So a whole statement takes one
//! slot of a [`zn_fair::Fair`] keyed by tenant first (then answer memory, then the scanner), and
//! gives it back when its rows are read or the read is dropped. Pages take only the scanner, so the
//! two never wait for each other in a cycle, and the other half of the lane always serves lists.
//!
//! A slot waits at most [`AggregateShare::wait`], first come, first served among one tenant's reads,
//! and a tenant at its share never holds up another; then `ZN-S337`, with nothing sent. The refusal
//! says which bound refused for the log and the metrics only: the answer is one for both, so a
//! caller never learns another tenant's load.

use std::time::{Duration, Instant};

use zn_fair::{Busy, Fair, FairStats, Share};
use zn_obs::Admission;

use crate::error::DbError;
use crate::query::TenantId;

/// How long an aggregate read waits for a slot by default (the server's `ZN_AGGREGATE_WAIT_MS`).
pub const AGGREGATE_WAIT: Duration = Duration::from_secs(1);
/// The longest [`AggregateShare::wait`]: 5 s, so a wait and the range statement bound stay inside
/// the request deadline with room (the server also checks the sum against it).
pub const MAX_AGGREGATE_WAIT: Duration = Duration::from_secs(5);

/// What the aggregate share holds now and how often it said no (rule 20): the slots in use, the
/// reads waiting, the tenants holding or waiting for one, and the refusals per bound since start.
pub type AggregateStats = FairStats;

/// The aggregate share of a request pool ([`super::DbConfig::aggregates`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AggregateShare {
    /// Aggregate reads at once (the server's `ZN_AGGREGATE_IN_FLIGHT`): 1 to the size of the lane
    /// range reads run on (the scanners, or the readers without scanners).
    pub in_flight: u32,
    /// Aggregate reads of one tenant at once (`ZN_AGGREGATE_PER_TENANT`): 1 to `in_flight`.
    pub per_tenant: u32,
    /// How long a read waits for a slot (`ZN_AGGREGATE_WAIT_MS`): up to [`MAX_AGGREGATE_WAIT`];
    /// zero refuses at once.
    pub wait: Duration,
}

impl AggregateShare {
    /// The defaults for a range lane of `lane` connections: half of it, at least one, so lists
    /// always keep the other half; a tenant half of that, at least one; [`AGGREGATE_WAIT`].
    #[must_use]
    pub fn for_lane(lane: usize) -> Self {
        let in_flight = u32::try_from(lane / 2).unwrap_or(u32::MAX).max(1);
        Self {
            in_flight,
            per_tenant: (in_flight / 2).max(1),
            wait: AGGREGATE_WAIT,
        }
    }

    /// `ZN-S326` when the share does not fit a range lane of `lane` connections: `in_flight` of 0
    /// or above the lane, `per_tenant` of 0 or above `in_flight`, or a wait above
    /// [`MAX_AGGREGATE_WAIT`].
    ///
    /// # Errors
    /// `ZN-S326`, the first contradiction found.
    pub fn check(&self, lane: usize) -> Result<(), DbError> {
        let size = u32::try_from(lane).unwrap_or(u32::MAX);
        if self.in_flight == 0 || self.in_flight > size {
            return Err(DbError::Limits(format!(
                "aggregate in_flight of {}: 1 to the {size} connections range reads run on",
                self.in_flight
            )));
        }
        if self.per_tenant == 0 || self.per_tenant > self.in_flight {
            return Err(DbError::Limits(format!(
                "aggregate per_tenant of {}: 1 to in_flight ({})",
                self.per_tenant, self.in_flight
            )));
        }
        if self.wait > MAX_AGGREGATE_WAIT {
            return Err(DbError::Limits(format!(
                "aggregate wait of {} ms: at most {} ms",
                self.wait.as_millis(),
                MAX_AGGREGATE_WAIT.as_millis()
            )));
        }
        Ok(())
    }
}

/// Whether and how a pool shares its aggregate reads ([`super::DbConfig::aggregates`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateSetting {
    /// Every aggregate read is let through (the job and install pools: jobs keep their own lane).
    Off,
    /// [`AggregateShare::for_lane`] of the pool's range lane, whatever size it is given (the request
    /// pool's default).
    Lane,
    /// This share, checked against the range lane (the server's `ZN_AGGREGATE_*`).
    Share(AggregateShare),
}

/// The aggregate share of one pool, built from its [`AggregateShare`].
#[derive(Clone)]
pub(crate) struct Aggregates {
    fair: Fair<TenantId>,
    wait: Duration,
}

impl Aggregates {
    /// # Errors
    /// `ZN-S326` as [`AggregateShare::check`] (a pool checks it at connect first).
    pub(crate) fn new(share: AggregateShare) -> Result<Self, DbError> {
        let fair = Fair::new(share.in_flight, share.per_tenant)
            .map_err(|e| DbError::Limits(format!("aggregate share: {e}")))?;
        Ok(Self {
            fair,
            wait: share.wait,
        })
    }

    /// A slot for one aggregate read of `tenant`, waiting at most the share's wait; the answer is
    /// counted for the unit of work ([`zn_obs::aggregate`]).
    ///
    /// # Errors
    /// `ZN-S337` when no slot came within the wait; nothing was sent.
    pub(crate) async fn admit(&self, tenant: TenantId) -> Result<AggregateSlot, DbError> {
        let started = Instant::now();
        let got = self.fair.acquire(&tenant, 1, self.wait).await;
        let waited = started.elapsed();
        match got {
            Ok(share) => {
                zn_obs::aggregate(waited, Admission::Admitted);
                Ok(AggregateSlot { _share: share })
            }
            Err(busy) => {
                zn_obs::aggregate(
                    waited,
                    match busy {
                        Busy::Key => Admission::RefusedTenant,
                        Busy::Total => Admission::RefusedTotal,
                    },
                );
                Err(DbError::AggregateBusy {
                    tenant_share: busy == Busy::Key,
                    waited_ms: u64::try_from(self.wait.as_millis()).unwrap_or(u64::MAX),
                })
            }
        }
    }

    pub(crate) fn stats(&self) -> AggregateStats {
        self.fair.stats()
    }
}

/// One aggregate read's slot; dropping it gives it back.
#[derive(Debug)]
pub(crate) struct AggregateSlot {
    _share: Share<TenantId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: TenantId = TenantId(1);
    const B: TenantId = TenantId(2);

    fn share(in_flight: u32, per_tenant: u32, wait: Duration) -> Aggregates {
        Aggregates::new(AggregateShare {
            in_flight,
            per_tenant,
            wait,
        })
        .unwrap_or_else(|e| panic!("{e}"))
    }

    fn admitted(a: &Aggregates, t: TenantId) -> AggregateSlot {
        let share = a.fair.try_acquire(&t, 1).unwrap_or_else(|e| panic!("{e}"));
        AggregateSlot { _share: share }
    }

    #[test]
    fn the_defaults_are_half_the_lane_and_half_of_that() {
        let at = |lane| {
            let s = AggregateShare::for_lane(lane);
            (s.in_flight, s.per_tenant, s.wait)
        };
        assert_eq!(
            at(4),
            (2, 1, AGGREGATE_WAIT),
            "the request pool's 4 scanners"
        );
        assert_eq!(at(0), (1, 1, AGGREGATE_WAIT));
        assert_eq!(at(1), (1, 1, AGGREGATE_WAIT));
        assert_eq!(at(2), (1, 1, AGGREGATE_WAIT));
        assert_eq!(at(9), (4, 2, AGGREGATE_WAIT));
        assert_eq!(at(256), (128, 64, AGGREGATE_WAIT));
        for lane in 1..=256 {
            assert_eq!(AggregateShare::for_lane(lane).check(lane), Ok(()), "{lane}");
        }
    }

    #[test]
    fn a_share_is_checked_against_its_lane() {
        let s = |in_flight, per_tenant, ms| AggregateShare {
            in_flight,
            per_tenant,
            wait: Duration::from_millis(ms),
        };
        let says = |share: AggregateShare, lane: usize| match share.check(lane) {
            Ok(()) => String::new(),
            Err(e) => {
                assert_eq!(e.code(), "ZN-S326");
                e.to_string()
            }
        };
        // At each edge, then one past it.
        assert_eq!(says(s(4, 4, 5_000), 4), "");
        assert_eq!(says(s(1, 1, 0), 1), "");
        assert!(says(s(5, 1, 0), 4).contains("in_flight of 5: 1 to the 4"));
        assert!(says(s(0, 1, 0), 4).contains("in_flight of 0"));
        assert!(says(s(2, 3, 0), 4).contains("per_tenant of 3: 1 to in_flight (2)"));
        assert!(says(s(2, 0, 0), 4).contains("per_tenant of 0"));
        assert!(says(s(2, 1, 5_001), 4).contains("wait of 5001 ms: at most 5000 ms"));
        assert_eq!(
            Aggregates::new(s(0, 0, 0)).err().map(|e| e.code()),
            Some("ZN-S326")
        );
    }

    #[tokio::test]
    async fn a_tenant_at_its_share_never_holds_up_another() {
        let a = share(2, 1, Duration::from_secs(60));
        let held = admitted(&a, A);
        // A's next read waits behind its own share; B's is let through at once.
        let waiting = {
            let a = a.clone();
            tokio::spawn(async move { a.admit(A).await.map(drop) })
        };
        while a.stats().waiters == 0 {
            tokio::task::yield_now().await;
        }
        let b = a.fair.try_acquire(&B, 1);
        assert!(b.is_ok(), "B is never held up by A's waiters");
        let s = a.stats();
        assert_eq!((s.in_use, s.waiters, s.keys), (2, 1, 2));
        drop(b);
        // A's waiter is still queued behind A's own slot, not B's.
        assert_eq!(a.stats().waiters, 1);
        drop(held);
        let got = waiting.await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(got, Ok(()));
        let s = a.stats();
        assert_eq!((s.in_use, s.waiters, s.keys), (0, 0, 0));
    }

    #[tokio::test]
    async fn a_read_is_refused_after_its_wait_with_the_bound_that_held_it() {
        let a = share(2, 1, Duration::ZERO);
        let first = a.admit(A).await.unwrap_or_else(|e| panic!("{e}"));
        let tenant = a.admit(A).await.err();
        assert!(matches!(
            tenant,
            Some(DbError::AggregateBusy {
                tenant_share: true,
                waited_ms: 0
            })
        ));
        assert_eq!(tenant.as_ref().map(DbError::code), Some("ZN-S337"));
        let second = a.admit(B).await.unwrap_or_else(|e| panic!("{e}"));
        let total = a.admit(TenantId(3)).await.err();
        assert!(matches!(
            total,
            Some(DbError::AggregateBusy {
                tenant_share: false,
                ..
            })
        ));
        let s = a.stats();
        assert_eq!((s.in_use, s.busy_key, s.busy_total), (2, 1, 1));
        drop((first, second));
        let s = a.stats();
        assert_eq!((s.in_use, s.waiters, s.keys), (0, 0, 0));
    }

    #[tokio::test]
    async fn a_dropped_waiter_and_holder_give_everything_back() {
        let a = share(1, 1, Duration::from_secs(60));
        let held = a.admit(A).await.unwrap_or_else(|e| panic!("{e}"));
        let waiting = {
            let a = a.clone();
            tokio::spawn(async move { a.admit(B).await.map(drop) })
        };
        while a.stats().waiters == 0 {
            tokio::task::yield_now().await;
        }
        waiting.abort();
        let _ = waiting.await;
        assert_eq!(a.stats().waiters, 0, "the dropped waiter left the queue");
        drop(held);
        let s = a.stats();
        assert_eq!((s.in_use, s.waiters, s.keys), (0, 0, 0));
        // The next read is let through at once, without waiting.
        assert!(a.fair.try_acquire(&B, 1).is_ok());
    }

    #[tokio::test]
    async fn each_answer_is_counted_for_the_unit_of_work() {
        let a = share(1, 1, Duration::ZERO);
        let (kept, done) = zn_obs::scope(zn_obs::Begin::new(zn_obs::Channel::Http), async {
            let kept = a.admit(A).await;
            let _ = a.admit(A).await;
            let _ = a.admit(B).await;
            kept
        })
        .await;
        assert!(kept.is_ok());
        let n = done.aggregates;
        assert_eq!((n.admitted, n.refused_tenant, n.refused_total), (1, 1, 1));
    }

    #[test]
    fn each_statement_shape_has_its_class() {
        use crate::ident::Ident;
        use crate::query::{
            Agg, Aggregate, Col, Cond, Names, Nested, Read, RefJoin, Select, TableRef, Whole,
        };
        let id = |s: &str| Ident::new(s).unwrap_or_else(|e| panic!("{e}"));
        let col = |a: &str, c: &str| Col {
            alias: id(a),
            column: id(c),
        };
        let table = |t: &str, a: &str| TableRef {
            table: id(t),
            alias: id(a),
        };
        let aggregate = |group_by: Vec<Col>, limit| Aggregate {
            tenant: A,
            from: table("orders", "t0"),
            group_by,
            measures: vec![(Agg::Count, None)],
            filter: Cond::True,
            limit,
            masks: Vec::new(),
        };
        // A group (every page of it) and an exact count read every row the filter matches.
        assert!(aggregate(vec![col("t0", "state")], Some(50)).whole());
        assert!(aggregate(vec![], None).whole());
        let page = Read {
            root: Select {
                tenant: A,
                from: table("orders", "t0"),
                columns: vec![col("t0", "id")],
                filter: Cond::True,
                order: vec![],
                limit: Some(50),
                offset: None,
            },
            refs: vec![],
            files: vec![],
            nested: vec![],
            count: None,
            names: Names::default(),
            keyset: None,
            arms: vec![],
            masks: Vec::new(),
        };
        assert!(!page.whole(), "a page");
        // A capped count, a nested list (an aggregate inside a lateral, over a limited page) and a
        // reference join keep it a page; so does a page with no limit on an unindexed order.
        let capped = Read {
            count: Some(10_000),
            ..page.clone()
        };
        assert!(!capped.whole(), "a capped count");
        let nested = Read {
            nested: vec![Nested {
                from: table("lines", "n1"),
                columns: vec![col("n1", "id")],
                join: (col("n1", "order"), col("t0", "id")),
                filter: Cond::True,
                refs: vec![],
                files: vec![],
                order: vec![],
                cap: 20,
                masks: Vec::new(),
            }],
            refs: vec![RefJoin {
                column: col("t0", "customer"),
                from: table("contacts", "r1"),
                filter: Cond::True,
                display: None,
                inner: false,
            }],
            ..capped.clone()
        };
        assert!(!nested.whole(), "a nested list and a reference");
        let unlimited = Read {
            root: Select {
                limit: None,
                ..page.root.clone()
            },
            ..page
        };
        assert!(!unlimited.whole(), "a page is never an aggregate");
    }
}
