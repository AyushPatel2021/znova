//! `Fair` under real concurrency (a multi-threaded runtime): the bounds hold at every instant, a key
//! at its cap does not delay another key (measured as overlap, not as durations), and nothing leaks.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use zn_fair::{Busy, Fair};

const KEYS: usize = 8;

/// Permits counted as held by the test, per key and in total; raised after a grant and lowered
/// before the share drops, so they never exceed what the semaphore really holds.
struct Held {
    per_key: Vec<AtomicU32>,
    total: AtomicU32,
    max_key: AtomicU32,
    max_total: AtomicU32,
}

impl Held {
    fn new() -> Self {
        Self {
            per_key: (0..KEYS).map(|_| AtomicU32::new(0)).collect(),
            total: AtomicU32::new(0),
            max_key: AtomicU32::new(0),
            max_total: AtomicU32::new(0),
        }
    }

    fn add(&self, key: usize, n: u32) {
        if let Some(k) = self.per_key.get(key) {
            let now = k.fetch_add(n, Ordering::SeqCst) + n;
            self.max_key.fetch_max(now, Ordering::SeqCst);
        }
        let now = self.total.fetch_add(n, Ordering::SeqCst) + n;
        self.max_total.fetch_max(now, Ordering::SeqCst);
    }

    fn sub(&self, key: usize, n: u32) {
        if let Some(k) = self.per_key.get(key) {
            k.fetch_sub(n, Ordering::SeqCst);
        }
        self.total.fetch_sub(n, Ordering::SeqCst);
    }
}

/// A small deterministic generator, so the run is the same every time.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n.max(1)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_bounds_hold_under_load_and_nothing_leaks() {
    let (total, per_key) = (6, 3);
    let fair: Fair<usize> = Fair::new(total, per_key).unwrap_or_else(|e| panic!("{e}"));
    let held = Arc::new(Held::new());
    let granted = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for task in 0..48_u64 {
        let (fair, held, granted) = (fair.clone(), held.clone(), granted.clone());
        tasks.push(tokio::spawn(async move {
            let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (task + 1));
            for _ in 0..40 {
                let key = usize::try_from(rng.below(KEYS as u64)).unwrap_or(0);
                let n = u32::try_from(rng.below(2) + 1).unwrap_or(1);
                let wait = Duration::from_millis(rng.below(4));
                let Ok(mut share) = fair.acquire(&key, n, wait).await else {
                    continue;
                };
                held.add(key, n);
                granted.fetch_add(1, Ordering::SeqCst);
                if rng.below(3) == 0 && share.grow(1, Duration::from_millis(1)).await.is_ok() {
                    held.add(key, 1);
                }
                if rng.below(2) == 0 {
                    tokio::task::yield_now().await;
                } else {
                    tokio::time::sleep(Duration::from_micros(rng.below(300))).await;
                }
                held.sub(key, share.permits());
                drop(share);
            }
        }));
    }
    for t in tasks {
        assert!(t.await.is_ok(), "a task panicked");
    }
    assert!(held.max_key.load(Ordering::SeqCst) <= per_key);
    assert!(held.max_total.load(Ordering::SeqCst) <= total);
    assert!(granted.load(Ordering::SeqCst) > 100, "the load ran");
    let s = fair.stats();
    assert_eq!((s.in_use, s.waiters, s.keys), (0, 0, 0), "{s:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_at_its_cap_does_not_delay_another_key() {
    // One tenant floods with slow work; another's short jobs run beside it, never behind it.
    let fair: Fair<&'static str> = Fair::new(4, 3).unwrap_or_else(|e| panic!("{e}"));
    let flood_in = Arc::new(AtomicU32::new(0));
    let flood_max = Arc::new(AtomicU32::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let mut flood = Vec::new();
    for _ in 0..12 {
        let (fair, flood_in, flood_max, release) = (
            fair.clone(),
            flood_in.clone(),
            flood_max.clone(),
            release.clone(),
        );
        flood.push(tokio::spawn(async move {
            let Ok(share) = fair.acquire(&"flood", 1, Duration::from_secs(30)).await else {
                return false;
            };
            let now = flood_in.fetch_add(1, Ordering::SeqCst) + 1;
            flood_max.fetch_max(now, Ordering::SeqCst);
            release.notified().await;
            // Counted out before the permit goes, so `flood_max` never sees a fourth holder.
            flood_in.fetch_sub(1, Ordering::SeqCst);
            drop(share);
            true
        }));
    }
    // The flood holds its share and has nine callers waiting. Wait by time, not by a count of
    // yields: on a loaded runner the twelve spawned tasks may not all have queued after 10,000
    // yields (CI saw eight waiters). A holder counts itself in `flood_in` only after its acquire
    // returns, so wait for that count too: three permits held can still read two holders (CI).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let s = fair.stats();
        if s.in_use == 3 && s.waiters == 9 && flood_in.load(Ordering::SeqCst) == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let s = fair.stats();
    assert_eq!((s.in_use, s.waiters), (3, 9), "{s:?}");
    assert_eq!(
        flood_in.load(Ordering::SeqCst),
        3,
        "the flood took its share"
    );
    // While the flood stays at its cap with callers queued before it, the other key runs 50 jobs,
    // each on the one permit left, with no wait at all.
    for _ in 0..50 {
        let share = fair.try_acquire(&"probe", 1);
        assert!(
            share.is_ok(),
            "the probe waited behind the flood: {share:?}"
        );
        assert_eq!(fair.try_acquire(&"probe", 1).err(), Some(Busy::Total));
        drop(share);
        assert_eq!(
            flood_in.load(Ordering::SeqCst),
            3,
            "the flood kept its share"
        );
    }
    // Let the flood finish, a round at a time (a holder may register for the release just after one),
    // until every task has ended: a task that took its permit after the last round still gets one.
    for _ in 0..5_000 {
        if flood.iter().all(tokio::task::JoinHandle::is_finished) {
            break;
        }
        release.notify_waiters();
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    for t in flood {
        let ended = tokio::time::timeout(Duration::from_secs(10), t).await;
        assert_eq!(
            ended.ok().and_then(Result::ok),
            Some(true),
            "a flood task never ended"
        );
    }
    assert_eq!(flood_max.load(Ordering::SeqCst), 3, "never above its share");
    let s = fair.stats();
    assert_eq!((s.in_use, s.waiters, s.keys), (0, 0, 0));
}
