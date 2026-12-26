//! The runtime pool: one runtime per (tenant, module) on dedicated engine threads.
//!
//! Logic never runs on async reactor threads. A fixed set of engine threads owns the runtimes (they are
//! not `Send`); each (tenant, module) always lands on the same thread, chosen by hash. Installing a module
//! compiles it once to bytecode and loads it once on the caller's thread as a trial; only a version that
//! loads replaces the installed one. The next call on each thread then builds a fresh runtime from the
//! new bytecode (hot reload); calls already running finish on the old one.
//!
//! A module is installed once for every tenant (docs/decisions.md 2.1 "Pool"; RT-3): the registry
//! holds one version per module, so it grows with modules, never with tenants. What tenants share
//! is only what no tenant can change: the bytecode and the verdict of its one trial load. Each
//! tenant's runtime (its heap, module-scope variables, prototype changes, memory and limits) is
//! built from that bytecode on the tenant's own thread at its first call and is never shared. An
//! install of the version and bytecode already loaded runs no trial, and installs of one module at
//! the same time share one trial ([`flight`]).
//!
//! The runtimes kept between calls are accounted by their measured memory against one budget for the
//! whole pool, [`PoolConfig::memory_budget`], and each tenant's against its share of it,
//! [`PoolConfig::tenant_memory`]; the least recently used idle runtimes go when a new or grown one
//! would pass either ([`cache`]). Runtimes idle longer than [`PoolConfig::idle`] are dropped, and a
//! runtime that hit a limit is never reused. A tenant's build that failed is refused `logic.unavailable`,
//! with no build, for a window that doubles per failure in a row up to [`PoolConfig::load_backoff`]
//! ([`failed`]). Each thread queues at most [`PoolConfig::queue`] calls and refuses more as busy. A panic
//! while running a call drops that thread's runtimes and fails the call; the thread lives on.
//!
//! A thread runs its waiting calls in turns between tenants by the run time each has used
//! ([`turns`]; docs/decisions.md 2.1 "Turns by run time"), first in first out within a tenant: a
//! tenant with one call waits behind at most the call running and calls of tenants as far behind as
//! it, never behind another tenant's backlog, so a flood of one tenant cannot make another's calls
//! expire (RT-2).
//!
//! Every call carries its caller's deadline (docs/decisions.md 2.1 "Pool"; audit 2.3, 3.4):
//!
//! - A deadline already past at submission is refused at once (`logic.late`, `ZN-L611`).
//! - One tenant holds at most [`PoolConfig::queue_per_tenant`] of a thread's queue (a
//!   [`zn_fair::Fair`] per thread, tried without waiting): one more is `logic.tenant_busy`
//!   (`ZN-L610`) at once, while other tenants' calls still queue.
//! - When the thread takes a call off its queue, a call whose caller is gone ([`Reply::closed`]) is
//!   dropped without running and without an answer, and a call whose deadline passed while it waited
//!   is answered `logic.expired` (`ZN-L609`) without running. Neither is a call: it costs no runtime.
//! - A call that runs gets the CPU deadline `min(its own, deadline - now)`.
//!
//! [`Pool::stats`] counts each outcome (rule 20).

mod cache;
mod config;
mod failed;
mod flight;
#[cfg(test)]
mod tests;
mod turns;

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use config::{LOAD_BACKOFF, MAX_LOAD_BACKOFF, PoolConfig};

use zn_fair::{Busy, Fair, Share};

use crate::call::{Call, Output};
use crate::engine::{Bytecode, LogicEngine, LogicInstance, Source};
use crate::error::{LogicCode, LogicError};
use cache::{Cache, Evicted, Reason};
use failed::Failures;
use flight::{Flights, Joined};
use turns::Turns;

/// How long past a call's deadline [`Pool::call`] still waits for its answer: a running call is cut
/// at its deadline, and the engine notices the interrupt within this.
pub const ANSWER_GRACE: Duration = Duration::from_secs(1);

/// Which runtime a call needs: a module's logic for one tenant. The module is installed for every
/// tenant at once ([`Pool::install`]); the tenant picks the runtime, its thread and its queue share.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModuleKey {
    pub tenant: i64,
    pub module: String,
}

impl ModuleKey {
    #[must_use]
    pub fn new(tenant: i64, module: impl Into<String>) -> Self {
        Self {
            tenant,
            module: module.into(),
        }
    }
}

