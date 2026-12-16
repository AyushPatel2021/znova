//! Marks on token digests that carry no principal (SEC-2, docs/decisions.md 7.1 "Unknown tokens"):
//! a token the database just did not know (refused from memory), and one it just found live (its
//! lookups skip the per-network allowance). Both kinds live per tenant shard, have one fixed size
//! ([`MARK_BYTES`]) and one TTL per kind, so the oldest mark also expires first.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::time::Micros;

/// A token's SHA-256 as the key of a mark.
pub(crate) type Sha = [u8; 32];

/// What a mark costs: its key in the map and in the order of insertion, the mark itself, and the
/// slots of both.
pub(crate) const MARK_BYTES: usize =
    size_of::<(Sha, Mark)>() + size_of::<(u64, Sha)>() + 2 * size_of::<usize>() + 16;

/// The key of the hex digest `token_sha256`; `None` for anything that is not 64 hex digits (never
/// a digest this crate made).
pub(crate) fn sha_key(token_sha256: &str) -> Option<Sha> {
    let digits = token_sha256.as_bytes();
    if digits.len() != 64 {
        return None;
    }
    let nibble = |b: u8| {
        char::from(b)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let (pairs, _) = digits.as_chunks::<2>();
    let mut out = [0; 32];
    for (byte, &[high, low]) in out.iter_mut().zip(pairs) {
        *byte = (nibble(high)? << 4) | nibble(low)?;
    }
    Some(out)
}

/// A mark served from `since` until `until`: the read that made it says nothing about earlier
/// instants (a session past its expiry was live before it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mark {
    since: Micros,
    until: Micros,
    /// The session's user (live marks), so a user forget drops them; 0 for unknown tokens.
    user: i64,
    /// Its key in [`Marks::order`].
    tick: u64,
}

impl Mark {
    pub(crate) fn serves(self, now: Micros) -> bool {
        self.since <= now && now < self.until
    }

    pub(crate) fn expired(self, now: Micros) -> bool {
        now >= self.until
    }
}

/// The marks of one kind in one tenant's shard. Its `Debug` shows the count only, never a digest
/// (rule 19).
#[derive(Default)]
pub(crate) struct Marks {
    map: HashMap<Sha, Mark>,
    /// The same keys by the tick they were stored at: the first is the oldest.
    order: BTreeMap<u64, Sha>,
}

impl Marks {
    pub(crate) fn get(&self, key: &Sha) -> Option<Mark> {
        self.map.get(key).copied()
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Drops the mark of `key`; answers how many went (0 or 1).
    pub(crate) fn take(&mut self, key: &Sha) -> usize {
        match self.map.remove(key) {
            Some(gone) => {
                self.order.remove(&gone.tick);
                1
            }
            None => 0,
        }
    }

    /// Drops the oldest mark; answers how many went (0 or 1).
    pub(crate) fn evict(&mut self) -> usize {
        match self.order.pop_first() {
            Some((_, key)) => usize::from(self.map.remove(&key).is_some()),
            None => 0,
        }
    }

    /// Drops the marks expired at `now`, oldest first, stopping at the first that is not.
    pub(crate) fn expire(&mut self, now: Micros) -> usize {
        let mut gone = 0;
        while let Some((_, key)) = self.order.first_key_value() {
            if self.map.get(key).is_some_and(|m| !m.expired(now)) {
                break;
            }
            gone += self.evict();
        }
        gone
    }

    /// Stores a mark of `key` served from `since` until `until`, at `tick` (unique in the shard);
    /// `key` must not be held.
    pub(crate) fn insert(&mut self, key: Sha, since: Micros, until: Micros, user: i64, tick: u64) {
        self.map.insert(
            key,
            Mark {
                since,
                until,
                user,
                tick,
            },
        );
        self.order.insert(tick, key);
    }

    /// Drops every mark of `user`; answers how many went.
    pub(crate) fn drop_user(&mut self, user: i64) -> usize {
        let before = self.map.len();
        let order = &mut self.order;
        self.map.retain(|_, m| {
            let kept = m.user != user;
            if !kept {
                order.remove(&m.tick);
            }
            kept
        });
        before - self.map.len()
    }
}

impl std::fmt::Debug for Marks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Marks")
            .field("len", &self.map.len())
            .finish_non_exhaustive()
    }
}

