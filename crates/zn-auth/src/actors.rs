//! Password sets per signed-in user (CLAUDE.md rule 19: an expensive operation is rate limited per
//! actor, not only per tenant; docs/decisions.md 7.9 "Password sets per user").
//!
//! A set costs a breached-list lookup and a hash, so it is limited per actor as well as by the
//! tenant's hashing share, and no one user holds that share for the rest of the tenant. Each
//! `(tenant, actor)` has a token bucket of `burst` sets refilled evenly over `per`
//! (`password_sets_per_actor`, `ZN_AUTH_PASSWORD_SETS_PER_MINUTE`), taken before anything of the set
//! is checked, read or hashed, whatever the target (one's own or another user's) and the channel.
//! Beyond it the set answers `ZN-A504` (429, `Retry-After`), the code a sign-in past its limit
//! answers. A refusal takes no token. An operator's command has no actor and is not counted.
//!
//! The map is bounded (`password_set_actors`, `ZN_AUTH_PASSWORD_SET_ACTORS`, at least
//! [`crate::limiter::MIN_CAPACITY`]); a new actor in a full map evicts the least recently used
//! bucket, and a refused actor keeps theirs fresh.
//!
//! ponytail: per process only, like the sign-in limiter; tenant-affine routing (docs/decisions.md
//! section 12 "Load balancer") keeps a tenant's actors on one instance in the common case.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use zn_sql::query::TenantId;

use crate::limiter::{Bucket, Buckets, EXPIRE_PER_CHECK, MIN_CAPACITY, Rate};

/// The buckets of password sets, by tenant and actor.
pub(crate) struct Actors {
    rate: Rate,
    buckets: Mutex<Buckets<(TenantId, i64)>>,
    /// Sets refused since start (rule 20).
    refused: AtomicU64,
}

/// Password sets per signed-in user since start (rule 20; `Auth::password_set_stats`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PasswordSetStats {
    /// Sets refused past the actor's allowance (`ZN-A504`).
    pub refused: u64,
}

impl Actors {
    /// `rate` per actor, at most `capacity` actors held (at least [`MIN_CAPACITY`]).
    pub(crate) fn new(rate: Rate, capacity: usize) -> Self {
        Self {
            rate,
            buckets: Mutex::new(Buckets::new(capacity.max(MIN_CAPACITY))),
            refused: AtomicU64::new(0),
        }
    }

    /// Takes one set from `actor`'s bucket in `tenant` at `now`.
    ///
    /// # Errors
    /// The `Retry-After` delay when the bucket is empty; nothing is taken then.
    pub(crate) fn take(&self, tenant: TenantId, actor: i64, now: Instant) -> Result<(), Duration> {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        buckets.expire(now, self.rate.per, EXPIRE_PER_CHECK);
        let key = (tenant, actor);
        let level = self.rate.level(buckets.get(&key), now);
        if level < 1.0 {
            buckets.touch(&key);
            self.refused.fetch_add(1, Ordering::Relaxed);
            return Err(self.rate.wait(level));
        }
        buckets.put(
            &key,
            Bucket {
                tokens: level - 1.0,
                at: now,
            },
        );
        Ok(())
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.buckets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// The refusals since start.
    pub(crate) fn stats(&self) -> PasswordSetStats {
        PasswordSetStats {
            refused: self.refused.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T1: TenantId = TenantId(1);
    const T2: TenantId = TenantId(2);

    fn actors(burst: u32) -> Actors {
        Actors::new(
            Rate {
                burst,
                per: Duration::from_mins(1),
            },
            4,
        )
    }

    #[test]
    fn an_actor_gets_the_burst_then_waits_for_the_refill() {
        let a = actors(3);
        let now = Instant::now();
        for _ in 0..3 {
            assert_eq!(a.take(T1, 7, now), Ok(()));
        }
        // At the limit: the next set waits a third of a minute for its token.
        let wait = a.take(T1, 7, now);
        assert!(
            wait.is_err_and(|w| w > Duration::from_secs(19) && w <= Duration::from_secs(20)),
            "{wait:?}"
        );
        // A refusal took nothing: one token is back after its share of the period.
        assert_eq!(a.take(T1, 7, now + Duration::from_secs(20)), Ok(()));
        assert!(a.take(T1, 7, now + Duration::from_secs(20)).is_err());
        // A full period refills the whole burst.
        let later = now + Duration::from_mins(2);
        for _ in 0..3 {
            assert_eq!(a.take(T1, 7, later), Ok(()));
        }
        // Each refusal counted, the sets taken not.
        assert_eq!(a.stats(), PasswordSetStats { refused: 2 });
    }

    #[test]
    fn actors_and_tenants_have_buckets_of_their_own() {
        let a = actors(1);
        let now = Instant::now();
        assert_eq!(a.take(T1, 7, now), Ok(()));
        assert!(a.take(T1, 7, now).is_err());
        assert_eq!(a.take(T1, 8, now), Ok(()), "another actor");
        assert_eq!(a.take(T2, 7, now), Ok(()), "the same id in another tenant");
    }

    #[test]
    fn the_map_is_bounded_and_a_refused_actor_keeps_its_bucket() {
        let a = actors(1);
        let now = Instant::now();
        assert_eq!(a.take(T1, 1, now), Ok(()));
        for actor in 2..=4 {
            assert_eq!(a.take(T1, actor, now), Ok(()));
        }
        // Actor 1 refused: its bucket is the freshest, so the next new actor evicts actor 2.
        assert!(a.take(T1, 1, now).is_err());
        assert_eq!(a.take(T1, 5, now), Ok(()));
        assert_eq!(a.len(), 4);
        assert!(a.take(T1, 1, now).is_err(), "actor 1 kept its empty bucket");
        assert_eq!(
            a.take(T1, 2, now),
            Ok(()),
            "actor 2 was evicted: full again"
        );
        // Buckets refilled for a whole period go first, a few per take.
        let later = now + Duration::from_mins(2);
        assert_eq!(a.take(T2, 9, later), Ok(()));
        assert!(a.len() <= 4);
    }
}