/// Where a call's result goes. Any `FnOnce(Result<Output, LogicError>) + Send + 'static` is one
/// whose caller never goes away; an async caller implements it over its channel, so that a call
/// whose caller has gone is never run ([`Reply::closed`]).
pub trait Reply: Send + 'static {
    /// Delivers the result; runs on the engine thread, or on the submitting thread when the call is
    /// refused at once.
    fn send(self: Box<Self>, result: Result<Output, LogicError>);

    /// `true` once nobody waits for the result (the request was dropped); such a call is skipped.
    fn closed(&self) -> bool {
        false
    }

    /// Delivers the result of a call its engine thread took off the queue, with how long it waited
    /// and ran ([`Timing`], rule 20); by default [`Reply::send`], the timing dropped. A call refused
    /// at submission never gets here.
    fn send_timed(self: Box<Self>, result: Result<Output, LogicError>, timing: Timing) {
        let _ = timing;
        self.send(result);
    }

    /// Told on the engine thread when it takes the call off the queue to answer it (`at`, the same
    /// instant as [`Timing::taken`]; after [`Reply::closed`] said someone waits, before it runs); by
    /// default nothing. A caller that stops waiting before the answer still tells the call's wait
    /// from its run time with it, so a call that ran out its deadline is counted too (rule 20).
    fn taken(&self, at: Instant) {
        let _ = at;
    }
}

/// When a call's engine thread took it off the queue and how long it ran there (zero for one
/// answered `logic.expired` unrun). The submitter knows when it submitted, so its wait is
/// [`Timing::waited_since`]; the pool keeps no submission time per call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub taken: Instant,
    pub ran: Duration,
}

impl Timing {
    /// The wait from `submitted` until the thread took the call (zero if `submitted` is later).
    #[must_use]
    pub fn waited_since(&self, submitted: Instant) -> Duration {
        self.taken.saturating_duration_since(submitted)
    }
}

impl<F> Reply for F
where
    F: FnOnce(Result<Output, LogicError>) + Send + 'static,
{
    fn send(self: Box<Self>, result: Result<Output, LogicError>) {
        (*self)(result);
    }
}

/// A call waiting on its engine thread.
struct Waiting {
    key: ModuleKey,
    call: Call,
    deadline: Instant,
    reply: Box<dyn Reply>,
    /// The call's place in its tenant's share of the queue, given back when the thread takes it off
    /// the queue.
    queued: Share<i64>,
}

/// What an engine thread does next.
enum Job {
    Call(Waiting),
    Count(mpsc::Sender<usize>),
    /// Nothing came within a tick.
    Idle,
    /// The pool is closing and nothing waits.
    Closed,
}

/// What the pool did with the calls submitted to it (rule 20): counts since start, and the calls
/// waiting now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Calls waiting in every thread's queue now.
    pub queued: u64,
    /// Calls that ran (whatever their result).
    pub ran: u64,
    /// Calls dropped unrun because their caller had gone.
    pub abandoned: u64,
    /// Calls answered `logic.expired`: the deadline passed while they waited.
    pub expired: u64,
    /// Calls refused `logic.late`: the deadline had passed at submission.
    pub late: u64,
    /// Calls refused `logic.tenant_busy`: the tenant's share of the thread's queue was full.
    pub tenant_busy: u64,
    /// Calls refused `logic.unavailable` because the thread's queue was full.
    pub busy: u64,
    /// Runtimes built on the engine threads for calls, failed builds included: one per (tenant,
    /// module version) on its thread, and again after an eviction or a discard.
    pub builds: u64,
    /// Trial loads run by installs, failed ones included: one per module version and bytecode.
    pub trials: u64,
    /// Installs that ran no trial of their own: the same version and bytecode was already loaded,
    /// or another install's trial of it was running and its outcome was theirs.
    pub trials_shared: u64,
    /// Loads a caller stopped waiting for at its deadline (`logic.expired`), counted by the caller
    /// through [`Pool::load_expired`]: the wait is the caller's, the pool never sees it.
    pub loads_expired: u64,
    /// Runtimes kept between calls now, on every thread.
    pub runtimes: u64,
    /// Bytes the kept runtimes held when last measured, together; at most
    /// [`PoolConfig::memory_budget`] once the running calls' runtimes fit.
    pub runtime_bytes: u64,
    /// Kept runtimes dropped to keep the pool within [`PoolConfig::memory_budget`].
    pub evicted_memory: u64,
    /// Kept runtimes dropped to keep their tenant within [`PoolConfig::tenant_memory`].
    pub evicted_share: u64,
    /// Kept runtimes dropped after [`PoolConfig::idle`] unused.
    pub evicted_idle: u64,
    /// Kept runtimes dropped because their module was reinstalled at another version or removed.
    pub evicted_version: u64,
    /// Runtimes discarded after they hit a limit.
    pub evicted_limit: u64,
    /// Runtimes dropped when their thread recovered from a panic.
    pub evicted_panic: u64,
    /// Bytes of runtimes evicted from the budget whose engine thread has not dropped them yet: it
    /// does before its next call or within a tick, so they live at most as long as the call it is
    /// running. Real memory may pass the budget by these.
    pub runtime_bytes_unfreed: u64,
    /// Calls refused `logic.unavailable` without a build because their (tenant, module)'s last
    /// build failed within its window (docs/decisions.md 2.1 "Failed builds back off").
    pub builds_refused: u64,
}