/// The bounds of one kind of mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MarkBounds {
    /// How long a mark is served after the read that made it; zero stores none.
    pub ttl: Micros,
    /// Most marks of this kind in all.
    pub capacity: usize,
    /// Most marks of this kind of one tenant.
    pub tenant_capacity: usize,
}

impl MarkBounds {
    /// Stores nothing.
    #[cfg(test)]
    pub(crate) const OFF: Self = Self {
        ttl: 0,
        capacity: 0,
        tenant_capacity: 0,
    };

    pub(crate) fn off(self) -> bool {
        self.ttl <= 0 || self.capacity == 0 || self.tenant_capacity == 0
    }
}

/// What the marks of one kind hold and did (rule 20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MarkStats {
    /// Marks held now.
    pub entries: usize,
    /// Their bytes (`UNKNOWN_ENTRY_BYTES` each).
    pub bytes: usize,
    /// Lookups that found a mark serving: refused from memory (unknown), or let past the
    /// allowance (live).
    pub hits: u64,
    /// Marks stored.
    pub stored: u64,
    /// Marks not stored because their tenant forgot something (or, for unknown tokens, issued a
    /// token) after the read began.
    pub discarded: u64,
    /// Marks not stored for want of room.
    pub refused: u64,
    /// Marks evicted to make room for another of the same tenant.
    pub evicted: u64,
}

/// The marks of one kind held in all shards, who holds them, and what they did.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    held: AtomicUsize,
    holders: Mutex<Holders>,
    pub(crate) hits: AtomicU64,
    pub(crate) stored: AtomicU64,
    pub(crate) discarded: AtomicU64,
    pub(crate) refused: AtomicU64,
    pub(crate) evicted: AtomicU64,
}

impl Tally {
    pub(crate) fn held(&self) -> usize {
        self.held.load(Ordering::SeqCst)
    }

    /// Counts one more mark, or `false` when `capacity` would pass.
    pub(crate) fn reserve(&self, capacity: usize) -> bool {
        self.held
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < capacity).then_some(n + 1)
            })
            .is_ok()
    }

    /// Gives back `gone` marks dropped from `tenant`, which holds `left` now (called under that
    /// tenant's shard lock, so the counts per tenant follow the shard).
    pub(crate) fn settle(&self, tenant: i64, gone: usize, left: usize) {
        if gone > 0 {
            self.held.fetch_sub(gone, Ordering::SeqCst);
            self.holders().set(tenant, left);
        }
    }

    /// `tenant` holds `len` marks after a store (under its shard lock).
    pub(crate) fn stored_by(&self, tenant: i64, len: usize) {
        self.holders().set(tenant, len);
    }

    /// The fair share of one tenant with `tenant` counted active: the global capacity split over
    /// the tenants holding marks, at least one, at most the per-tenant capacity.
    pub(crate) fn share(&self, tenant: i64, bounds: MarkBounds) -> usize {
        self.holders().share(tenant, bounds)
    }

    /// The tenant to evict one mark from so `tenant`, below its fair share, can store one while
    /// the global bound is full: the largest holder, only if it is above its share. Never a
    /// tenant at or below its share, never `tenant` itself.
    pub(crate) fn victim(&self, tenant: i64, bounds: MarkBounds) -> Option<i64> {
        let h = self.holders();
        let share = h.share(tenant, bounds);
        if h.by_tenant.get(&tenant).copied().unwrap_or(0) >= share {
            return None;
        }
        h.by_size
            .last()
            .filter(|&&(len, holder)| len > share && holder != tenant)
            .map(|&(_, holder)| holder)
    }

    fn holders(&self) -> MutexGuard<'_, Holders> {
        self.holders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn stats(&self) -> MarkStats {
        let load = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let entries = self.held();
        MarkStats {
            entries,
            bytes: entries.saturating_mul(MARK_BYTES),
            hits: load(&self.hits),
            stored: load(&self.stored),
            discarded: load(&self.discarded),
            refused: load(&self.refused),
            evicted: load(&self.evicted),
        }
    }
}

