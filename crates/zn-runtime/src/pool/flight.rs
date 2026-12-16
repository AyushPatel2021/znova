//! One trial load per module bytecode, however many install it at once (single flight).
//!
//! An install first looks in the registry: the same version and bytecode already loaded needs no
//! trial. Otherwise it joins the module's flight, the trial another install of the module is
//! running, and takes that trial's outcome when the bytecode is the same; with no flight running it
//! leads one. The registry check and the flight lookup happen under one lock, and a leader enters
//! its version in the registry before it ends its flight, so an install sees either the flight or
//! the loaded version, never neither, and a second trial of the same bytecode cannot start while
//! the first one stands. A waiter waits at most until its deadline (CLAUDE.md rule 18).

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use super::Registered;
use crate::engine::Bytecode;
use crate::error::LogicError;

/// The trial loads running now, at most one per module.
#[derive(Default)]
pub(super) struct Flights {
    running: Mutex<HashMap<String, Arc<Flight>>>,
}

/// One running trial load and, once it ended, its outcome.
pub(super) struct Flight {
    version: String,
    code: Bytecode,
    outcome: Mutex<Option<Result<(), LogicError>>>,
    ended: Condvar,
}

/// What an install found when it looked.
pub(super) enum Joined<'a> {
    /// The same version and bytecode is already loaded: no trial.
    Loaded,
    /// Another install's trial of this module is running: wait for it.
    Wait(Arc<Flight>),
    /// No trial of this module runs: this install runs it and must end it.
    Lead(Lead<'a>),
}

impl Flights {
    /// Looks for `module` at `version` with `code` in `modules`, then for a running flight of the
    /// module, and otherwise starts one led by the caller.
    ///
    /// # Errors
    /// `logic.unavailable` when a lock is poisoned.
    pub(super) fn join<'a>(
        &'a self,
        modules: &RwLock<HashMap<String, Arc<Registered>>>,
        module: &str,
        version: &str,
        code: &Bytecode,
    ) -> Result<Joined<'a>, LogicError> {
        let mut running = self.running.lock().map_err(|_| super::poisoned_lock())?;
        let loaded = modules
            .read()
            .map_err(|_| super::poisoned_lock())?
            .get(module)
            .is_some_and(|r| r.version == version && r.code == *code);
        if loaded {
            return Ok(Joined::Loaded);
        }
        if let Some(flight) = running.get(module) {
            return Ok(Joined::Wait(Arc::clone(flight)));
        }
        let flight = Arc::new(Flight {
            version: version.to_owned(),
            code: code.clone(),
            outcome: Mutex::new(None),
            ended: Condvar::new(),
        });
        running.insert(module.to_owned(), Arc::clone(&flight));
        Ok(Joined::Lead(Lead {
            flights: self,
            module: module.to_owned(),
            flight,
            ended: false,
        }))
    }

    /// Installs waiting for `module`'s running trial: the holders of its flight besides the map and
    /// the leader.
    #[cfg(test)]
    pub(super) fn waiters(&self, module: &str) -> usize {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(module)
            .map_or(0, |f| Arc::strong_count(f).saturating_sub(2))
    }

    /// Trial loads running now.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl Flight {
    /// Whether this flight tries `version` with `code`, so its outcome is the waiter's too.
    pub(super) fn tries(&self, version: &str, code: &Bytecode) -> bool {
        self.version == version && self.code == *code
    }

    /// The flight's outcome once it ended; `None` when `budget` from `started` ran out first.
    pub(super) fn wait(
        &self,
        started: Instant,
        budget: Duration,
    ) -> Option<Result<(), LogicError>> {
        // A poisoned outcome is still a whole value: it is only ever replaced in one assignment.
        let mut outcome = self.outcome.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(ended) = outcome.as_ref() {
                return Some(ended.clone());
            }
            let left = budget.checked_sub(started.elapsed())?;
            if left.is_zero() {
                return None;
            }
            outcome = self
                .ended
                .wait_timeout(outcome, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// The leader's duty to end its flight: [`Lead::end`] with the trial's outcome, or, when the trial
/// panicked, its drop ends it as `logic.unavailable` so no waiter waits for nothing.
pub(super) struct Lead<'a> {
    flights: &'a Flights,
    module: String,
    flight: Arc<Flight>,
    ended: bool,
}

impl Lead<'_> {
    /// Ends the flight with `outcome` and wakes its waiters. Enter a loaded version in the registry
    /// first: an install arriving after this sees no flight.
    pub(super) fn end(mut self, outcome: Result<(), LogicError>) {
        self.finish(outcome);
    }

    fn finish(&mut self, outcome: Result<(), LogicError>) {
        self.ended = true;
        {
            // Ending must never fail: a poisoned map still holds whole entries.
            let mut running = self
                .flights
                .running
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if running
                .get(&self.module)
                .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
            {
                running.remove(&self.module);
            }
        }
        *self
            .flight
            .outcome
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        self.flight.ended.notify_all();
    }
}

impl Drop for Lead<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.finish(Err(super::unavailable(
                "the module's trial load stopped before it ended",
            )));
        }
    }
}
