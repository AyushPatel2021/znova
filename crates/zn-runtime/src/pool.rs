//! The runtime pool: one runtime per (tenant, module) on dedicated engine threads.
//!
//! Logic never runs on async reactor threads. A fixed set of engine threads owns the runtimes (they are
//! not `Send`); each (tenant, module) always lands on the same thread, chosen by hash. Installing a module
//! compiles it once to bytecode and loads it once on the caller's thread as a trial; only a version that
//! loads replaces the installed one. The next call on each thread then builds a fresh runtime from the
//! new bytecode (hot reload); calls already running finish on the old one.
//!
//! Runtimes idle longer than [`PoolConfig::idle`] are dropped, a thread holds at most
//! [`PoolConfig::max_per_thread`] (least recently used goes first), and a runtime that hit a limit is
//! never reused. Each thread queues at most [`PoolConfig::queue`] calls and refuses more as busy. A panic
//! while running a call drops that thread's runtimes and fails the call; the thread lives on.

mod config;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use config::PoolConfig;

use crate::call::{Call, Output};
use crate::engine::{Bytecode, LogicEngine, LogicInstance, Source};
use crate::error::{LogicCode, LogicError};

/// Which runtime a call needs: a module's logic for one tenant.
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

type Reply = Box<dyn FnOnce(Result<Output, LogicError>) + Send>;

enum Job {
    Call {
        key: ModuleKey,
        call: Call,
        reply: Reply,
    },
    Count(mpsc::Sender<usize>),
}

struct Registered {
    version: String,
    code: Bytecode,
}

struct Shared<E> {
    engine: E,
    config: PoolConfig,
    modules: RwLock<HashMap<ModuleKey, Arc<Registered>>>,
}

/// Engine threads and the installed modules.
pub struct Pool<E: LogicEngine> {
    shared: Arc<Shared<E>>,
    senders: Vec<SyncSender<Job>>,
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
        });
        let mut pool = Self {
            shared,
            senders: Vec::new(),
            handles: Vec::new(),
        };
        for i in 0..config.threads {
            let (tx, rx) = mpsc::sync_channel(config.queue);
            let shared = Arc::clone(&pool.shared);
            let handle = std::thread::Builder::new()
                .name(format!("zn-logic-{i}"))
                .stack_size(config.thread_stack_bytes)
                .spawn(move || worker(&shared, &rx))
                .map_err(|e| unavailable(&format!("cannot start an engine thread: {e}")))?;
            pool.senders.push(tx);
            pool.handles.push(handle);
        }
        Ok(pool)
    }

    /// Compiles, trial-loads and installs (or hot-reloads) a module for a tenant. Blocking: the trial
    /// runs the module's top-level code under the configured limits, so call it off the async reactor.
    ///
    /// # Errors
    /// `logic.load` when the source does not compile or evaluating it fails, `logic.timeout` or
    /// `logic.memory` when evaluating it exceeds the limits; the installed version, if any, stays.
    pub fn install(
        &self,
        key: ModuleKey,
        version: &str,
        source: &Source,
    ) -> Result<(), LogicError> {
        let code = self.shared.engine.compile(source)?;
        self.install_bytecode(key, version, code)
    }

    /// Trial-loads and installs bytecode this pool's engine compiled earlier.
    ///
    /// # Errors
    /// `logic.load` when another engine compiled it; otherwise as [`Pool::install`].
    pub fn install_bytecode(
        &self,
        key: ModuleKey,
        version: &str,
        code: Bytecode,
    ) -> Result<(), LogicError> {
        code.check_engine(self.shared.engine.name())?;
        drop(
            self.shared
                .engine
                .instantiate(&code, &self.shared.config.limits)?,
        );
        let registered = Arc::new(Registered {
            version: version.to_owned(),
            code,
        });
        self.shared
            .modules
            .write()
            .map_err(|_| poisoned_lock())?
            .insert(key, registered);
        Ok(())
    }

    /// Removes a module; its runtimes go on their thread's next call or idle sweep. False when it was not
    /// installed.
    ///
    /// # Errors
    /// `logic.unavailable` when the registry lock is poisoned.
    pub fn uninstall(&self, key: &ModuleKey) -> Result<bool, LogicError> {
        let mut modules = self.shared.modules.write().map_err(|_| poisoned_lock())?;
        Ok(modules.remove(key).is_some())
    }

    /// The installed version of a module.
    ///
    /// # Errors
    /// `logic.unavailable` when the registry lock is poisoned.
    pub fn version(&self, key: &ModuleKey) -> Result<Option<String>, LogicError> {
        let modules = self.shared.modules.read().map_err(|_| poisoned_lock())?;
        Ok(modules.get(key).map(|r| r.version.clone()))
    }

    /// Queues a call on the module's engine thread; `reply` runs there with the result (or here at once
    /// when the thread is busy or gone). For async callers: send the result through a oneshot channel
    /// from `reply`.
    pub fn submit(
        &self,
        key: ModuleKey,
        call: Call,
        reply: impl FnOnce(Result<Output, LogicError>) + Send + 'static,
    ) {
        let thread = self.thread_of(&key);
        let job = Job::Call {
            key,
            call,
            reply: Box::new(reply),
        };
        let Some(tx) = self.senders.get(thread) else {
            return;
        };
        // Only a `Job::Call` was sent, so only it can come back.
        match tx.try_send(job) {
            Err(TrySendError::Full(Job::Call { reply, .. })) => reply(Err(busy())),
            Err(TrySendError::Disconnected(Job::Call { reply, .. })) => reply(Err(gone())),
            Ok(()) | Err(_) => {}
        }
    }

    /// Runs a call and waits for it. Never call this from an async reactor thread; use
    /// [`Pool::submit`] there.
    ///
    /// # Errors
    /// The call's [`LogicError`], or `logic.unavailable` when the engine thread is busy or gone.
    pub fn call(&self, key: ModuleKey, call: Call) -> Result<Output, LogicError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.submit(key, call, move |result| {
            // The receiver waits below; a failed send means it is gone, so the result has no reader.
            let _ = tx.send(result);
        });
        rx.recv().unwrap_or_else(|_| Err(gone()))
    }

    /// Runtimes alive across all engine threads.
    ///
    /// # Errors
    /// `logic.unavailable` when an engine thread is busy or gone.
    pub fn loaded(&self) -> Result<usize, LogicError> {
        let mut total = 0;
        for tx in &self.senders {
            let (count_tx, count_rx) = mpsc::channel();
            tx.try_send(Job::Count(count_tx)).map_err(|e| match e {
                TrySendError::Full(_) => busy(),
                TrySendError::Disconnected(_) => gone(),
            })?;
            total += count_rx.recv().map_err(|_| gone())?;
        }
        Ok(total)
    }

    fn thread_of(&self, key: &ModuleKey) -> usize {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let threads = u64::try_from(self.senders.len().max(1)).unwrap_or(1);
        usize::try_from(hasher.finish() % threads).unwrap_or(0)
    }
}

