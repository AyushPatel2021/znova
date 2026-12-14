//! The failed-name cache (audit2 E2): a name that did not resolve (an error, no address, or no answer
//! within the lookup deadline) is answered from here for a while without a lookup, so a burst of sends
//! to a dead or slow name costs one lookup, not one per send.
//!
//! Bounded by entries; when full, the oldest entry goes. Staleness is stated: a name that starts
//! resolving stays refused for at most the time to live. A Bloom filter (docs/decisions.md 12) is the
//! later form if this ever needs to remember far more names than it can hold.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// What the failed-name cache is doing, and how often it answered (rule 20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NegativeStats {
    /// Names held now (some may have expired and wait to be dropped).
    pub entries: usize,
    /// Lookups answered from the cache since start (no lookup made).
    pub hits: u64,
    /// Lookups the cache could not answer since start.
    pub misses: u64,
    /// Entries dropped to make room since start.
    pub evictions: u64,
}

struct State {
    /// Name to the moment its entry expires.
    names: HashMap<String, Instant>,
    /// Names in insertion order with the expiry they were inserted with; an item whose expiry no
    /// longer matches the map's (the name failed again, or went) is skipped when evicting.
    order: VecDeque<(String, Instant)>,
    stats: NegativeStats,
}

pub(crate) struct Negative {
    state: Mutex<State>,
    ttl: Duration,
    capacity: usize,
}

impl Negative {
    pub(crate) fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            state: Mutex::new(State {
                names: HashMap::new(),
                order: VecDeque::new(),
                stats: NegativeStats::default(),
            }),
            ttl,
            capacity,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change is made whole before anything can panic: a poisoned lock guards a
        // consistent state.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// True when `name` failed within the time to live (a hit costs no lookup).
    pub(crate) fn failed(&self, name: &str) -> bool {
        self.failed_at(name, Instant::now())
    }

    fn failed_at(&self, name: &str, now: Instant) -> bool {
        let mut state = self.lock();
        let hit = match state.names.get(name) {
            Some(expires) if *expires > now => true,
            Some(_) => {
                state.names.remove(name);
                false
            }
            None => false,
        };
        if hit {
            state.stats.hits += 1;
        } else {
            state.stats.misses += 1;
        }
        hit
    }

    /// Remembers that `name` failed.
    pub(crate) fn insert(&self, name: &str) {
        self.insert_at(name, Instant::now());
    }

    fn insert_at(&self, name: &str, now: Instant) {
        let expires = now + self.ttl;
        let mut state = self.lock();
        if state.names.insert(name.to_owned(), expires).is_none() {
            while state.names.len() > self.capacity {
                let Some((oldest, at)) = state.order.pop_front() else {
                    break;
                };
                if state.names.get(&oldest) == Some(&at) {
                    state.names.remove(&oldest);
                    state.stats.evictions += 1;
                }
            }
        }
        state.order.push_back((name.to_owned(), expires));
        // Stale order items (re-inserted or expired names) never outnumber live ones by much: drop
        // them once the queue holds twice the capacity, so it stays bounded too.
        if state.order.len() > 2 * self.capacity {
            let State { names, order, .. } = &mut *state;
            order.retain(|(n, at)| names.get(n) == Some(at));
        }
    }

    pub(crate) fn stats(&self) -> NegativeStats {
        let state = self.lock();
        NegativeStats {
            entries: state.names.len(),
            ..state.stats
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_name_is_a_hit_until_its_time_to_live_passes() {
        let cache = Negative::new(Duration::from_secs(60), 8);
        let t0 = Instant::now();
        assert!(!cache.failed_at("a.test", t0));
        cache.insert_at("a.test", t0);
        assert!(cache.failed_at("a.test", t0 + Duration::from_secs(59)));
        assert!(!cache.failed_at("b.test", t0));
        // Expired: a miss, and the entry is gone.
        assert!(!cache.failed_at("a.test", t0 + Duration::from_secs(60)));
        assert_eq!(
            cache.stats(),
            NegativeStats {
                entries: 0,
                hits: 1,
                misses: 3,
                evictions: 0
            }
        );
    }

    #[test]
    fn at_capacity_the_oldest_goes_one_past_it() {
        let cache = Negative::new(Duration::from_secs(60), 3);
        let t0 = Instant::now();
        for name in ["a", "b", "c"] {
            cache.insert_at(name, t0);
        }
        assert_eq!(cache.stats().entries, 3);
        assert_eq!(cache.stats().evictions, 0);
        cache.insert_at("d", t0);
        assert_eq!(cache.stats().entries, 3);
        assert_eq!(cache.stats().evictions, 1);
        assert!(!cache.failed_at("a", t0));
        for name in ["b", "c", "d"] {
            assert!(cache.failed_at(name, t0), "{name}");
        }
    }

    #[test]
    fn a_name_failing_again_is_refreshed_not_duplicated() {
        let cache = Negative::new(Duration::from_secs(10), 2);
        let t0 = Instant::now();
        cache.insert_at("a", t0);
        cache.insert_at("b", t0);
        // "a" again: its old order item is stale, so "b" is the oldest live entry.
        cache.insert_at("a", t0 + Duration::from_secs(5));
        cache.insert_at("c", t0 + Duration::from_secs(5));
        assert!(cache.failed_at("a", t0 + Duration::from_secs(12)));
        assert!(!cache.failed_at("b", t0 + Duration::from_secs(5)));
        assert!(cache.failed_at("c", t0 + Duration::from_secs(5)));
        assert_eq!(cache.stats().entries, 2);
    }

    #[test]
    fn the_order_queue_stays_bounded() {
        let cache = Negative::new(Duration::from_secs(10), 2);
        let t0 = Instant::now();
        for i in 0..100u32 {
            cache.insert_at("same", t0 + Duration::from_millis(u64::from(i)));
        }
        let state = cache.lock();
        assert!(state.order.len() <= 4, "{}", state.order.len());
        assert_eq!(state.names.len(), 1);
    }

    #[test]
    fn the_clock_entry_points_work() {
        let cache = Negative::new(Duration::from_secs(60), 2);
        assert!(!cache.failed("x"));
        cache.insert("x");
        assert!(cache.failed("x"));
    }
}