#[derive(Default)]
struct Counters {
    ran: AtomicU64,
    abandoned: AtomicU64,
    expired: AtomicU64,
    late: AtomicU64,
    tenant_busy: AtomicU64,
    busy: AtomicU64,
    builds: AtomicU64,
    trials: AtomicU64,
    trials_shared: AtomicU64,
    loads_expired: AtomicU64,
    builds_refused: AtomicU64,
}

fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

struct Registered {
    version: String,
    code: Bytecode,
}

struct Shared<E> {
    engine: E,
    config: PoolConfig,
    /// The installed version of each module, for every tenant: as many entries as modules.
    modules: RwLock<HashMap<String, Arc<Registered>>>,
    /// The trial loads running now.
    flights: Flights,
    counters: Counters,
    /// The kept runtimes' memory, for every thread.
    cache: Cache,
}

/// Engine threads and the installed modules.
pub struct Pool<E: LogicEngine> {
    shared: Arc<Shared<E>>,
    /// Per thread: its waiting calls in turns by run time.
    lanes: Vec<Arc<Lane>>,
    /// Per thread: its queue's places, a tenant at most `queue_per_tenant` of them.
    queues: Vec<Fair<i64>>,
    handles: Vec<JoinHandle<()>>,
}

impl<E: LogicEngine> Pool<E> {
    /// Starts `config.threads` engine threads.
    ///
    /// # Errors
    /// `logic.input` for an invalid config ([`PoolConfig::validate`]); `logic.unavailable` when a thread
    /// cannot be started.
    pub fn new(engine: E, config: PoolConfig) -> Result<Self, LogicError> {
        config.validate()?;
        let shared = Arc::new(Shared {
            engine,
            config,
            modules: RwLock::new(HashMap::new()),
            flights: Flights::default(),
            counters: Counters::default(),
            cache: Cache::new(&config),
        });
        let mut pool = Self {
            shared,
            lanes: Vec::new(),
            queues: Vec::new(),
            handles: Vec::new(),
        };
        let places = u32::try_from(config.queue)
            .map_err(|_| LogicError::input("pool config: queue must fit in 32 bits"))?;
        let per_tenant = u32::try_from(config.queue_per_tenant)
            .map_err(|_| LogicError::input("pool config: queue_per_tenant out of range"))?;
        for i in 0..config.threads {
            let queue = Fair::new(places, per_tenant)
                .map_err(|e| LogicError::input(format!("pool config: {e}")))?;
            let lane = Arc::new(Lane::new(config.queue));
            let (shared, own) = (Arc::clone(&pool.shared), Arc::clone(&lane));
            let handle = std::thread::Builder::new()
                .name(format!("zn-logic-{i}"))
                .stack_size(config.thread_stack_bytes)
                .spawn(move || worker(&shared, i, &own))
                .map_err(|e| unavailable(&format!("cannot start an engine thread: {e}")))?;
            pool.lanes.push(lane);
            pool.queues.push(queue);
            pool.handles.push(handle);
        }
        Ok(pool)
    }

