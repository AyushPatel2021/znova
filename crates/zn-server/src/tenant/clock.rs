//! A map of at most `max` entries that, when full, evicts one entry by the CLOCK rule: a hand walks
//! the entries in a ring; an entry used since the hand last passed it is spared once (its mark
//! cleared), the first one unused, or that its owner calls stale, makes room. So a hot entry stays
//! while a flood of new keys only ever replaces cold ones, and room costs amortised O(1), never a
//! sweep or a clear of the whole map.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

/// What [`Clock::put`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Put {
    /// The key was there; its value was replaced.
    Replaced,
    /// The key was added to a map with room.
    Added,
    /// The key took the place of an evicted one.
    Evicted,
}

struct Slot<K, V> {
    key: K,
    value: V,
    /// Used since the hand last passed it.
    used: bool,
}

pub(crate) struct Clock<K, V> {
    max: usize,
    slots: Vec<Slot<K, V>>,
    /// Each key's place in `slots`.
    index: HashMap<K, usize>,
    /// The next slot the hand looks at.
    hand: usize,
}

impl<K: Hash + Eq + Clone, V> Clock<K, V> {
    /// A map of at most `max` entries (at least one).
    pub(crate) fn new(max: usize) -> Self {
        Self {
            max: max.max(1),
            slots: Vec::new(),
            index: HashMap::new(),
            hand: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    /// The value of `key`, marked used.
    pub(crate) fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let &at = self.index.get(key)?;
        let slot = self.slots.get_mut(at)?;
        slot.used = true;
        Some(&mut slot.value)
    }

    /// Removes `key`; the last entry takes its slot.
    pub(crate) fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let at = self.index.remove(key)?;
        if at >= self.slots.len() {
            return None;
        }
        let slot = self.slots.swap_remove(at);
        if let Some(moved) = self.slots.get(at) {
            self.index.insert(moved.key.clone(), at);
        }
        Some(slot.value)
    }

