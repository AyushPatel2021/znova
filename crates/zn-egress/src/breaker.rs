//! The circuit breaker per destination origin (audit2 E3; docs/decisions.md 12 "Circuit breaker"):
//! after `breaker_failures` consecutive connection failures an origin's breaker opens and calls to it
//! are refused at once (`ZN-G825`) for the cooldown plus up to a fifth more at random; then one trial
//! call goes through (half-open). A trial that gets an answer closes the breaker; one that fails opens
//! it again.
//!
//! Only failing origins have an entry (a success removes it), and the entries are bounded: when full,
//! a closed entry goes first, then the open one that opened first.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// What the breakers are doing, and how often they refused (rule 20).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BreakerStats {
    /// Origins with an entry now (failing, open or half-open).
    pub entries: usize,
    /// Breakers open now (refusing until their cooldown passes).
    pub open: usize,
    /// Breakers half-open now (one trial call in flight).
    pub half_open: usize,
    /// Times a breaker opened since start.
    pub trips: u64,
    /// Calls refused by an open or half-open breaker since start.
    pub refusals: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Failing, not yet open: consecutive failures so far.
    Closed(u32),
    /// Refusing until the instant.
    Open(Instant),
    /// One trial call in flight; the others are refused.
    Trial,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    phase: Phase,
    /// When the entry was made or last opened: the eviction order of open entries.
    since: Instant,
}

struct State {
    origins: HashMap<String, Entry>,
    trips: u64,
    refusals: u64,
}

pub(crate) struct Breaker {
    state: Mutex<State>,
    failures: u32,
    cooldown: Duration,
    capacity: usize,
    random: RandomState,
}

/// Leave to make one call to an origin. Report its outcome; a call dropped without one (cancelled,
/// or stopped by one of our own refusals) says nothing about the origin: a trial dropped so lets the
/// next caller make the trial, so the breaker never stays half-open.
pub(crate) struct Pass<'a> {
    breaker: &'a Breaker,
    origin: String,
    trial: bool,
    reported: bool,
}

impl Pass<'_> {
    /// The destination answered.
    pub(crate) fn success(mut self) {
        self.reported = true;
        self.breaker.success(&self.origin);
    }

    /// The connection to the destination failed.
    pub(crate) fn failure(mut self) {
        self.reported = true;
        self.breaker
            .failure_at(&self.origin, self.trial, Instant::now());
    }
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        if !self.reported && self.trial {
            self.breaker.abandon_at(&self.origin, Instant::now());
        }
    }
}

impl Breaker {
    pub(crate) fn new(failures: u32, cooldown: Duration, capacity: usize) -> Self {
        Self {
            state: Mutex::new(State {
                origins: HashMap::new(),
                trips: 0,
                refusals: 0,
            }),
            failures,
            cooldown,
            capacity,
            random: RandomState::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change is made whole before anything can panic.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leave to call `origin`, or `None` while its breaker is open or a trial is in flight.
    pub(crate) fn admit(&self, origin: &str) -> Option<Pass<'_>> {
        self.admit_at(origin, Instant::now())
    }

    fn admit_at(&self, origin: &str, now: Instant) -> Option<Pass<'_>> {
        let mut state = self.lock();
        let trial = match state.origins.get_mut(origin) {
            None
            | Some(Entry {
                phase: Phase::Closed(_),
                ..
            }) => false,
            Some(entry) => match entry.phase {
                Phase::Open(until) if now >= until => {
                    entry.phase = Phase::Trial;
                    true
                }
                _ => {
                    state.refusals += 1;
                    return None;
                }
            },
        };
        drop(state);
        Some(Pass {
            breaker: self,
            origin: origin.to_owned(),
            trial,
            reported: false,
        })
    }

    fn success(&self, origin: &str) {
        self.lock().origins.remove(origin);
    }

