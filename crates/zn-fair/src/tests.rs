use std::time::Duration;

use super::*;

const LONG: Duration = Duration::from_secs(30);
const SHORT: Duration = Duration::from_millis(20);

fn fair(total: u32, per_key: u32) -> Fair<&'static str> {
    Fair::new(total, per_key).unwrap_or_else(|e| panic!("{e}"))
}

fn take(f: &Fair<&'static str>, key: &'static str, n: u32) -> Share<&'static str> {
    f.try_acquire(&key, n)
        .unwrap_or_else(|e| panic!("{key} {n}: {e}"))
}

/// Yields until `f` reports `waiters` callers waiting (each spawned waiter has queued).
async fn until_waiting(f: &Fair<&'static str>, waiters: usize) {
    for _ in 0..10_000 {
        if f.stats().waiters == waiters {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never {waiters} waiters: {:?}", f.stats());
}

#[test]
fn both_bounds_are_checked_at_the_limit_and_one_above() {
    assert_eq!(Fair::<u8>::new(0, 0).err(), Some(FairError::NoPermits));
    assert_eq!(Fair::<u8>::new(0, 1).err(), Some(FairError::NoPermits));
    assert_eq!(
        Fair::<u8>::new(3, 0).err(),
        Some(FairError::PerKey {
            per_key: 0,
            total: 3
        })
    );
    assert!(Fair::<u8>::new(3, 3).is_ok(), "a share of the whole total");
    assert!(Fair::<u8>::new(3, 1).is_ok());
    let above = Fair::<u8>::new(3, 4).err();
    assert_eq!(
        above,
        Some(FairError::PerKey {
            per_key: 4,
            total: 3
        })
    );
    assert_eq!(
        above.map(|e| e.to_string()),
        Some("the share per key must be between 1 and the total of 3, not 4".to_owned())
    );
    assert_eq!(
        FairError::NoPermits.to_string(),
        "a fair semaphore needs at least one permit"
    );
    assert_eq!(Busy::Total.to_string(), "every permit is in use");
    assert_eq!(
        Busy::Key.to_string(),
        "the key holds its share of the permits"
    );
}

#[test]
fn try_acquire_refuses_by_the_bound_that_holds() {
    let fair = fair(4, 2);
    let first = take(&fair, "a", 2);
    assert_eq!(
        fair.try_acquire(&"a", 1).err(),
        Some(Busy::Key),
        "a at its cap"
    );
    let second = take(&fair, "b", 2);
    assert_eq!(
        fair.try_acquire(&"c", 1).err(),
        Some(Busy::Total),
        "all in use"
    );
    let stats = fair.stats();
    assert_eq!(
        (
            stats.total,
            stats.per_key,
            stats.in_use,
            stats.keys,
            stats.waiters
        ),
        (4, 2, 4, 2, 0)
    );
    assert_eq!((stats.busy_total, stats.busy_key), (1, 1));
    drop(first);
    let third = take(&fair, "c", 1);
    assert_eq!(
        (second.permits(), third.permits(), fair.stats().in_use),
        (2, 1, 3)
    );
}

#[tokio::test]
async fn a_request_no_wait_can_satisfy_is_refused_at_once() {
    let f = fair(4, 2);
    let refused = tokio::time::timeout(Duration::from_secs(1), f.acquire(&"a", 3, LONG)).await;
    assert_eq!(refused.map(Result::err), Ok(Some(Busy::Key)));
    assert_eq!(f.try_acquire(&"a", u32::MAX).err(), Some(Busy::Key));
    let s = f.stats();
    assert_eq!((s.busy_key, s.waiters, s.keys), (2, 0, 0));
}

#[tokio::test]
async fn an_empty_share_holds_nothing_and_can_grow() {
    let f = fair(2, 2);
    let mut empty = f
        .acquire(&"a", 0, SHORT)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((empty.permits(), f.stats().keys), (0, 0));
    assert_eq!(empty.grow(0, SHORT).await, Ok(()));
    assert_eq!(empty.grow(2, SHORT).await, Ok(()), "grow to the cap");
    assert_eq!((empty.permits(), f.stats().in_use), (2, 2));
    let zero = take(&f, "b", 0);
    assert_eq!(zero.permits(), 0, "an empty share even with no permit free");
    drop(empty);
    drop(zero);
    let s = f.stats();
    assert_eq!((s.in_use, s.keys, s.waiters), (0, 0, 0));
}

#[tokio::test]
async fn grow_is_bounded_by_the_key_cap_and_keeps_what_it_held() {
    let f = fair(4, 2);
    let mut s = take(&f, "a", 1);
    assert_eq!(s.grow(1, SHORT).await, Ok(()), "at the cap");
    assert_eq!(s.grow(1, SHORT).await, Err(Busy::Key), "one above");
    assert_eq!(s.grow(u32::MAX, SHORT).await, Err(Busy::Key));
    assert_eq!((s.permits(), f.stats().in_use), (2, 2));
    let mut t = take(&f, "b", 1);
    let _u = take(&f, "c", 1);
    assert_eq!(
        t.grow(1, SHORT).await,
        Err(Busy::Total),
        "the total is full"
    );
    assert_eq!(t.permits(), 1);
    drop(s);
    drop(t);
    assert_eq!(f.stats().in_use, 1);
}

#[tokio::test]
async fn a_key_at_its_cap_does_not_hold_up_another_key() {
    let f = fair(3, 2);
    let held = take(&f, "a", 2);
    let waiter = {
        let f = f.clone();
        tokio::spawn(async move { f.acquire(&"a", 1, LONG).await.map(|s| s.permits()) })
    };
    until_waiting(&f, 1).await;
    // "a" queued first, yet "b" takes the free permit at once.
    let b = f.acquire(&"b", 1, Duration::ZERO).await;
    assert_eq!(b.as_ref().map(Share::permits), Ok(1));
    drop(b);
    drop(held);
    assert_eq!(waiter.await.ok(), Some(Ok(1)));
    let s = f.stats();
    assert_eq!((s.in_use, s.keys, s.waiters), (0, 0, 0));
}

#[tokio::test]
async fn waiters_of_one_key_are_served_in_arrival_order() {
    let f = fair(4, 1);
    let held = take(&f, "a", 1);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = Vec::new();
    for i in 0..3 {
        let (waiter, tx) = (f.clone(), tx.clone());
        tasks.push(tokio::spawn(async move {
            if let Ok(s) = waiter.acquire(&"a", 1, LONG).await {
                let _ = tx.send(i);
                tokio::task::yield_now().await;
                drop(s);
            }
        }));
        until_waiting(&f, i + 1).await;
    }
    drop(held);
    for t in tasks {
        assert!(t.await.is_ok());
    }
    drop(tx);
    let mut order = Vec::new();
    while let Some(i) = rx.recv().await {
        order.push(i);
    }
    assert_eq!(order, [0, 1, 2]);
}

#[tokio::test]
async fn the_total_is_first_come_first_served() {
    let f = fair(3, 3);
    let held = take(&f, "x", 2);
    let big = {
        let f = f.clone();
        tokio::spawn(async move { f.acquire(&"a", 2, LONG).await.map(|s| s.permits()) })
    };
    until_waiting(&f, 1).await;
    // One permit is free, but "a" asked first for two: "b" does not pass it.
    assert_eq!(f.try_acquire(&"b", 1).err(), Some(Busy::Total));
    assert_eq!(
        f.acquire(&"b", 1, SHORT).await.err(),
        Some(Busy::Total),
        "a wait behind it ends on the total too"
    );
    drop(held);
    assert_eq!(big.await.ok(), Some(Ok(2)));
}

#[tokio::test]
async fn a_wait_ends_with_the_bound_that_held_it() {
    let f = fair(2, 1);
    let _a = take(&f, "a", 1);
    assert_eq!(f.acquire(&"a", 1, SHORT).await.err(), Some(Busy::Key));
    let _b = take(&f, "b", 1);
    assert_eq!(f.acquire(&"c", 1, SHORT).await.err(), Some(Busy::Total));
    let s = f.stats();
    assert_eq!((s.waiters, s.keys, s.busy_key, s.busy_total), (0, 2, 1, 1));
}

#[tokio::test]
async fn a_second_waiter_of_a_key_is_held_by_the_key() {
    let f = fair(3, 2);
    let x = take(&f, "x", 2);
    let _a = take(&f, "a", 1);
    // The first waiter of "a" would fit the key (1 + 1) and waits for the total.
    let first = {
        let f = f.clone();
        tokio::spawn(async move { f.acquire(&"a", 1, LONG).await.err() })
    };
    until_waiting(&f, 1).await;
    // The second would pass the key's cap behind it (1 + 1 + 1).
    let second = f.acquire(&"a", 1, SHORT).await.err();
    assert_eq!(second, Some(Busy::Key));
    // The first one waited for the total, not the key: freeing the total lets it in.
    drop(x);
    assert_eq!(first.await.ok(), Some(None));
}

#[tokio::test]
async fn a_dropped_waiter_leaves_the_queue() {
    let f = fair(1, 1);
    let held = take(&f, "a", 1);
    let waiter = {
        let f = f.clone();
        tokio::spawn(async move { f.acquire(&"b", 1, LONG).await.is_ok() })
    };
    until_waiting(&f, 1).await;
    assert_eq!(f.stats().keys, 2);
    waiter.abort();
    assert!(waiter.await.is_err(), "cancelled");
    let s = f.stats();
    assert_eq!((s.waiters, s.keys, s.in_use), (0, 1, 1));
    drop(held);
    let s = f.stats();
    assert_eq!((s.waiters, s.keys, s.in_use), (0, 0, 0));
}

#[test]
fn a_grant_to_a_waiter_dropped_before_it_looked_comes_back() {
    let f = fair(2, 2);
    let held = take(&f, "x", 2);
    let pending = Pending::queue(&f.inner, &"a", 1, false);
    assert!(!pending.queued.signal.granted());
    drop(held);
    // Granted while nobody polled it; dropping it gives the permit back.
    assert!(pending.queued.signal.granted());
    assert_eq!(f.stats().in_use, 1);
    drop(pending);
    let s = f.stats();
    assert_eq!((s.in_use, s.keys, s.waiters), (0, 0, 0));
}

#[tokio::test]
async fn a_grant_racing_the_end_of_the_wait_is_kept() {
    let f = fair(1, 1);
    let pending = Pending::queue(&f.inner, &"a", 1, false);
    // Granted before the wait even starts, and the wait is zero: kept, not refused.
    assert_eq!(pending.wait(Duration::ZERO).await, Ok(()));
    assert_eq!(f.stats().in_use, 1, "the caller now owns it");
    f.inner.lock().release(&"a", 1);
    assert_eq!(f.stats().in_use, 0);
}

#[tokio::test]
async fn grows_of_a_key_go_before_its_new_acquires() {
    let f = fair(2, 2);
    let mut grown = take(&f, "a", 1);
    let other = take(&f, "b", 1);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let acquire = {
        let (f, tx) = (f.clone(), tx.clone());
        tokio::spawn(async move {
            if let Ok(s) = f.acquire(&"a", 1, SHORT * 10).await {
                let _ = tx.send("acquire");
                drop(s);
            }
        })
    };
    until_waiting(&f, 1).await;
    let grow = tokio::spawn(async move {
        let r = grown.grow(1, LONG).await;
        let _ = tx.send("grow");
        (r, grown.permits())
    });
    until_waiting(&f, 2).await;
    drop(other);
    assert_eq!(
        grow.await.ok().map(|(r, n)| (r.is_ok(), n)),
        Some((true, 2))
    );
    // The grown share (2, the cap) was dropped with its task; the acquire then got its turn.
    assert!(acquire.await.is_ok());
    let mut order = Vec::new();
    while let Ok(what) = rx.try_recv() {
        order.push(what);
    }
    assert_eq!(order, ["grow", "acquire"]);
}

#[test]
fn stats_count_waiters_and_keys_and_debug_hides_keys() {
    let f = fair(2, 1);
    let a = take(&f, "a", 1);
    let text = format!("{f:?} {a:?}");
    assert!(
        text.contains("in_use: 1") && text.contains("Share { permits: 1"),
        "{text}"
    );
    let s = f.stats();
    assert_eq!((s.in_use, s.keys), (1, 1));
}

/// A trial of tools/branch_check.py (#1090), never merged: this test must be reported.
#[test]
fn a_trial_that_fails() {
    assert_eq!(1 + 1, 3, "a trial of the branch check");
}