    /// Compiles, trial-loads and installs (or hot-reloads) a module for every tenant. Blocking: the
    /// trial runs the module's top-level code under the configured limits, so call it off the async
    /// reactor.
    ///
    /// # Errors
    /// `logic.load` when the source does not compile (or is over the compile byte limit) or
    /// evaluating it fails, `logic.timeout` or `logic.memory` when compiling or evaluating it exceeds
    /// the limits, `logic.unavailable` when every compile slot is taken; the installed version, if
    /// any, stays.
    pub fn install(&self, module: &str, version: &str, source: &Source) -> Result<(), LogicError> {
        let code = self.shared.engine.compile(source)?;
        self.install_bytecode(module, version, code)
    }

    /// Trial-loads and installs bytecode this pool's engine compiled earlier, for every tenant. The
    /// version and bytecode already installed run no trial and keep every tenant's runtime; installs
    /// of the module at the same time wait for the one trial running, at most
    /// [`Limits::load_cpu`](crate::Limits::load_cpu) plus [`ANSWER_GRACE`].
    ///
    /// # Errors
    /// `logic.load` when another engine compiled it; `logic.unavailable` when another install's trial
    /// of the module outlasted that wait; otherwise as [`Pool::install`].
    pub fn install_bytecode(
        &self,
        module: &str,
        version: &str,
        code: Bytecode,
    ) -> Result<(), LogicError> {
        code.check_engine(self.shared.engine.name())?;
        let (shared, counters) = (&self.shared, &self.shared.counters);
        let (started, budget) = (
            Instant::now(),
            shared.config.limits.load_cpu.saturating_add(ANSWER_GRACE),
        );
        loop {
            let flight = match shared
                .flights
                .join(&shared.modules, module, version, &code)?
            {
                Joined::Loaded => {
                    bump(&counters.trials_shared);
                    return Ok(());
                }
                Joined::Wait(flight) => flight,
                Joined::Lead(lead) => {
                    bump(&counters.trials);
                    let outcome = shared
                        .engine
                        .instantiate(&code, &shared.config.limits)
                        .map(drop);
                    if outcome.is_ok() {
                        let registered = Arc::new(Registered {
                            version: version.to_owned(),
                            code,
                        });
                        let mut modules = shared.modules.write().map_err(|_| poisoned_lock())?;
                        modules.insert(module.to_owned(), registered);
                    }
                    lead.end(outcome.clone());
                    return outcome;
                }
            };
            let Some(outcome) = flight.wait(started, budget) else {
                return Err(unavailable(
                    "another install's trial load of this module did not end in time",
                ));
            };
            if flight.tries(version, &code) {
                bump(&counters.trials_shared);
                return outcome;
            }
            // That trial was of other bytecode: look again.
        }
    }

    /// Removes a module for every tenant; its runtimes go on their thread's next call or idle sweep.
    /// False when it was not installed.
    ///
    /// # Errors
    /// `logic.unavailable` when the registry lock is poisoned.
    pub fn uninstall(&self, module: &str) -> Result<bool, LogicError> {
        let mut modules = self.shared.modules.write().map_err(|_| poisoned_lock())?;
        Ok(modules.remove(module).is_some())
    }

    /// The installed version of a module.
    ///
    /// # Errors
    /// `logic.unavailable` when the registry lock is poisoned.
    pub fn version(&self, module: &str) -> Result<Option<String>, LogicError> {
        let modules = self.shared.modules.read().map_err(|_| poisoned_lock())?;
        Ok(modules.get(module).map(|r| r.version.clone()))
    }

    /// Queues a call on the module's engine thread, to finish by `deadline`; `reply` runs there with
    /// the result (or here at once when the deadline has passed, the tenant's share of the queue is
    /// full, or the thread is busy or gone). For async callers: implement [`Reply`] over a oneshot
    /// channel, so a call whose caller has gone is skipped.
    pub fn submit(&self, key: ModuleKey, call: Call, deadline: Instant, reply: impl Reply) {
        let reply: Box<dyn Reply> = Box::new(reply);
        let counters = &self.shared.counters;
        if Instant::now() >= deadline {
            bump(&counters.late);
            return reply.send(Err(late()));
        }
        let thread = self.thread_of(&key);
        let (Some(lane), Some(queue)) = (self.lanes.get(thread), self.queues.get(thread)) else {
            return reply.send(Err(gone()));
        };
        let queued = match queue.try_acquire(&key.tenant, 1) {
            Ok(share) => share,
            Err(Busy::Key) => {
                bump(&counters.tenant_busy);
                return reply.send(Err(tenant_busy()));
            }
            Err(Busy::Total) => {
                bump(&counters.busy);
                return reply.send(Err(busy()));
            }
        };
        let job = Waiting {
            key,
            call,
            deadline,
            reply,
            queued,
        };
        lane.push(job);
    }