    fn failure_at(&self, origin: &str, trial: bool, now: Instant) {
        let open = Phase::Open(now + self.cooldown + self.jitter(origin, now));
        let mut state = self.lock();
        let opened = if let Some(entry) = state.origins.get_mut(origin) {
            match entry.phase {
                Phase::Closed(n) if n + 1 >= self.failures => {
                    *entry = Entry {
                        phase: open,
                        since: now,
                    };
                    true
                }
                Phase::Closed(n) => {
                    entry.phase = Phase::Closed(n + 1);
                    false
                }
                Phase::Trial if trial => {
                    *entry = Entry {
                        phase: open,
                        since: now,
                    };
                    true
                }
                // A call admitted before the breaker opened: the breaker already knows.
                Phase::Open(_) | Phase::Trial => false,
            }
        } else {
            if state.origins.len() >= self.capacity {
                evict(&mut state.origins);
            }
            let opens = self.failures <= 1;
            let phase = if opens { open } else { Phase::Closed(1) };
            state
                .origins
                .insert(origin.to_owned(), Entry { phase, since: now });
            opens
        };
        if opened {
            state.trips += 1;
        }
    }

    /// A trial that ended without an outcome: the next caller may make the trial at once.
    fn abandon_at(&self, origin: &str, now: Instant) {
        if let Some(entry) = self.lock().origins.get_mut(origin)
            && entry.phase == Phase::Trial
        {
            entry.phase = Phase::Open(now);
        }
    }

    /// Up to a fifth of the cooldown, at random, so origins that failed together retry apart.
    fn jitter(&self, origin: &str, now: Instant) -> Duration {
        let span = u64::try_from((self.cooldown / 5).as_nanos()).unwrap_or(u64::MAX);
        if span == 0 {
            return Duration::ZERO;
        }
        let seed = self.random.hash_one((origin, now));
        Duration::from_nanos(seed % span)
    }

    pub(crate) fn stats(&self) -> BreakerStats {
        let state = self.lock();
        let count = |f: fn(&Phase) -> bool| state.origins.values().filter(|e| f(&e.phase)).count();
        BreakerStats {
            entries: state.origins.len(),
            open: count(|p| matches!(p, Phase::Open(_))),
            half_open: count(|p| matches!(p, Phase::Trial)),
            trips: state.trips,
            refusals: state.refusals,
        }
    }
}

