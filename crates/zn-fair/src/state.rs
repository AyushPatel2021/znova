//! The bookkeeping behind [`crate::Fair`], synchronous and guarded by one mutex: free permits, what
//! each key holds, each key's queue of waiters, and the order in which permits are handed out.
//!
//! Hand-out order: every key whose first waiter fits under the key's cap is listed in `ready` by
//! that waiter's ticket (taken in arrival order). Permits go to the oldest listed waiter while the
//! free permits cover it, and stop at the first one they do not cover (first come, first served on
//! the total, so a large request is never starved by small ones behind it). A key at its cap is
//! simply not listed, so its waiters hold up no other key. Within one key, grows of shares already
//! held go before new acquires (they finish sooner and free more), each group in arrival order.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Notify;

use crate::{Busy, FairError, FairStats};

/// How a waiter learns that its permits were granted. `granted` is written under the state's mutex
/// and read either under it or (as a shortcut) before waiting.
#[derive(Debug, Default)]
pub(crate) struct Signal {
    granted: AtomicBool,
    pub(crate) notify: Notify,
}

impl Signal {
    pub(crate) fn granted(&self) -> bool {
        self.granted.load(Ordering::Acquire)
    }

    fn grant(&self) {
        self.granted.store(true, Ordering::Release);
        // Stores a wake-up when nobody waits yet, so a grant is never lost.
        self.notify.notify_one();
    }
}

/// One waiter in its key's queue.
#[derive(Debug)]
struct Slot {
    ticket: u64,
    n: u32,
    /// More permits for a share already held: queued before the key's new acquires.
    grow: bool,
    signal: Arc<Signal>,
}

/// What one key holds and waits for. Present only while `held > 0` or a waiter is queued.
#[derive(Debug, Default)]
struct Entry {
    held: u32,
    queue: VecDeque<Slot>,
    /// The ticket under which this key is listed in `State::ready`, when it is.
    listed: Option<u64>,
}

/// A queued waiter: its ticket and the signal it waits on.
#[derive(Debug)]
pub(crate) struct Queued {
    pub(crate) ticket: u64,
    pub(crate) signal: Arc<Signal>,
}

#[derive(Debug)]
pub(crate) struct State<K> {
    total: u32,
    per_key: u32,
    free: u32,
    keys: HashMap<K, Entry>,
    /// Keys whose first waiter fits the key's cap, by that waiter's ticket.
    ready: BTreeMap<u64, K>,
    next_ticket: u64,
    waiters: usize,
    busy_total: u64,
    busy_key: u64,
}

impl<K: Eq + Hash + Clone> State<K> {
    pub(crate) fn new(total: u32, per_key: u32) -> Result<Self, FairError> {
        if total == 0 {
            return Err(FairError::NoPermits);
        }
        if per_key == 0 || per_key > total {
            return Err(FairError::PerKey { per_key, total });
        }
        Ok(Self {
            total,
            per_key,
            free: total,
            keys: HashMap::new(),
            ready: BTreeMap::new(),
            next_ticket: 0,
            waiters: 0,
            busy_total: 0,
            busy_key: 0,
        })
    }

    /// Queues a waiter for `n` permits of `key` (`n` at least 1 and at most the key's cap, checked by
    /// the caller) and hands out what can be handed out; the waiter may be granted at once.
    pub(crate) fn enqueue(&mut self, key: &K, n: u32, grow: bool) -> Queued {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        let signal = Arc::new(Signal::default());
        let entry = self.keys.entry(key.clone()).or_default();
        let slot = Slot {
            ticket,
            n,
            grow,
            signal: signal.clone(),
        };
        if grow {
            let at = entry
                .queue
                .iter()
                .position(|s| !s.grow)
                .unwrap_or(entry.queue.len());
            entry.queue.insert(at, slot);
        } else {
            entry.queue.push_back(slot);
        }
        self.waiters += 1;
        self.relist(key);
        self.dispatch();
        Queued { ticket, signal }
    }

    /// Takes waiter `ticket` of `key` out of its queue: which bound held it, or `None` when it is no
    /// longer queued (its permits were granted).
    pub(crate) fn cancel(&mut self, key: &K, ticket: u64) -> Option<Busy> {
        let entry = self.keys.get_mut(key)?;
        let at = entry.queue.iter().position(|s| s.ticket == ticket)?;
        // Its key's bound held it when what the key holds plus every waiter of the key up to and
        // including this one passes the cap; otherwise it waited for the total.
        let wanted: u64 = entry
            .queue
            .iter()
            .take(at + 1)
            .map(|s| u64::from(s.n))
            .sum();
        let busy = if u64::from(entry.held) + wanted <= u64::from(self.per_key) {
            Busy::Total
        } else {
            Busy::Key
        };
        entry.queue.remove(at);
        self.waiters -= 1;
        self.relist(key);
        self.tidy(key);
        self.dispatch();
        Some(busy)
    }

    /// Gives back `n` permits `key` held and hands them on.
    pub(crate) fn release(&mut self, key: &K, n: u32) {
        if n == 0 {
            return;
        }
        if let Some(entry) = self.keys.get_mut(key) {
            let n = n.min(entry.held);
            entry.held -= n;
            self.free += n;
        }
        self.relist(key);
        self.tidy(key);
        self.dispatch();
    }

    /// Counts a refusal by the bound that made it.
    pub(crate) fn refused(&mut self, busy: Busy) {
        match busy {
            Busy::Total => self.busy_total += 1,
            Busy::Key => self.busy_key += 1,
        }
    }

    pub(crate) fn stats(&self) -> FairStats {
        FairStats {
            total: self.total,
            per_key: self.per_key,
            in_use: self.total - self.free,
            waiters: self.waiters,
            keys: self.keys.len(),
            busy_total: self.busy_total,
            busy_key: self.busy_key,
        }
    }

    /// Lists `key` in `ready` under its first waiter when that waiter fits the key's cap, else not.
    fn relist(&mut self, key: &K) {
        let Some(entry) = self.keys.get_mut(key) else {
            return;
        };
        if let Some(t) = entry.listed.take() {
            self.ready.remove(&t);
        }
        if let Some(first) = entry.queue.front()
            && u64::from(entry.held) + u64::from(first.n) <= u64::from(self.per_key)
        {
            self.ready.insert(first.ticket, key.clone());
            entry.listed = Some(first.ticket);
        }
    }

    /// Forgets `key` once it holds nothing and nobody waits for it.
    fn tidy(&mut self, key: &K) {
        if self
            .keys
            .get(key)
            .is_some_and(|e| e.held == 0 && e.queue.is_empty())
        {
            self.keys.remove(key);
        }
    }

    /// Grants the oldest listed waiter while the free permits cover it.
    fn dispatch(&mut self) {
        while let Some((&ticket, key)) = self.ready.first_key_value() {
            let key = key.clone();
            let first = self
                .keys
                .get(&key)
                .and_then(|e| e.queue.front())
                .filter(|s| s.ticket == ticket)
                .map(|s| s.n);
            let Some(n) = first else {
                // Never listed without being first in its queue; drop a stale listing all the same.
                self.ready.remove(&ticket);
                continue;
            };
            if n > self.free {
                return;
            }
            self.ready.remove(&ticket);
            let Some(entry) = self.keys.get_mut(&key) else {
                continue;
            };
            entry.listed = None;
            if let Some(slot) = entry.queue.pop_front() {
                self.free -= slot.n;
                entry.held += slot.n;
                self.waiters -= 1;
                slot.signal.grant();
            }
            self.relist(&key);
        }
    }
}