    /// Runs a call and waits for it, at most [`PoolConfig::call_deadline`] plus [`ANSWER_GRACE`] (a
    /// running call is cut at its deadline; the grace covers the engine noticing). Never call this
    /// from an async reactor thread; use [`Pool::submit`] there.
    ///
    /// # Errors
    /// The call's [`LogicError`], `logic.unavailable` when the engine thread is busy or gone,
    /// `logic.tenant_busy` or `logic.expired`.
    pub fn call(&self, key: ModuleKey, call: Call) -> Result<Output, LogicError> {
        let (tx, rx) = mpsc::sync_channel(1);
        let deadline = Instant::now() + self.shared.config.call_deadline;
        self.submit(key, call, deadline, move |result| {
            // The receiver waits below; a failed send means it is gone, so the result has no reader.
            let _ = tx.send(result);
        });
        let waited = deadline.saturating_duration_since(Instant::now()) + ANSWER_GRACE;
        match rx.recv_timeout(waited) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(expired()),
            Err(RecvTimeoutError::Disconnected) => Err(gone()),
        }
    }

    /// Runtimes alive across all engine threads; each thread counts between two calls.
    ///
    /// # Errors
    /// `logic.unavailable` when an engine thread is gone.
    pub fn loaded(&self) -> Result<usize, LogicError> {
        let mut total = 0;
        for lane in &self.lanes {
            let (count_tx, count_rx) = mpsc::channel();
            lane.count(count_tx).map_err(|()| gone())?;
            total += count_rx.recv().map_err(|_| gone())?;
        }
        Ok(total)
    }

    /// The configuration the pool runs with.
    #[must_use]
    pub fn config(&self) -> &PoolConfig {
        &self.shared.config
    }

    /// What the pool did with its calls, and the calls waiting now.
    #[must_use]
    pub fn stats(&self) -> PoolStats {
        let c = &self.shared.counters;
        let load = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let kept = self.shared.cache.stats();
        PoolStats {
            queued: self
                .queues
                .iter()
                .map(|q| u64::from(q.stats().in_use))
                .sum(),
            ran: load(&c.ran),
            abandoned: load(&c.abandoned),
            expired: load(&c.expired),
            late: load(&c.late),
            tenant_busy: load(&c.tenant_busy),
            busy: load(&c.busy),
            builds: load(&c.builds),
            trials: load(&c.trials),
            trials_shared: load(&c.trials_shared),
            loads_expired: load(&c.loads_expired),
            runtimes: kept.runtimes,
            runtime_bytes: kept.bytes,
            evicted_memory: kept.memory,
            evicted_share: kept.share,
            evicted_idle: kept.idle,
            evicted_version: kept.version,
            evicted_limit: kept.limit,
            evicted_panic: kept.panic,
            runtime_bytes_unfreed: kept.unfreed,
            builds_refused: load(&c.builds_refused),
        }
    }

    fn thread_of(&self, key: &ModuleKey) -> usize {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let threads = u64::try_from(self.lanes.len().max(1)).unwrap_or(1);
        usize::try_from(hasher.finish() % threads).unwrap_or(0)
    }

    /// Counts a load whose caller stopped waiting for it at its deadline ([`PoolStats::loads_expired`]).
    pub fn load_expired(&self) {
        bump(&self.shared.counters.loads_expired);
    }
}

impl<E: LogicEngine> Drop for Pool<E> {
    fn drop(&mut self) {
        // Closing the lanes ends each worker loop after its queued calls.
        for lane in &self.lanes {
            lane.close();
        }
        for handle in self.handles.drain(..) {
            // Workers contain their panics; a join error has nothing left to report.
            let _ = handle.join();
        }
    }
}