    /// Stores `value` under `key` (made by `owned` only when the key is new), marked used. A new key
    /// in a full map takes the slot of the first entry from the hand on that `stale` calls stale or
    /// that was not used since the hand last passed it.
    pub(crate) fn put<Q>(
        &mut self,
        key: &Q,
        value: V,
        owned: impl FnOnce(&Q) -> K,
        stale: impl Fn(&V) -> bool,
    ) -> Put
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if let Some(slot) = self.index.get(key).and_then(|&at| self.slots.get_mut(at)) {
            slot.value = value;
            slot.used = true;
            return Put::Replaced;
        }
        let key = owned(key);
        if self.slots.len() < self.max {
            self.index.insert(key.clone(), self.slots.len());
            self.slots.push(Slot {
                key,
                value,
                used: true,
            });
            return Put::Added;
        }
        let at = self.victim(stale);
        let Some(slot) = self.slots.get_mut(at) else {
            // `victim` answers a slot of a full, so non-empty, map.
            return Put::Added;
        };
        let old = std::mem::replace(
            slot,
            Slot {
                key: key.clone(),
                value,
                used: true,
            },
        );
        self.index.remove::<K>(&old.key);
        self.index.insert(key, at);
        Put::Evicted
    }

    /// The slot to evict: at most two turns of the hand, since after one every mark is cleared.
    fn victim(&mut self, stale: impl Fn(&V) -> bool) -> usize {
        let len = self.slots.len();
        for _ in 0..=2 * len {
            if self.hand >= len {
                self.hand = 0;
            }
            let at = self.hand;
            self.hand += 1;
            let Some(slot) = self.slots.get_mut(at) else {
                break;
            };
            if !slot.used || stale(&slot.value) {
                return at;
            }
            slot.used = false;
        }
        0
    }

    /// Every value, for counting.
    #[cfg(test)]
    pub(crate) fn values(&self) -> impl Iterator<Item = &V> {
        self.slots.iter().map(|s| &s.value)
    }

    /// Whether a new key would be added without evicting another.
    pub(crate) fn has_room(&self) -> bool {
        self.slots.len() < self.max
    }

    /// Holds at most `max` entries (at least one) from now on: a smaller bound than the entries
    /// held evicts the excess by the CLOCK rule at once.
    pub(crate) fn set_max(&mut self, max: usize) {
        self.max = max.max(1);
        while self.slots.len() > self.max {
            let at = self.victim(|_| false);
            let Some(key) = self.slots.get(at).map(|s| s.key.clone()) else {
                break;
            };
            self.remove::<K>(&key);
        }
    }

    /// Changes every value in place, marking none used.
    pub(crate) fn for_each_mut(&mut self, mut f: impl FnMut(&mut V)) {
        for slot in &mut self.slots {
            f(&mut slot.value);
        }
    }

    /// Drops every entry, keeping the bound.
    pub(crate) fn clear(&mut self) {
        self.slots.clear();
        self.index.clear();
        self.hand = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn arc(s: &str) -> Arc<str> {
        Arc::from(s)
    }

    #[test]
    fn a_full_map_evicts_one_unused_entry_and_spares_used_ones() {
        let mut m: Clock<Arc<str>, u32> = Clock::new(3);
        let never = |_: &u32| false;
        assert_eq!(m.put("a", 1, arc, never), Put::Added);
        assert_eq!(m.put("b", 2, arc, never), Put::Added);
        assert_eq!(m.put("c", 3, arc, never), Put::Added);
        assert_eq!(m.put("b", 20, arc, never), Put::Replaced);
        assert_eq!(m.len(), 3);
        // Everything is marked: one full turn clears the marks, then the first slot goes.
        assert_eq!(m.put("d", 4, arc, never), Put::Evicted);
        assert_eq!((m.len(), m.get_mut("a")), (3, None));
        // `b` is used again; `c` was passed unused, so it goes next, never `b`.
        assert_eq!(m.get_mut("b").copied(), Some(20));
        assert_eq!(m.put("e", 5, arc, never), Put::Evicted);
        assert_eq!(m.get_mut("c"), None);
        assert_eq!(m.get_mut("b").copied(), Some(20));
        // A flood of new keys keeps replacing cold ones while a hot key is used between them.
        for i in 0..100 {
            m.put(format!("flood{i}").as_str(), i, arc, never);
            assert_eq!(m.get_mut("b").copied(), Some(20), "round {i}");
        }
        assert_eq!(m.len(), 3);
        assert_eq!(m.index.len(), 3);
    }

    #[test]
    fn a_stale_entry_goes_before_an_unused_one_further_on() {
        let mut m: Clock<Arc<str>, u32> = Clock::new(3);
        let never = |_: &u32| false;
        for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
            m.put(k, v, arc, never);
        }
        // All used: without staleness `a` would go after a full turn; `b` is stale, so it goes first.
        assert_eq!(m.put("d", 4, arc, |&v| v == 2), Put::Evicted);
        assert_eq!(m.get_mut("b"), None);
        assert!(m.get_mut("a").is_some());
    }

    #[test]
    fn removal_moves_the_last_entry_and_keeps_the_index_true() {
        let mut m: Clock<Arc<str>, u32> = Clock::new(4);
        let never = |_: &u32| false;
        for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
            m.put(k, v, arc, never);
        }
        assert_eq!(m.remove("a"), Some(1));
        assert_eq!(m.remove("a"), None);
        assert_eq!(m.get_mut("c").copied(), Some(3));
        assert_eq!(m.remove("c"), Some(3), "moved into the slot of `a`");
        assert_eq!(m.remove("b"), Some(2));
        assert_eq!((m.len(), m.index.len()), (0, 0));
        assert_eq!(m.values().count(), 0);
        // A map of nothing still holds one entry.
        let mut one: Clock<Arc<str>, u32> = Clock::new(0);
        one.put("x", 1, arc, never);
        assert_eq!(one.put("y", 2, arc, never), Put::Evicted);
        assert_eq!(one.values().copied().collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn a_smaller_bound_evicts_the_excess_at_once_and_a_larger_one_makes_room() {
        let mut m: Clock<Arc<str>, u32> = Clock::new(4);
        let never = |_: &u32| false;
        for (k, v) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
            m.put(k, v, arc, never);
        }
        // The same bound evicts nothing; a bound of nothing still holds one entry.
        m.set_max(4);
        assert_eq!(m.len(), 4);
        m.set_max(0);
        assert_eq!((m.len(), m.index.len()), (1, 1));
        m.set_max(2);
        assert_eq!(m.put("e", 5, arc, never), Put::Added);
        assert_eq!(m.put("f", 6, arc, never), Put::Evicted);
        assert_eq!((m.len(), m.index.len()), (2, 2));
        // The index stays true after the evictions: every value is found under its key.
        assert_eq!(m.get_mut("f").copied(), Some(6));
    }

    #[test]
    fn values_change_in_place_and_a_clear_keeps_the_bound() {
        let mut m: Clock<Arc<str>, u32> = Clock::new(2);
        let never = |_: &u32| false;
        m.put("a", 1, arc, never);
        m.put("b", 2, arc, never);
        m.for_each_mut(|v| *v *= 10);
        assert_eq!(m.get_mut("a").copied(), Some(10));
        assert_eq!(m.get_mut("b").copied(), Some(20));
        m.clear();
        assert_eq!((m.len(), m.index.len(), m.get_mut("a")), (0, 0, None));
        assert_eq!(m.put("c", 3, arc, never), Put::Added);
        assert_eq!(m.put("d", 4, arc, never), Put::Added);
        assert_eq!(
            m.put("e", 5, arc, never),
            Put::Evicted,
            "the bound stays two"
        );
    }
}