/// How many marks of one kind each tenant holds, also by count, so the largest holder is found
/// in `O(log tenants)` (no scan of the shards).
#[derive(Debug, Default)]
struct Holders {
    by_tenant: HashMap<i64, usize>,
    by_size: BTreeSet<(usize, i64)>,
}

impl Holders {
    fn set(&mut self, tenant: i64, len: usize) {
        let old = if len == 0 {
            self.by_tenant.remove(&tenant)
        } else {
            self.by_tenant.insert(tenant, len)
        };
        if let Some(old) = old {
            self.by_size.remove(&(old, tenant));
        }
        if len > 0 {
            self.by_size.insert((len, tenant));
        }
    }

    fn share(&self, tenant: i64, bounds: MarkBounds) -> usize {
        let active = self.by_tenant.len() + usize::from(!self.by_tenant.contains_key(&tenant));
        (bounds.capacity / active.max(1))
            .max(1)
            .min(bounds.tenant_capacity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_are_64_hex_digits_of_either_case() {
        assert_eq!(sha_key(&"Ab".repeat(32)), Some([0xab; 32]));
        assert_eq!(sha_key(&"0f".repeat(32)), Some([0x0f; 32]));
        for odd in ["a", &"g".repeat(64), &"a".repeat(63), &"a".repeat(65)] {
            assert_eq!(sha_key(odd), None, "{odd}");
        }
    }

    #[test]
    fn marks_serve_their_span_expire_oldest_first_and_drop_by_user() {
        let mut m = Marks::default();
        m.insert([1; 32], 10, 20, 7, 1);
        m.insert([2; 32], 15, 25, 8, 2);
        m.insert([3; 32], 15, 25, 7, 3);
        let one = m
            .get(&[1; 32])
            .map(|k| (k.serves(9), k.serves(10), k.serves(20)));
        assert_eq!(one, Some((false, true, false)));
        assert_eq!(m.expire(19), 0);
        assert_eq!(m.expire(20), 1);
        assert_eq!(m.drop_user(7), 1);
        assert_eq!((m.len(), m.take(&[2; 32]), m.take(&[2; 32])), (1, 1, 0));
        assert!(m.is_empty() && m.order.is_empty());
        assert_eq!(m.evict(), 0);
        let t = Tally::default();
        assert!(t.reserve(1) && !t.reserve(1));
        t.settle(9, 1, 0);
        assert_eq!(t.stats().entries, 0);
        assert!(MarkBounds::OFF.off());
        assert_eq!(format!("{m:?}"), "Marks { len: 0, .. }");
    }

    #[test]
    fn the_victim_is_only_a_tenant_above_its_fair_share() {
        let bounds = MarkBounds {
            ttl: 1,
            capacity: 10,
            tenant_capacity: 8,
        };
        let t = Tally::default();
        // Alone, a tenant's share is the per-tenant capacity; a newcomer halves it.
        assert_eq!(t.share(1, bounds), 8);
        t.stored_by(1, 8);
        assert_eq!((t.share(1, bounds), t.share(2, bounds)), (8, 5));
        assert_eq!(t.victim(2, bounds), Some(1), "8 is above the share of 5");
        assert_eq!(t.victim(1, bounds), None, "never itself");
        // At the share, nobody is evicted for another.
        t.stored_by(1, 5);
        t.stored_by(2, 4);
        assert_eq!(t.victim(2, bounds), None);
        assert_eq!(t.victim(3, bounds), Some(1), "three share 3 each");
        // A tenant at or above its own share never takes from another.
        t.stored_by(2, 5);
        assert_eq!((t.victim(2, bounds), t.victim(1, bounds)), (None, None));
        // The share is at least one, and dropping to zero forgets the tenant.
        let tiny = MarkBounds {
            capacity: 1,
            ..bounds
        };
        assert_eq!(t.share(3, tiny), 1);
        t.stored_by(1, 0);
        t.stored_by(2, 0);
        assert_eq!(t.share(3, bounds), 8);
        assert!(t.holders().by_size.is_empty());
    }
}