struct Slot<I> {
    registered: Arc<Registered>,
    instance: I,
    last_used: Instant,
    /// Its account in the cache.
    id: u64,
}

type Slots<I> = HashMap<ModuleKey, Slot<I>>;

/// How often an idle thread wakes: to drop runtimes idle too long, and runtimes another thread
/// evicted from the cache, so their memory is freed within this.
fn tick(idle: Duration) -> Duration {
    (idle / 4).clamp(Duration::from_millis(5), Duration::from_secs(1))
}

fn worker<E: LogicEngine>(shared: &Shared<E>, thread: usize, lane: &Lane) {
    // However the loop ends (closed, or a panic no catch held), the lane closes and what waits on
    // it is answered gone, so no caller waits for a thread that is not there.
    let _ending = Ending(lane);
    let mut slots: Slots<E::Instance> = HashMap::new();
    let mut failures = Failures::new();
    let tick = tick(shared.config.idle);
    let mut swept = Instant::now();
    // How long the turn just ended ran; it ends under the same lock that takes the next job.
    let mut ran = None;
    loop {
        let job = lane.next(tick, ran.take());
        drop_evicted(&mut slots, shared.cache.inbox(thread));
        match job {
            Job::Call(Waiting {
                key,
                mut call,
                deadline,
                reply,
                queued,
            }) => {
                // The turn lasts as long as the thread spends on it, a skipped call too (decisions 2.1
                // "Turns by run time").
                let started = Instant::now();
                // Off the queue: the place goes back to the tenant's share.
                drop(queued);
                let counters = &shared.counters;
                // A panicking check is the caller's bug too: its call is treated as abandoned.
                let closed = catch_unwind(AssertUnwindSafe(|| reply.closed())).unwrap_or(true);
                if closed {
                    // Nobody waits for it: never run, never answered.
                    bump(&counters.abandoned);
                } else {
                    // A panicking note is the caller's bug too; the call still runs and answers.
                    let _ = catch_unwind(AssertUnwindSafe(|| reply.taken(started)));
                    let now = Instant::now();
                    let mut timing = Timing {
                        taken: started,
                        ran: Duration::ZERO,
                    };
                    let result = if now >= deadline {
                        bump(&counters.expired);
                        Err(expired())
                    } else {
                        let own = shared.config.limits.effective_cpu(call.cpu);
                        call.cpu = Some(own.min(deadline - now));
                        bump(&counters.ran);
                        let result = catch_unwind(AssertUnwindSafe(|| {
                            run(shared, (thread, &mut slots, &mut failures), &key, &call)
                        }))
                        .unwrap_or_else(|_| {
                            // A runtime may be half-updated after a panic; start afresh.
                            for (key, slot) in slots.drain() {
                                shared.cache.forget(&key, slot.id, Reason::Panic);
                            }
                            Err(unavailable("the engine thread recovered from a panic"))
                        });
                        // One clock read more per call: the run time the caller is told.
                        timing.ran = now.elapsed();
                        result
                    };
                    // A panicking reply is the caller's bug; it must not take the thread down.
                    let _ = catch_unwind(AssertUnwindSafe(|| reply.send_timed(result, timing)));
                }
                ran = Some(started.elapsed());
            }
            Job::Count(tx) => {
                // The asker may have given up; then the count has no reader.
                let _ = tx.send(slots.len());
            }
            Job::Idle => {}
            Job::Closed => break,
        }
        if swept.elapsed() >= tick {
            swept = Instant::now();
            sweep(shared, thread, &mut slots);
            failures.prune(swept);
            lane.prune();
        }
    }
}

/// Once a tick: drops the runtimes idle too long, and re-measures the ones called since their last
/// measure (off the call path), so a runtime that grew on calls too fast to measure is accounted
/// within a tick and what no longer fits is evicted. A re-measure runs engine code: one that panics
/// drops that runtime (counted as a panic), and the thread lives on, as after a panicking call.
fn sweep<E: LogicEngine>(shared: &Shared<E>, thread: usize, slots: &mut Slots<E::Instance>) {
    let (cache, idle) = (&shared.cache, shared.config.idle);
    let mut evicted = Vec::new();
    slots.retain(|key, slot| {
        if slot.last_used.elapsed() >= idle {
            cache.forget(key, slot.id, Reason::Idle);
            return false;
        }
        let measured = catch_unwind(AssertUnwindSafe(|| slot.instance.remeasure()));
        let Ok(measured) = measured else {
            cache.forget(key, slot.id, Reason::Panic);
            return false;
        };
        let Some(bytes) = measured else {
            return true;
        };
        if slot.instance.poisoned() {
            cache.forget(key, slot.id, Reason::Limit);
            return false;
        }
        // No account left: drop it, so no runtime is kept outside the budget.
        cache
            .resize(thread, key, slot.id, bytes)
            .map(|own| evicted.extend(own))
            .is_some()
    });
    drop_evicted(slots, evicted);
}

