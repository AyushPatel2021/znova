//! Marks on token digests that carry no principal (SEC-2, docs/decisions.md 7.1 "Unknown tokens"):
//! a token the database just did not know (refused from memory), and one it just found live (its
//! lookups skip the per-network allowance). Both kinds live per tenant shard, have one fixed size
//! ([`MARK_BYTES`]) and one TTL per kind, so the oldest mark also expires first.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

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

/// The marks of one kind in one tenant's shard.
#[derive(Debug, Default)]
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

/// The marks of one kind held in all shards, and what they did.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    held: AtomicUsize,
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

    /// Gives back `n` dropped marks.
    pub(crate) fn release(&self, n: usize) {
        if n > 0 {
            self.held.fetch_sub(n, Ordering::SeqCst);
        }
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
        t.release(1);
        assert_eq!(t.stats().entries, 0);
        assert!(MarkBounds::OFF.off());
    }
}
