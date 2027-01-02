//! A fair semaphore: a global bound of `total` permits with a cap of `per_key` permits per key (a
//! tenant), where a key at its cap never holds up another key (CLAUDE.md rule 18, "a fair share per
//! tenant"; docs/decisions.md 8 and 2.3).
//!
//! - [`Fair::acquire`] waits at most its `wait` for `n` permits of a key; [`Fair::try_acquire`] does
//!   not wait. A refusal says which bound refused ([`Busy::Total`] or [`Busy::Key`]); callers map it
//!   to their own code.
//! - A key at its cap waits without holding up other keys (no head-of-line blocking across keys);
//!   among the waiters of one key, first come, first served, with grows of shares already held
//!   ([`Share::grow`]) ahead of new acquires. On the total, first come, first served: a request for
//!   many permits is never starved by small ones that arrive after it.
//! - A [`Share`] gives every permit back when dropped; a waiter dropped (cancelled, timed out) leaves
//!   the queue and gives back anything granted to it meanwhile, so no path leaks a permit.
//! - Memory is bounded: a key has an entry only while it holds permits or has a waiter, so the map is
//!   bounded by `total` plus the callers' own concurrency.
//! - [`Fair::stats`] reports permits in use, waiters, keys and refusals per bound (rule 20).
//!
//! Users: the job worker's slots (zn-jobs); later the answer memory, egress and the hash pool.

#![forbid(unsafe_code)]

mod state;

use std::fmt;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use state::{Queued, State};

/// Which bound refused a request for permits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Busy {
    /// Every permit was in use for the whole wait (or by waiters ahead of this one).
    Total,
    /// The key held its share for the whole wait, or the request can never fit the key's cap.
    Key,
}

impl fmt::Display for Busy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Total => "every permit is in use",
            Self::Key => "the key holds its share of the permits",
        })
    }
}

impl std::error::Error for Busy {}

/// A [`Fair`] that cannot be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FairError {
    /// `total` is 0.
    NoPermits,
    /// `per_key` is 0 or above `total`.
    PerKey { per_key: u32, total: u32 },
}

impl fmt::Display for FairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPermits => f.write_str("a fair semaphore needs at least one permit"),
            Self::PerKey { per_key, total } => write!(
                f,
                "the share per key must be between 1 and the total of {total}, not {per_key}"
            ),
        }
    }
}

impl std::error::Error for FairError {}

/// What a [`Fair`] is doing now, and how often it refused (rule 20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FairStats {
    pub total: u32,
    pub per_key: u32,
    /// Permits held now.
    pub in_use: u32,
    /// Callers waiting now.
    pub waiters: usize,
    /// Keys holding permits or waiting for some now.
    pub keys: usize,
    /// Refusals since start because every permit was in use.
    pub busy_total: u64,
    /// Refusals since start because the key held its share.
    pub busy_key: u64,
}

struct Inner<K> {
    state: Mutex<State<K>>,
    /// The cap per key, fixed at construction: read without the lock.
    per_key: u32,
}

impl<K> Inner<K> {
    fn lock(&self) -> MutexGuard<'_, State<K>> {
        // Every change to the state is made whole before anything can panic, so a poisoned lock
        // still guards a consistent state.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `total` permits shared by keys, each key holding at most `per_key`. Cheap to clone; clones share
/// the permits.
pub struct Fair<K> {
    inner: Arc<Inner<K>>,
}

impl<K> Clone for Fair<K> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<K: Eq + Hash + Clone> fmt::Debug for Fair<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fair")
            .field("stats", &self.stats())
            .finish()
    }
}