/// Drops the runtimes the cache evicted, unless the slot already holds a newer one.
fn drop_evicted<I>(slots: &mut Slots<I>, evicted: Vec<Evicted>) {
    for (key, id) in evicted {
        if slots.get(&*key).is_some_and(|s| s.id == id) {
            slots.remove(&*key);
        }
    }
}

fn run<E: LogicEngine>(
    shared: &Shared<E>,
    (thread, slots, failures): (usize, &mut Slots<E::Instance>, &mut Failures),
    key: &ModuleKey,
    call: &Call,
) -> Result<Output, LogicError> {
    let cache = &shared.cache;
    let registered = shared
        .modules
        .read()
        .map_err(|_| poisoned_lock())?
        .get(&key.module)
        .cloned();
    let Some(registered) = registered else {
        if let Some(slot) = slots.remove(key) {
            cache.forget(key, slot.id, Reason::Version);
        }
        return Err(LogicError::new(
            LogicCode::NotFound,
            format!("module {} is not installed", key.module),
        ));
    };
    let mut current = false;
    if let Some(slot) = slots.get(key) {
        let stale = if !Arc::ptr_eq(&slot.registered, &registered) {
            Some(Reason::Version)
        } else if slot.instance.poisoned() {
            Some(Reason::Limit)
        } else {
            // False when another thread evicted it meanwhile: its account is gone already.
            current = cache.take(key, slot.id);
            None
        };
        if !current {
            let id = slot.id;
            slots.remove(key);
            if let Some(reason) = stale {
                cache.forget(key, id, reason);
            }
        }
    }
    if !current {
        // A build that failed lately is refused at once, never tried again on this thread inside
        // its window (#559).
        let now = Instant::now();
        if let Some(refused) = failures.refusal(key, &registered, now) {
            bump(&shared.counters.builds_refused);
            return Err(refused);
        }
        bump(&shared.counters.builds);
        let instance = match shared
            .engine
            .instantiate(&registered.code, &shared.config.limits)
        {
            Ok(instance) => {
                failures.built(key);
                instance
            }
            Err(e) => {
                // The window starts when the build gave up (a build past `load_cpu` took that long).
                let at = Instant::now();
                let config = &shared.config;
                let windows = (config.first_build_window, config.load_backoff);
                failures.failed(key, &registered, &e, (at, windows));
                return Err(e);
            }
        };
        let (id, own) = cache.admit(thread, key, instance.memory_held());
        drop_evicted(slots, own);
        slots.insert(
            key.clone(),
            Slot {
                registered,
                instance,
                last_used: Instant::now(),
                id,
            },
        );
    }
    let Some(slot) = slots.get_mut(key) else {
        return Err(unavailable("the runtime vanished before the call"));
    };
    slot.last_used = Instant::now();
    let result = slot.instance.call(call);
    if slot.instance.poisoned() {
        let id = slot.id;
        slots.remove(key);
        cache.forget(key, id, Reason::Limit);
    } else {
        let (id, bytes) = (slot.id, slot.instance.memory_held());
        match cache.release(thread, key, id, bytes) {
            Some(own) => drop_evicted(slots, own),
            // No account (never expected): drop it, so no runtime is kept outside the budget.
            None => drop(slots.remove(key)),
        }
    }
    result
}

fn unavailable(message: &str) -> LogicError {
    LogicError::new(LogicCode::Unavailable, message)
}

fn busy() -> LogicError {
    unavailable("the engine thread is busy: its queue is full")
}

fn gone() -> LogicError {
    unavailable("the engine thread is gone")
}

fn late() -> LogicError {
    LogicError::new(
        LogicCode::Late,
        "the call's deadline had passed when it was submitted",
    )
}