impl<E: LogicEngine> Drop for Pool<E> {
    fn drop(&mut self) {
        // Closing the channels ends each worker loop after its queued jobs.
        self.senders.clear();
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
}

type Slots<I> = HashMap<ModuleKey, Slot<I>>;

fn worker<E: LogicEngine>(shared: &Shared<E>, rx: &Receiver<Job>) {
    let mut slots: Slots<E::Instance> = HashMap::new();
    let tick = (shared.config.idle / 4).clamp(Duration::from_millis(5), Duration::from_secs(60));
    loop {
        match rx.recv_timeout(tick) {
            Ok(Job::Call { key, call, reply }) => {
                let result =
                    catch_unwind(AssertUnwindSafe(|| run(shared, &mut slots, &key, &call)))
                        .unwrap_or_else(|_| {
                            // A runtime may be half-updated after a panic; start this thread afresh.
                            slots.clear();
                            Err(unavailable("the engine thread recovered from a panic"))
                        });
                // A panicking reply is the caller's bug; it must not take the engine thread down.
                let _ = catch_unwind(AssertUnwindSafe(|| reply(result)));
            }
            Ok(Job::Count(tx)) => {
                // The asker may have given up; then the count has no reader.
                let _ = tx.send(slots.len());
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let idle = shared.config.idle;
        slots.retain(|_, slot| slot.last_used.elapsed() < idle);
    }
}

fn run<E: LogicEngine>(
    shared: &Shared<E>,
    slots: &mut Slots<E::Instance>,
    key: &ModuleKey,
    call: &Call,
) -> Result<Output, LogicError> {
    let registered = shared
        .modules
        .read()
        .map_err(|_| poisoned_lock())?
        .get(key)
        .cloned();
    let Some(registered) = registered else {
        slots.remove(key);
        return Err(LogicError::new(
            LogicCode::NotFound,
            format!(
                "module {} is not installed for tenant {}",
                key.module, key.tenant
            ),
        ));
    };
    let current = slots
        .get(key)
        .is_some_and(|s| Arc::ptr_eq(&s.registered, &registered) && !s.instance.poisoned());
    if !current {
        slots.remove(key);
        while slots.len() >= shared.config.max_per_thread {
            let oldest = slots
                .iter()
                .min_by_key(|(_, s)| s.last_used)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => slots.remove(&k),
                None => break,
            };
        }
        let instance = shared
            .engine
            .instantiate(&registered.code, &shared.config.limits)?;
        slots.insert(
            key.clone(),
            Slot {
                registered,
                instance,
                last_used: Instant::now(),
            },
        );
    }
    let Some(slot) = slots.get_mut(key) else {
        return Err(unavailable("the runtime vanished before the call"));
    };
    slot.last_used = Instant::now();
    let result = slot.instance.call(call);
    if slot.instance.poisoned() {
        slots.remove(key);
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

fn poisoned_lock() -> LogicError {
    unavailable("the module registry lock is poisoned")
}