impl<K: Eq + Hash + Clone> Fair<K> {
    /// `total` permits; one key holds at most `per_key` (1 to `total`).
    ///
    /// # Errors
    /// [`FairError::NoPermits`] for a `total` of 0, [`FairError::PerKey`] for a `per_key` of 0 or
    /// above `total`.
    pub fn new(total: u32, per_key: u32) -> Result<Self, FairError> {
        Ok(Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::new(total, per_key)?),
                per_key,
            }),
        })
    }

    /// Waits at most `wait` for `n` permits for `key`. A key at its cap waits without holding up
    /// other keys; among the waiters of one key, first come, first served. `n` of 0 is an empty
    /// share at once (see [`Share::grow`]).
    ///
    /// # Errors
    /// [`Busy::Key`] at once when `n` is above the key's cap (it could never fit), or when the key
    /// still held its share at the end of the wait; [`Busy::Total`] when the permits were all in
    /// use for the whole wait.
    pub async fn acquire(&self, key: &K, n: u32, wait: Duration) -> Result<Share<K>, Busy> {
        if n == 0 {
            return Ok(self.share(key, 0));
        }
        self.fits(n)?;
        Pending::queue(&self.inner, key, n, false)
            .wait(wait)
            .await?;
        Ok(self.share(key, n))
    }

    /// `n` permits for `key` now, or which bound refused them. Never passes a waiter already queued.
    ///
    /// # Errors
    /// As [`Fair::acquire`], without waiting.
    pub fn try_acquire(&self, key: &K, n: u32) -> Result<Share<K>, Busy> {
        if n == 0 {
            return Ok(self.share(key, 0));
        }
        self.fits(n)?;
        let mut state = self.inner.lock();
        let queued = state.enqueue(key, n, false);
        if !queued.signal.granted()
            && let Some(busy) = state.cancel(key, queued.ticket)
        {
            state.refused(busy);
            return Err(busy);
        }
        drop(state);
        Ok(self.share(key, n))
    }

    /// Permits in use, waiters, keys and refusals.
    #[must_use]
    pub fn stats(&self) -> FairStats {
        self.inner.lock().stats()
    }

    /// Refuses at once a request no wait can satisfy.
    fn fits(&self, n: u32) -> Result<(), Busy> {
        if n > self.inner.per_key {
            self.inner.lock().refused(Busy::Key);
            return Err(Busy::Key);
        }
        Ok(())
    }

    fn share(&self, key: &K, permits: u32) -> Share<K> {
        Share {
            inner: self.inner.clone(),
            key: key.clone(),
            permits,
        }
    }
}

/// Permits held for one key; dropping it gives every one back.
pub struct Share<K: Eq + Hash + Clone> {
    inner: Arc<Inner<K>>,
    key: K,
    permits: u32,
}

impl<K: Eq + Hash + Clone> fmt::Debug for Share<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Share")
            .field("permits", &self.permits)
            .finish_non_exhaustive()
    }
}

impl<K: Eq + Hash + Clone> Share<K> {
    /// Waits at most `wait` for `n` more permits for the same key (an answer growing row by row).
    /// Grows of one key go before its new acquires.
    ///
    /// # Errors
    /// [`Busy::Key`] at once when the share would pass the key's cap; otherwise as
    /// [`Fair::acquire`]. A refused grow keeps the permits already held.
    pub async fn grow(&mut self, n: u32, wait: Duration) -> Result<(), Busy> {
        if n == 0 {
            return Ok(());
        }
        if u64::from(self.permits) + u64::from(n) > u64::from(self.inner.per_key) {
            self.inner.lock().refused(Busy::Key);
            return Err(Busy::Key);
        }
        Pending::queue(&self.inner, &self.key, n, true)
            .wait(wait)
            .await?;
        self.permits += n;
        Ok(())
    }

    /// Permits held now.
    #[must_use]
    pub fn permits(&self) -> u32 {
        self.permits
    }
}

impl<K: Eq + Hash + Clone> Drop for Share<K> {
    fn drop(&mut self) {
        if self.permits > 0 {
            self.inner.lock().release(&self.key, self.permits);
        }
    }
}

/// A waiter in the queue. Until it is settled (granted and taken, or refused), dropping it leaves
/// the queue, or gives back the permits granted to it meanwhile.
struct Pending<'a, K: Eq + Hash + Clone> {
    inner: &'a Inner<K>,
    key: K,
    n: u32,
    queued: Queued,
    settled: bool,
}

impl<'a, K: Eq + Hash + Clone> Pending<'a, K> {
    fn queue(inner: &'a Inner<K>, key: &K, n: u32, grow: bool) -> Self {
        let queued = inner.lock().enqueue(key, n, grow);
        Self {
            inner,
            key: key.clone(),
            n,
            queued,
            settled: false,
        }
    }

    /// Until granted (`Ok`), or `wait` passed (`Err` with the bound that held it). A grant that
    /// races the end of the wait is kept.
    async fn wait(mut self, wait: Duration) -> Result<(), Busy> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if self.queued.signal.granted() {
                self.settled = true;
                return Ok(());
            }
            let notified = self.queued.signal.notify.notified();
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                let mut state = self.inner.lock();
                self.settled = true;
                return match state.cancel(&self.key, self.queued.ticket) {
                    Some(busy) => {
                        state.refused(busy);
                        Err(busy)
                    }
                    None => Ok(()),
                };
            }
        }
    }
}

impl<K: Eq + Hash + Clone> Drop for Pending<'_, K> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let mut state = self.inner.lock();
        if state.cancel(&self.key, self.queued.ticket).is_none() {
            state.release(&self.key, self.n);
        }
    }
}

#[cfg(test)]
mod tests;

/// A trial of tools/branch_check.py (#1090), never merged: clippy must report this line.
#[must_use]
pub fn trial(n: &Option<u32>) -> u32 {
    return n.unwrap_or(0);
}