fn tenant_busy() -> LogicError {
    LogicError::new(
        LogicCode::TenantBusy,
        "the tenant's calls queued on this engine thread are at their cap",
    )
}

fn expired() -> LogicError {
    LogicError::new(
        LogicCode::Expired,
        "the call's deadline passed while it waited for its engine thread",
    )
}

fn poisoned_lock() -> LogicError {
    unavailable("the module registry lock is poisoned")
}

/// One engine thread's waiting work: its calls in turns by run time ([`Turns`]), the counts asked of
/// it, and whether the pool is closing. The lock guards plain data only: no reply, engine or caller
/// code runs under it.
struct Lane {
    state: Mutex<LaneState>,
    wake: Condvar,
}

struct LaneState {
    turns: Turns<Waiting>,
    counts: VecDeque<mpsc::Sender<usize>>,
    closed: bool,
}

impl Lane {
    /// A lane for a thread of `queue` places (the most debts of run time it keeps).
    fn new(queue: usize) -> Self {
        Self {
            state: Mutex::new(LaneState {
                turns: Turns::new(queue),
                counts: VecDeque::new(),
                closed: false,
            }),
            wake: Condvar::new(),
        }
    }

    /// The state; a panic elsewhere while holding it left plain data, still usable.
    fn lock(&self) -> MutexGuard<'_, LaneState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues a call for its tenant's turn, or answers it `logic.unavailable` (gone) when the pool
    /// is closing, outside the lock.
    fn push(&self, job: Waiting) {
        let mut state = self.lock();
        if state.closed {
            drop(state);
            return job.reply.send(Err(gone()));
        }
        state.turns.push(job.key.tenant, job);
        drop(state);
        self.wake.notify_one();
    }

    /// Asks the thread for its count of runtimes, answered between two calls.
    fn count(&self, tx: mpsc::Sender<usize>) -> Result<(), ()> {
        let mut state = self.lock();
        if state.closed {
            return Err(());
        }
        state.counts.push_back(tx);
        drop(state);
        self.wake.notify_one();
        Ok(())
    }

    /// Ends the turn that ran for `ran`, if one did, then gives the thread's next job, waiting at
    /// most `tick` for one: a count asked, else the next turn's call; once closing, the calls still
    /// queued and then [`Job::Closed`]. A whole tick with nothing to do forgives every tenant's debt
    /// of run time.
    fn next(&self, tick: Duration, ran: Option<Duration>) -> Job {
        let mut state = self.lock();
        if let Some(ran) = ran {
            state.turns.done(ran);
        }
        let (mut state, waited) = if Self::ready(&state) {
            (state, false)
        } else {
            let (state, waited) = self
                .wake
                .wait_timeout(state, tick)
                .unwrap_or_else(PoisonError::into_inner);
            (state, waited.timed_out())
        };
        if let Some(tx) = state.counts.pop_front() {
            return Job::Count(tx);
        }
        if let Some((_, job)) = state.turns.take() {
            return Job::Call(job);
        }
        if state.closed {
            return Job::Closed;
        }
        if waited {
            state.turns.forgive();
        }
        Job::Idle
    }

    fn ready(state: &LaneState) -> bool {
        state.closed || !state.counts.is_empty() || state.turns.len() > 0
    }

    /// Drops the debts of run time the turns have passed (once a tick).
    fn prune(&self) {
        self.lock().turns.prune();
    }

    /// Refuses new calls; the thread runs the queued ones and ends.
    fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_all();
    }

    /// Closes the lane for a thread that has ended: every call still queued is answered gone and every
    /// count asked is dropped (its asker reads gone), outside the lock. A reply that panics is the
    /// caller's bug and stops nothing here.
    fn abandon(&self) {
        let (calls, counts) = {
            let mut state = self.lock();
            state.closed = true;
            (state.turns.drain(), std::mem::take(&mut state.counts))
        };
        drop(counts);
        for Waiting { reply, queued, .. } in calls {
            // The place goes back before the answer, so a caller woken by it finds it free.
            drop(queued);
            let _ = catch_unwind(AssertUnwindSafe(|| reply.send(Err(gone()))));
        }
    }
}

/// Abandons its lane when the engine thread's loop ends, by return or by panic.
struct Ending<'a>(&'a Lane);

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        self.0.abandon();
    }
}