/// Makes room for one entry: a closed one if any, else the one that opened first.
fn evict(origins: &mut HashMap<String, Entry>) {
    let victim = origins
        .iter()
        .find(|(_, e)| matches!(e.phase, Phase::Closed(_)))
        .or_else(|| origins.iter().min_by_key(|(_, e)| e.since))
        .map(|(origin, _)| origin.clone());
    if let Some(origin) = victim {
        origins.remove(&origin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOL: Duration = Duration::from_secs(30);

    fn fail(b: &Breaker, origin: &str, now: Instant) {
        let pass = b.admit_at(origin, now).expect("admitted");
        assert!(!pass.trial);
        let mut pass = pass;
        pass.reported = true;
        b.failure_at(origin, false, now);
    }

    #[test]
    fn opens_at_the_threshold_not_before() {
        let b = Breaker::new(5, COOL, 16);
        let t0 = Instant::now();
        for _ in 0..4 {
            fail(&b, "o", t0);
        }
        assert_eq!(b.stats().open, 0);
        assert_eq!(b.stats().entries, 1);
        assert!(b.admit_at("o", t0).is_some());
        fail(&b, "o", t0);
        let s = b.stats();
        assert_eq!((s.open, s.trips), (1, 1));
        assert!(b.admit_at("o", t0).is_none());
        assert!(
            b.admit_at("o", t0 + Duration::from_millis(29_999))
                .is_none()
        );
        assert_eq!(b.stats().refusals, 2);
        // Other origins are not affected.
        assert!(b.admit_at("other", t0).is_some());
    }

    #[test]
    fn a_success_resets_the_count() {
        let b = Breaker::new(3, COOL, 16);
        let t0 = Instant::now();
        fail(&b, "o", t0);
        fail(&b, "o", t0);
        b.admit_at("o", t0).unwrap().success();
        assert_eq!(b.stats().entries, 0);
        fail(&b, "o", t0);
        fail(&b, "o", t0);
        assert_eq!(b.stats().open, 0);
    }

    #[test]
    fn half_open_lets_one_trial_through() {
        let b = Breaker::new(1, COOL, 16);
        let t0 = Instant::now();
        fail(&b, "o", t0);
        assert_eq!(b.stats().open, 1);
        // After the cooldown and the most jitter, one trial; the next caller is refused meanwhile.
        let later = t0 + COOL + COOL / 5;
        let trial = b.admit_at("o", later).unwrap();
        assert!(trial.trial);
        assert_eq!(b.stats().half_open, 1);
        assert!(b.admit_at("o", later).is_none());
        // A failed trial opens again.
        trial.failure();
        assert_eq!((b.stats().open, b.stats().trips), (1, 2));
        // A good trial closes.
        let much_later = later + 3 * COOL;
        b.admit_at("o", much_later).unwrap().success();
        assert_eq!(
            b.stats(),
            BreakerStats {
                trips: 2,
                refusals: 1,
                ..BreakerStats::default()
            }
        );
        assert!(b.admit_at("o", much_later).is_some());
    }

    #[test]
    fn a_dropped_call_says_nothing_and_a_dropped_trial_frees_the_trial() {
        let b = Breaker::new(2, COOL, 16);
        let t0 = Instant::now();
        drop(b.admit_at("o", t0).unwrap());
        assert_eq!(b.stats().entries, 0);
        fail(&b, "o", t0);
        fail(&b, "o", t0);
        let later = t0 + 2 * COOL;
        drop(b.admit_at("o", later).unwrap());
        assert_eq!((b.stats().open, b.stats().half_open), (1, 0));
        assert_eq!(b.stats().trips, 1);
        // The next caller makes the trial at once.
        let next = b.admit_at("o", later).unwrap();
        assert!(next.trial);
        next.success();
        assert_eq!(b.stats().entries, 0);
        // Abandoning an origin without a trial in flight changes nothing.
        b.abandon_at("o", later);
        assert_eq!(b.stats().entries, 0);
    }

    #[test]
    fn late_reports_of_calls_admitted_before_opening_change_nothing() {
        let b = Breaker::new(1, COOL, 16);
        let t0 = Instant::now();
        let early = b.admit_at("o", t0).unwrap();
        fail(&b, "o", t0);
        early.failure();
        assert_eq!(b.stats().trips, 1);
        let trial = b.admit_at("o", t0 + 2 * COOL).unwrap();
        b.failure_at("o", false, t0 + 2 * COOL);
        assert_eq!(b.stats().half_open, 1);
        trial.success();
        assert_eq!(b.stats().entries, 0);
    }

    #[test]
    fn jitter_stays_within_a_fifth() {
        let b = Breaker::new(1, COOL, 16);
        let t0 = Instant::now();
        for i in 0..200u64 {
            let j = b.jitter("o", t0 + Duration::from_nanos(i));
            assert!(j < COOL / 5, "{j:?}");
        }
        let tiny = Breaker::new(1, Duration::from_nanos(4), 16);
        assert_eq!(tiny.jitter("o", t0), Duration::ZERO);
    }

    #[test]
    fn entries_are_bounded_closed_ones_go_first() {
        let b = Breaker::new(2, COOL, 2);
        let t0 = Instant::now();
        fail(&b, "a", t0);
        fail(&b, "a", t0);
        fail(&b, "b", t0 + Duration::from_secs(1));
        assert_eq!(b.stats().entries, 2);
        // Full: "b" (closed) goes, "a" (open) stays.
        fail(&b, "c", t0);
        assert_eq!(b.stats().entries, 2);
        assert!(b.admit_at("a", t0).is_none());
        // Full of open entries: the one that opened first goes.
        fail(&b, "c", t0 + Duration::from_secs(2));
        fail(&b, "d", t0 + Duration::from_secs(3));
        assert_eq!(b.stats().entries, 2);
        assert!(b.admit_at("a", t0).is_some(), "the oldest open entry went");
        assert!(b.admit_at("c", t0 + Duration::from_secs(2)).is_none());
    }
}
