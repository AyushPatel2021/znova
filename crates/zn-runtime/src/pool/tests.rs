//! Pool behaviour that needs a scripted engine: a panic inside a call, calls held on their thread
//! behind a gate (deadlines, abandoned callers, the tenant's share of the queue), the CPU
//! deadline a call is given, and trial loads held behind a gate (one trial per module bytecode,
//! shared by installs at the same time; runtimes counted per tenant).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Barrier, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::json;

use super::{ModuleKey, Pool, PoolConfig, PoolStats, Reply, Timing};
use crate::batch::Batch;
use crate::call::{Call, Expect, Limits, Output};
use crate::engine::{Bytecode, LogicEngine, LogicInstance, Source};
use crate::error::{LogicCode, LogicError};

/// Holds the `wait` function until opened.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    fn pass(&self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        while !*open {
            open = self
                .opened
                .wait(open)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn open(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.opened.notify_all();
    }
}

/// What the scripted runtimes saw: calls started, and the CPU deadline of each; and what the
/// engine saw: runtimes it started to build, trial loads included.
#[derive(Default)]
struct Seen {
    calls: AtomicUsize,
    cpu: Mutex<Vec<Option<Duration>>>,
    gate: Gate,
    built: AtomicUsize,
    /// Holds the build of bytecode compiled from a file whose name holds `slow`.
    build_gate: Gate,
    /// The numbers `mark` calls were given, in the order they ran.
    marks: Mutex<Vec<u64>>,
}

impl Seen {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn cpu(&self) -> Vec<Option<Duration>> {
        self.cpu
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Waits until `n` calls have started.
    fn started(&self, n: usize) {
        let until = Instant::now() + Duration::from_secs(10);
        while self.calls() < n {
            assert!(Instant::now() < until, "{n} calls never started");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// An engine whose `panic` function panics, whose `wait` function blocks until the gate opens, and
/// whose other functions return 1. Every call it starts is counted, and so is every runtime it
/// builds. Building from a file named with `slow` waits for the build gate first; one named with
/// `throws` then fails as `logic.load`, one named with `panics` panics, and one named with
/// `fails_later` fails as `logic.timeout` on every build but the engine's first (its trial).
#[derive(Default)]
struct Scripted {
    seen: Arc<Seen>,
}

struct ScriptedInstance {
    seen: Arc<Seen>,
    /// What it reports holding: the module's text as a number of bytes (0 when not a number),
    /// plus what its `grow` calls added.
    bytes: usize,
    /// What its `creep` calls added, unseen until a re-measure (a growth too fast to measure).
    creep: usize,
    /// A call ran since the last re-measure.
    unmeasured: bool,
    /// Its next re-measure panics (set by a `panic_later` call).
    panic_later: bool,
    poisoned: bool,
}

impl LogicEngine for Scripted {
    type Instance = ScriptedInstance;

    fn name(&self) -> &'static str {
        "scripted"
    }

    fn compile(&self, source: &Source) -> Result<Bytecode, LogicError> {
        Ok(Bytecode::new(
            "scripted",
            &source.file,
            source.text.clone().into_bytes(),
        ))
    }

    fn instantiate(
        &self,
        code: &Bytecode,
        _limits: &Limits,
    ) -> Result<ScriptedInstance, LogicError> {
        let before = self.seen.built.fetch_add(1, Ordering::SeqCst);
        let file = code.file();
        if file.contains("slow") {
            self.seen.build_gate.pass();
        }
        assert!(!file.contains("panics"), "scripted panic in a build");
        if file.contains("throws") {
            return Err(LogicError::new(LogicCode::Load, "scripted top-level throw"));
        }
        if file.contains("fails_later") && before > 0 {
            return Err(LogicError::new(
                LogicCode::Timeout,
                "scripted build past load_cpu",
            ));
        }
        let bytes = std::str::from_utf8(code.bytes())
            .ok()
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        Ok(ScriptedInstance {
            seen: Arc::clone(&self.seen),
            bytes,
            creep: 0,
            unmeasured: false,
            panic_later: false,
            poisoned: false,
        })
    }
}

impl LogicInstance for ScriptedInstance {
    fn call(&mut self, call: &Call) -> Result<Output, LogicError> {
        self.seen.calls.fetch_add(1, Ordering::SeqCst);
        self.seen
            .cpu
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call.cpu);
        assert!(call.function != "panic", "scripted panic");
        if call.function == "wait" {
            self.seen.gate.pass();
        }
        self.unmeasured = true;
        let more = call.params.as_u64().and_then(|n| usize::try_from(n).ok());
        if call.function == "grow" {
            self.bytes += more.unwrap_or(0);
        }
        if call.function == "creep" {
            self.creep += more.unwrap_or(0);
        }
        if call.function == "panic_later" {
            self.panic_later = true;
        }
        if call.function == "mark" {
            let mark = call.params.as_u64().unwrap_or(0);
            self.seen
                .marks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(mark);
        }
        if call.function == "poison" {
            self.poisoned = true;
            return Err(LogicError::new(LogicCode::Memory, "scripted out of memory"));
        }
        Ok(Output::Json(json!(1)))
    }

    fn exports(&self) -> Vec<String> {
        vec!["ok".into(), "panic".into(), "wait".into()]
    }

    fn memory_used(&self) -> usize {
        self.bytes
    }

    fn poisoned(&self) -> bool {
        self.poisoned
    }

    fn memory_held(&self) -> usize {
        self.bytes
    }

    fn remeasure(&mut self) -> Option<usize> {
        assert!(!self.panic_later, "scripted panic in a re-measure");
        if !std::mem::take(&mut self.unmeasured) {
            return None;
        }
        self.bytes += std::mem::take(&mut self.creep);
        Some(self.bytes)
    }
}

fn config() -> PoolConfig {
    PoolConfig {
        threads: 1,
        idle: Duration::from_secs(600),
        memory_budget: 1 << 30,
        tenant_memory: 1 << 30,
        ..PoolConfig::default()
    }
}

fn call(function: &str) -> Call {
    Call::new(function, Batch::new(0), Expect::Json)
}

/// A pool of one thread with `config`, and module `m` installed (for every tenant).
fn pool(config: PoolConfig) -> (Pool<Scripted>, Arc<Seen>) {
    let engine = Scripted::default();
    let seen = Arc::clone(&engine.seen);
    let pool = Pool::new(engine, config).expect("pool");
    pool.install("m", "1", &Source::new("m.js", ""))
        .expect("install");
    (pool, seen)
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

/// Submits `function` for `tenant`; the answer arrives on the receiver.
fn submit(
    pool: &Pool<Scripted>,
    tenant: i64,
    function: &str,
    deadline: Instant,
) -> Receiver<Result<Output, LogicError>> {
    let (tx, rx) = mpsc::channel();
    pool.submit(
        ModuleKey::new(tenant, "m"),
        call(function),
        deadline,
        move |r| {
            // The test may have stopped listening; nothing to do then.
            let _ = tx.send(r);
        },
    );
    rx
}

/// Holds the pool's one thread in `wait` until the gate opens.
fn hold(pool: &Pool<Scripted>, seen: &Seen) -> Receiver<Result<Output, LogicError>> {
    let before = seen.calls();
    let held = submit(pool, 1, "wait", later());
    seen.started(before + 1);
    held
}

fn code(rx: &Receiver<Result<Output, LogicError>>) -> Option<LogicCode> {
    rx.recv_timeout(Duration::from_secs(10))
        .expect("answered")
        .err()
        .map(|e| e.code)
}

/// A reply whose caller has gone once `gone` is set.
struct Abandoned {
    gone: Arc<AtomicBool>,
    answered: Arc<AtomicUsize>,
}

impl Reply for Abandoned {
    fn send(self: Box<Self>, _result: Result<Output, LogicError>) {
        self.answered.fetch_add(1, Ordering::SeqCst);
    }

    fn closed(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }
}

#[test]
fn a_panic_in_a_call_fails_that_call_and_the_thread_lives_on() {
    let (pool, _) = pool(config());
    let key = ModuleKey::new(1, "m");
    assert_eq!(
        pool.call(key.clone(), call("ok")),
        Ok(Output::Json(json!(1)))
    );
    assert_eq!(pool.loaded(), Ok(1));
    let err = pool.call(key.clone(), call("panic")).expect_err("panicked");
    assert_eq!(err.code, LogicCode::Unavailable);
    assert!(err.message.contains("panic"), "{}", err.message);
    assert_eq!(pool.loaded(), Ok(0), "the thread dropped its runtimes");
    let stats = pool.stats();
    assert_eq!(
        (stats.evicted_panic, stats.runtimes, stats.runtime_bytes),
        (1, 0, 0)
    );
    assert_eq!(pool.call(key, call("ok")), Ok(Output::Json(json!(1))));
}

#[test]
fn bytecode_of_another_engine_is_refused() {
    let pool = Pool::new(Scripted::default(), config()).expect("pool");
    let foreign = Bytecode::new("other", "m.js", vec![]);
    let err = pool
        .install_bytecode("m", "1", foreign)
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(LogicCode::Load));
}

#[test]
fn calls_whose_callers_are_gone_never_start() {
    let (pool, seen) = pool(config());
    let held = hold(&pool, &seen);
    let gone = Arc::new(AtomicBool::new(false));
    let answered = Arc::new(AtomicUsize::new(0));
    for _ in 0..5 {
        let reply = Abandoned {
            gone: Arc::clone(&gone),
            answered: Arc::clone(&answered),
        };
        pool.submit(ModuleKey::new(1, "m"), call("ok"), later(), reply);
    }
    assert_eq!(pool.stats().queued, 5);
    // Every request is dropped while its call still waits.
    gone.store(true, Ordering::SeqCst);
    seen.gate.open();
    assert_eq!(code(&held), None);
    // One call after them flushes the queue.
    assert_eq!(code(&submit(&pool, 1, "ok", later())), None);
    assert_eq!(seen.calls(), 2, "only the held call and the last one ran");
    assert_eq!(answered.load(Ordering::SeqCst), 0, "nobody to answer");
    let stats = pool.stats();
    assert_eq!(
        (stats.abandoned, stats.ran, stats.queued),
        (5, 2, 0),
        "{stats:?}"
    );
}

#[test]
fn a_call_whose_deadline_passes_in_the_queue_is_skipped() {
    let (pool, seen) = pool(config());
    let held = hold(&pool, &seen);
    // A wide margin: a slow submit must not turn the queued expiry into `Late`.
    let soon = submit(&pool, 1, "ok", Instant::now() + Duration::from_millis(300));
    let in_time = submit(&pool, 1, "ok", later());
    std::thread::sleep(Duration::from_millis(600));
    seen.gate.open();
    assert_eq!(code(&held), None);
    assert_eq!(code(&soon), Some(LogicCode::Expired));
    assert_eq!(code(&in_time), None);
    assert_eq!(seen.calls(), 2, "the expired call never started");
    let stats = pool.stats();
    assert_eq!((stats.expired, stats.ran), (1, 2), "{stats:?}");
}

#[test]
fn a_deadline_already_past_is_refused_at_submission() {
    let (pool, seen) = pool(config());
    let late = submit(&pool, 1, "ok", Instant::now());
    assert_eq!(
        late.try_recv().ok().and_then(Result::err).map(|e| e.code),
        Some(LogicCode::Late),
        "answered at once, on the submitting thread"
    );
    assert_eq!(seen.calls(), 0);
    assert_eq!(pool.stats().late, 1);
}

#[test]
fn a_tenant_queues_at_most_its_share_and_others_still_queue() {
    let (pool, seen) = pool(PoolConfig {
        queue: 8,
        queue_per_tenant: 2,
        ..config()
    });
    let held = hold(&pool, &seen);
    // At the cap: two calls of tenant 1 wait.
    let first = submit(&pool, 1, "ok", later());
    let second = submit(&pool, 1, "ok", later());
    assert!(first.try_recv().is_err() && second.try_recv().is_err());
    // One above: refused at once.
    let third = submit(&pool, 1, "ok", later());
    assert_eq!(
        third.try_recv().ok().and_then(Result::err).map(|e| e.code),
        Some(LogicCode::TenantBusy)
    );
    // Another tenant's call on the same thread still queues, and runs.
    let other = submit(&pool, 2, "ok", later());
    assert!(other.try_recv().is_err());
    assert_eq!(pool.stats().queued, 3);
    seen.gate.open();
    for rx in [&held, &first, &second, &other] {
        assert_eq!(code(rx), None);
    }
    let stats = pool.stats();
    assert_eq!(
        stats,
        PoolStats {
            queued: 0,
            ran: 4,
            tenant_busy: 1,
            builds: 2,
            trials: 1,
            runtimes: 2,
            runtime_bytes: 2 * (64 << 10),
            ..PoolStats::default()
        }
    );
    // Its places came back: tenant 1 queues again.
    assert_eq!(code(&submit(&pool, 1, "ok", later())), None);
}

#[test]
fn a_call_runs_with_at_most_the_time_left_to_its_deadline() {
    // A CPU limit of 20 s and a deadline 10 s away: the cut is at most 10 s and never the call's own
    // limit, with seconds of room for a stalled runner between the submission and the run.
    let roomy = PoolConfig {
        limits: Limits {
            cpu: Duration::from_secs(20),
            ..config().limits
        },
        ..config()
    };
    let own = roomy.limits.cpu;
    let (pool, seen) = pool(roomy);
    assert_eq!(code(&submit(&pool, 1, "ok", later())), None);
    let left = Duration::from_secs(10);
    let near = Instant::now() + left;
    assert_eq!(code(&submit(&pool, 1, "ok", near)), None);
    let asked = pool
        .config()
        .limits
        .max_cpu
        .saturating_add(Duration::from_secs(1));
    let (tx, rx) = mpsc::channel();
    pool.submit(
        ModuleKey::new(1, "m"),
        call("ok").cpu(asked),
        Instant::now() + Duration::from_secs(3600),
        move |r| {
            let _ = tx.send(r);
        },
    );
    assert_eq!(code(&rx), None);
    let cpu = seen.cpu();
    assert_eq!(cpu.first(), Some(&Some(own)), "far deadline: its own limit");
    let cut = cpu.get(1).copied().flatten().expect("a deadline");
    assert!(cut <= left && cut > Duration::ZERO && cut < own, "{cut:?}");
    assert_eq!(
        cpu.get(2),
        Some(&Some(pool.config().limits.max_cpu)),
        "never above max_cpu"
    );
}

/// A reply whose `closed` panics: a broken caller.
struct PanickyCheck;

impl Reply for PanickyCheck {
    fn send(self: Box<Self>, _result: Result<Output, LogicError>) {}

    fn closed(&self) -> bool {
        panic!("a broken reply check, on purpose")
    }
}

#[test]
fn a_reply_whose_check_panics_is_skipped_and_the_thread_lives_on() {
    let (pool, seen) = pool(config());
    pool.submit(ModuleKey::new(1, "m"), call("ok"), later(), PanickyCheck);
    // The same thread answers the next call: it survived, and the broken one never ran.
    assert_eq!(code(&submit(&pool, 1, "ok", later())), None);
    assert_eq!(seen.calls(), 1, "only the second call ran");
    assert_eq!(pool.stats().abandoned, 1);
}

#[test]
fn a_blocking_call_stops_waiting_at_its_deadline_plus_the_grace() {
    let (pool, seen) = pool(PoolConfig {
        call_deadline: Duration::from_millis(50),
        ..config()
    });
    let held = hold(&pool, &seen);
    // The only thread is held past the deadline: the caller gives up with `logic.expired` instead
    // of waiting for the thread. A watchdog opens the gate only if the call hangs.
    let returned = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let (returned, seen) = (Arc::clone(&returned), Arc::clone(&seen));
        std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_mins(1);
            while !returned.load(Ordering::SeqCst) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            let hung = !returned.load(Ordering::SeqCst);
            seen.gate.open();
            hung
        })
    };
    let result = pool.call(ModuleKey::new(2, "m"), call("ok"));
    returned.store(true, Ordering::SeqCst);
    assert_eq!(result.map_err(|e| e.code), Err(LogicCode::Expired));
    assert_eq!(
        watchdog.join().ok(),
        Some(false),
        "answered before the gate opened"
    );
    assert_eq!(code(&held), None);
}

// ── One trial per module bytecode, one runtime per tenant (RT-3) ──

/// A pool of one thread with nothing installed.
fn bare(config: PoolConfig) -> (Arc<Pool<Scripted>>, Arc<Seen>) {
    let engine = Scripted::default();
    let seen = Arc::clone(&engine.seen);
    (Arc::new(Pool::new(engine, config).expect("pool")), seen)
}

fn compiled(pool: &Pool<Scripted>, file: &str) -> Bytecode {
    pool.shared
        .engine
        .compile(&Source::new(file, ""))
        .expect("compile")
}

/// Waits until the engine has started `n` builds.
fn builds_started(seen: &Seen, n: usize) {
    let until = Instant::now() + Duration::from_secs(10);
    while seen.built.load(Ordering::SeqCst) < n {
        assert!(Instant::now() < until, "{n} builds never started");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// `n` threads install `code` as version 1 of `m` at once while its trial is held, then the trial
/// gate opens; every outcome.
fn install_at_once(
    pool: &Arc<Pool<Scripted>>,
    seen: &Seen,
    code: &Bytecode,
    n: usize,
) -> Vec<Option<LogicCode>> {
    let start = Arc::new(Barrier::new(n));
    let installs: Vec<_> = (0..n)
        .map(|_| {
            let (pool, code, start) = (Arc::clone(pool), code.clone(), Arc::clone(&start));
            std::thread::spawn(move || {
                start.wait();
                pool.install_bytecode("m", "1", code).err().map(|e| e.code)
            })
        })
        .collect();
    // The first install to arrive leads the trial, held at the gate; the gate opens only once every
    // other one waits on that flight. Opened earlier, a slow thread could arrive after a failed trial
    // ended and run its own (a failure is not kept), which the counts below would read as a second
    // trial (seen once on a loaded runner).
    builds_started(seen, 1);
    let until = Instant::now() + Duration::from_secs(10);
    while pool.shared.flights.waiters("m") < n - 1 {
        assert!(
            Instant::now() < until,
            "the installs never all joined the flight"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    seen.build_gate.open();
    installs
        .into_iter()
        .map(|t| t.join().expect("no panic"))
        .collect()
}

#[test]
fn installs_at_the_same_time_share_one_trial_and_tenants_share_no_runtime() {
    let (pool, seen) = bare(config());
    let code = compiled(&pool, "slow.js");
    let outcomes = install_at_once(&pool, &seen, &code, 8);
    assert_eq!(outcomes, vec![None; 8]);
    let stats = pool.stats();
    assert_eq!((stats.trials, stats.trials_shared), (1, 7), "{stats:?}");
    assert_eq!(pool.shared.flights.len(), 0, "the flight ended");
    // Five tenants call: a runtime each, built on their thread, and no trial more.
    for tenant in 1..=5 {
        assert_eq!(code_of(&pool, tenant), None);
    }
    let stats = pool.stats();
    assert_eq!((stats.trials, stats.builds), (1, 5), "{stats:?}");
    assert_eq!(
        seen.built.load(Ordering::SeqCst),
        6,
        "one trial, five runtimes"
    );
    assert_eq!(pool.loaded(), Ok(5), "every runtime fits the budget");
    assert_eq!(pool.stats().runtimes, 5);
}

fn code_of(pool: &Pool<Scripted>, tenant: i64) -> Option<LogicCode> {
    code(&submit(pool, tenant, "ok", later()))
}

#[test]
fn a_failed_trial_is_every_waiters_outcome_and_installs_nothing() {
    let (pool, seen) = bare(config());
    let code = compiled(&pool, "slow-throws.js");
    let outcomes = install_at_once(&pool, &seen, &code, 4);
    assert_eq!(outcomes, vec![Some(LogicCode::Load); 4]);
    let stats = pool.stats();
    assert_eq!((stats.trials, stats.trials_shared), (1, 3), "{stats:?}");
    assert_eq!(pool.version("m"), Ok(None));
    // A failure is not kept: the next install tries again.
    let again = pool.install_bytecode("m", "1", code).err().map(|e| e.code);
    assert_eq!(again, Some(LogicCode::Load));
    assert_eq!(pool.stats().trials, 2);
}

#[test]
fn installing_the_loaded_version_again_runs_no_trial_and_keeps_every_runtime() {
    let (pool, seen) = bare(config());
    let code = compiled(&pool, "m.js");
    pool.install_bytecode("m", "1", code.clone())
        .expect("install");
    assert_eq!(code_of(&pool, 1), None);
    pool.install_bytecode("m", "1", code).expect("again");
    assert_eq!(code_of(&pool, 1), None);
    let stats = pool.stats();
    assert_eq!(
        (stats.trials, stats.trials_shared, stats.builds),
        (1, 1, 1),
        "{stats:?}"
    );
    // Other bytecode under the same version is a reload: a trial, then a fresh runtime.
    let other = compiled(&pool, "other.js");
    pool.install_bytecode("m", "1", other).expect("reload");
    assert_eq!(code_of(&pool, 1), None);
    let stats = pool.stats();
    assert_eq!((stats.trials, stats.builds), (2, 2), "{stats:?}");
    assert_eq!(seen.built.load(Ordering::SeqCst), 4);
}

#[test]
fn a_tenants_concurrent_first_calls_build_one_runtime() {
    let (pool, seen) = pool(config());
    // Tenant 2 holds the one thread while tenant 1's first calls queue behind it.
    let before = seen.calls();
    let held = submit(&pool, 2, "wait", later());
    seen.started(before + 1);
    let first: Vec<_> = (0..16).map(|_| submit(&pool, 1, "ok", later())).collect();
    seen.gate.open();
    assert_eq!(code(&held), None);
    for rx in &first {
        assert_eq!(code(rx), None);
    }
    let stats = pool.stats();
    assert_eq!(
        (stats.ran, stats.builds, stats.trials),
        (17, 2, 1),
        "{stats:?}"
    );
}

#[test]
fn the_registry_holds_one_entry_per_module_whatever_the_tenants() {
    // Runtimes of 8 MiB in a budget of 64 MiB: eight are kept, whatever the tenants.
    let (pool, _) = sized(1, 64 << 20, 64 << 20, &[("m", 8 << 20)]);
    pool.install("n", "1", &Source::new("n.js", ""))
        .expect("install");
    for tenant in 1..=1000 {
        assert_eq!(code_of(&pool, tenant), None);
    }
    let modules = pool.shared.modules.read().expect("registry").len();
    assert_eq!(modules, 2, "m and n, for 1,000 tenants");
    // The runtimes stay within the budget.
    assert_eq!(pool.loaded(), Ok(8));
    let stats = pool.stats();
    assert_eq!(
        (stats.trials, stats.builds, stats.evicted_memory),
        (2, 1000, 992),
        "{stats:?}"
    );
    assert_eq!((stats.runtimes, stats.runtime_bytes), (8, 64 << 20));
}

#[test]
fn a_waiter_stops_waiting_when_the_trial_outlasts_the_load_deadline() {
    let (pool, seen) = bare(PoolConfig {
        limits: Limits {
            load_cpu: Duration::from_millis(10),
            ..config().limits
        },
        ..config()
    });
    let code = compiled(&pool, "slow.js");
    let leader = {
        let (pool, code) = (Arc::clone(&pool), code.clone());
        std::thread::spawn(move || pool.install_bytecode("m", "1", code).err())
    };
    builds_started(&seen, 1);
    // The trial is held until this install gave up: `load_cpu` plus the answer grace.
    let err = pool.install_bytecode("m", "1", code).expect_err("gave up");
    assert_eq!(err.code, LogicCode::Unavailable);
    assert!(
        err.message.contains("did not end in time"),
        "{}",
        err.message
    );
    seen.build_gate.open();
    assert_eq!(leader.join().expect("no panic"), None);
    let stats = pool.stats();
    assert_eq!((stats.trials, stats.trials_shared), (1, 0), "{stats:?}");
    assert_eq!(pool.version("m"), Ok(Some("1".to_owned())));
}

#[test]
fn a_trial_that_panics_ends_its_flight_for_every_waiter() {
    let (pool, seen) = bare(config());
    let code = compiled(&pool, "slow-panics.js");
    let leader = {
        let (pool, code) = (Arc::clone(&pool), code.clone());
        std::thread::spawn(move || pool.install_bytecode("m", "1", code).err())
    };
    builds_started(&seen, 1);
    let waiter = {
        let (pool, code) = (Arc::clone(&pool), code.clone());
        std::thread::spawn(move || pool.install_bytecode("m", "1", code).err())
    };
    // Only once the waiter waits on the held flight does the trial go on, and panic.
    let until = Instant::now() + Duration::from_secs(10);
    while pool.shared.flights.waiters("m") < 1 {
        assert!(Instant::now() < until, "the waiter never joined the flight");
        std::thread::sleep(Duration::from_millis(1));
    }
    seen.build_gate.open();
    assert!(
        leader.join().is_err(),
        "the leader's panic reaches its caller"
    );
    let err = waiter
        .join()
        .expect("the waiter did not panic")
        .expect("an error");
    assert_eq!(err.code, LogicCode::Unavailable);
    assert!(
        err.message.contains("stopped before it ended"),
        "{}",
        err.message
    );
    assert_eq!(pool.stats().trials, 1, "the waiter ran no trial");
    assert_eq!(pool.shared.flights.len(), 0, "no flight left running");
    assert_eq!(pool.version("m"), Ok(None));
}

// ── The runtime cache by memory (RT-1) ──

const MIB: usize = 1 << 20;

/// A pool of `threads` threads with a memory budget and a tenant share, and each module installed
/// with runtimes of the given bytes.
fn sized(
    threads: usize,
    budget: usize,
    share: usize,
    modules: &[(&str, usize)],
) -> (Pool<Scripted>, Arc<Seen>) {
    sized_idle(config().idle, threads, budget, share, modules)
}

/// As [`sized`], with runtimes kept `idle` long (its tick a quarter of it, at least 5 ms).
fn sized_idle(
    idle: Duration,
    threads: usize,
    budget: usize,
    share: usize,
    modules: &[(&str, usize)],
) -> (Pool<Scripted>, Arc<Seen>) {
    let engine = Scripted::default();
    let seen = Arc::clone(&engine.seen);
    let pool = Pool::new(
        engine,
        PoolConfig {
            threads,
            memory_budget: budget,
            tenant_memory: share,
            idle,
            ..config()
        },
    )
    .expect("pool");
    for (module, bytes) in modules {
        let source = Source::new(format!("{module}.js"), bytes.to_string());
        pool.install(module, "1", &source).expect("install");
    }
    (pool, seen)
}

/// Calls `function` of `module` for `tenant` and waits: the error code, if any.
fn run_in(
    pool: &Pool<Scripted>,
    tenant: i64,
    module: &str,
    function: &str,
    params: serde_json::Value,
) -> Option<LogicCode> {
    pool.call(
        ModuleKey::new(tenant, module),
        call(function).params(params),
    )
    .err()
    .map(|e| e.code)
}

/// Tenants whose runtime of `module` lands on `thread`, the first `n` of them.
fn tenants_on(pool: &Pool<Scripted>, module: &str, thread: usize, n: usize) -> Vec<i64> {
    (1..)
        .filter(|t| pool.thread_of(&ModuleKey::new(*t, module)) == thread)
        .take(n)
        .collect()
}

#[test]
fn the_budget_is_one_for_every_thread_whatever_the_hash_split() {
    // 16 runtimes of 8 MiB in a budget of 128 MiB on two threads: every one is kept, however
    // the tenants split between the threads, so three rounds build each once.
    let (pool, _) = sized(2, 128 * MIB, 64 * MIB, &[("m", 8 * MIB)]);
    for _ in 0..3 {
        for tenant in 1..=16 {
            assert_eq!(run_in(&pool, tenant, "m", "ok", json!(null)), None);
        }
    }
    let stats = pool.stats();
    assert_eq!((stats.builds, stats.ran, stats.evicted_memory), (16, 48, 0));
    assert_eq!((stats.runtimes, stats.runtime_bytes), (16, 128 << 20));
    // One more tenant passes the budget: the least recently used runtime goes (tenant 1's).
    assert_eq!(run_in(&pool, 17, "m", "ok", json!(null)), None);
    assert_eq!(pool.stats().evicted_memory, 1);
    assert_eq!(pool.loaded(), Ok(16));
    assert_eq!(run_in(&pool, 2, "m", "ok", json!(null)), None);
    assert_eq!(pool.stats().builds, 17, "tenant 2's runtime was kept");
    assert_eq!(run_in(&pool, 1, "m", "ok", json!(null)), None);
    assert_eq!(pool.stats().builds, 18, "tenant 1's runtime had gone");
}

#[test]
fn a_runtime_another_thread_evicts_is_dropped_by_its_own_thread() {
    // Three runtimes of 40 MiB fit a budget of 128 MiB; the fourth evicts the oldest, which
    // lives on the other thread: its account goes at once and its thread drops it before its
    // next job (here the count of `loaded`).
    let (pool, _) = sized(2, 128 * MIB, 128 * MIB, &[("m", 40 * MIB)]);
    let zero = tenants_on(&pool, "m", 0, 1);
    let one = tenants_on(&pool, "m", 1, 3);
    for tenant in zero.iter().chain(&one) {
        assert_eq!(run_in(&pool, *tenant, "m", "ok", json!(null)), None);
    }
    let stats = pool.stats();
    assert_eq!((stats.builds, stats.evicted_memory), (4, 1), "{stats:?}");
    assert_eq!((stats.runtimes, stats.runtime_bytes), (3, 120 << 20));
    assert_eq!(pool.loaded(), Ok(3), "thread 0 dropped its evicted runtime");
    // The evicted tenant builds again; the others' runtimes were kept until then.
    assert_eq!(run_in(&pool, zero[0], "m", "ok", json!(null)), None);
    assert_eq!(pool.stats().builds, 5);
}

#[test]
fn a_runtime_that_grows_is_accounted_again() {
    // Ten runtimes of 1 MiB; tenant 1's grows by 60 MiB in a call, past the 64 MiB budget: the
    // least recently used idle runtimes go (tenants 2 to 7), never the one that grew.
    let (pool, _) = sized(1, 64 * MIB, 64 * MIB, &[("m", MIB)]);
    for tenant in 1..=10 {
        assert_eq!(run_in(&pool, tenant, "m", "ok", json!(null)), None);
    }
    assert_eq!(pool.stats().runtime_bytes, 10 << 20);
    let grow = u64::try_from(60 * MIB).expect("fits");
    assert_eq!(run_in(&pool, 1, "m", "grow", json!(grow)), None);
    let stats = pool.stats();
    assert_eq!((stats.evicted_memory, stats.runtimes), (6, 4), "{stats:?}");
    assert_eq!(stats.runtime_bytes, 64 << 20);
    assert_eq!(run_in(&pool, 1, "m", "ok", json!(null)), None);
    assert_eq!(run_in(&pool, 8, "m", "ok", json!(null)), None);
    assert_eq!(pool.stats().builds, 10, "tenants 1 and 8 were kept");
}

#[test]
fn one_tenant_past_its_share_evicts_its_own_runtimes_never_the_others() {
    let modules: Vec<(String, usize)> = (0..8).map(|i| (format!("m{i}"), 16 * MIB)).collect();
    let named: Vec<(&str, usize)> = modules.iter().map(|(m, b)| (m.as_str(), *b)).collect();
    // A share of 64 MiB in a budget of 128 MiB: tenant 1 calls eight modules of 16 MiB in turn,
    // twice, while tenant 2 keeps one runtime of 16 MiB.
    let (pool, _) = sized(1, 128 * MIB, 64 * MIB, &named);
    assert_eq!(run_in(&pool, 2, "m0", "ok", json!(null)), None);
    for _ in 0..2 {
        for (module, _) in &named {
            assert_eq!(run_in(&pool, 1, module, "ok", json!(null)), None);
        }
    }
    let stats = pool.stats();
    // Tenant 1 keeps at most four (64 MiB): 16 builds, 12 of its own runtimes evicted by its
    // share, none of anyone else's by the budget.
    assert_eq!(
        (stats.builds, stats.evicted_share, stats.evicted_memory),
        (17, 12, 0),
        "{stats:?}"
    );
    assert_eq!((stats.runtimes, stats.runtime_bytes), (5, 80 << 20));
    assert_eq!(run_in(&pool, 2, "m0", "ok", json!(null)), None);
    assert_eq!(
        pool.stats().builds,
        17,
        "tenant 2's runtime was never evicted"
    );

    // The same calls with the share as large as the budget: tenant 1 pushes tenant 2 out.
    let (pool, _) = sized(1, 128 * MIB, 128 * MIB, &named);
    assert_eq!(run_in(&pool, 2, "m0", "ok", json!(null)), None);
    for (module, _) in &named {
        assert_eq!(run_in(&pool, 1, module, "ok", json!(null)), None);
    }
    let stats = pool.stats();
    assert_eq!(
        (stats.evicted_share, stats.evicted_memory),
        (0, 1),
        "{stats:?}"
    );
    assert_eq!(run_in(&pool, 2, "m0", "ok", json!(null)), None);
    assert_eq!(pool.stats().builds, 10, "tenant 2 built again");
}

#[test]
fn every_eviction_is_counted_by_its_reason() {
    let (pool, _) = sized(1, 64 * MIB, 64 * MIB, &[("m", MIB)]);
    // A new version: the runtime of the old one goes at the next call.
    assert_eq!(run_in(&pool, 1, "m", "ok", json!(null)), None);
    pool.install("m", "2", &Source::new("m.js", "2097152"))
        .expect("install");
    assert_eq!(run_in(&pool, 1, "m", "ok", json!(null)), None);
    let stats = pool.stats();
    assert_eq!((stats.builds, stats.evicted_version), (2, 1), "{stats:?}");
    assert_eq!(stats.runtime_bytes, 2 << 20, "the new version's size");
    // Uninstalled: its runtime goes at the next call, which finds no module.
    assert_eq!(pool.uninstall("m"), Ok(true));
    assert_eq!(
        run_in(&pool, 1, "m", "ok", json!(null)),
        Some(LogicCode::NotFound)
    );
    assert_eq!(pool.stats().evicted_version, 2);
    // A runtime that hit a limit is discarded at once.
    pool.install("m", "3", &Source::new("m.js", "1048576"))
        .expect("install");
    assert_eq!(
        run_in(&pool, 1, "m", "poison", json!(null)),
        Some(LogicCode::Memory)
    );
    let stats = pool.stats();
    assert_eq!((stats.evicted_limit, stats.runtimes), (1, 0), "{stats:?}");
    assert_eq!(pool.loaded(), Ok(0));
}

#[test]
fn idle_runtimes_are_dropped_and_counted() {
    let idle = PoolConfig {
        idle: Duration::from_millis(20),
        memory_budget: 64 * MIB,
        tenant_memory: 64 * MIB,
        ..config()
    };
    let pool = Pool::new(Scripted::default(), idle).expect("pool");
    pool.install("m", "1", &Source::new("m.js", "1048576"))
        .expect("install");
    assert_eq!(run_in(&pool, 1, "m", "ok", json!(null)), None);
    assert_eq!(pool.stats().runtimes, 1);
    let until = Instant::now() + Duration::from_secs(10);
    while pool.stats().runtimes > 0 {
        assert!(Instant::now() < until, "the idle runtime was never dropped");
        std::thread::sleep(Duration::from_millis(5));
    }
    let stats = pool.stats();
    assert_eq!(
        (stats.evicted_idle, stats.runtime_bytes),
        (1, 0),
        "{stats:?}"
    );
    assert_eq!(pool.loaded(), Ok(0));
}

#[test]
fn a_runtime_that_grows_on_calls_too_fast_to_measure_is_accounted_within_a_tick() {
    // Ten runtimes of 1 MiB; tenant 1's grows by 60 MiB unseen by its call (`creep`): the tick's
    // re-measure finds it and the least recently used idle runtimes go, as after a measured call.
    // Kept 200 ms: a tick of 50 ms, so the wait ends almost at once (the sweep re-measures before
    // any of these runtimes is idle that long).
    let idle = Duration::from_millis(200);
    let (pool, _) = sized_idle(idle, 1, 64 * MIB, 64 * MIB, &[("m", MIB)]);
    for tenant in 1..=10 {
        assert_eq!(run_in(&pool, tenant, "m", "ok", json!(null)), None);
    }
    let creep = u64::try_from(60 * MIB).expect("fits");
    assert_eq!(run_in(&pool, 1, "m", "creep", json!(creep)), None);
    // The wait is a bound on a hang, not a measure.
    let until = Instant::now() + Duration::from_secs(10);
    while pool.stats().evicted_memory < 6 {
        assert!(
            Instant::now() < until,
            "never re-measured: {:?}",
            pool.stats()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // Exactly six went for memory; the other four stay, unless a later sweep found them idle.
    let stats = pool.stats();
    assert_eq!(stats.evicted_memory, 6, "{stats:?}");
    assert_eq!(stats.runtimes + stats.evicted_idle, 4, "{stats:?}");
    assert!(stats.runtime_bytes <= 64 << 20, "{stats:?}");
}

#[test]
fn an_eviction_drops_only_the_runtime_it_names() {
    let engine = Scripted::default();
    let code = Bytecode::new("scripted", "m.js", Vec::new());
    let registered = Arc::new(super::Registered {
        version: "1".to_owned(),
        code: code.clone(),
    });
    let key = ModuleKey::new(1, "m");
    let mut slots: super::Slots<ScriptedInstance> = std::collections::HashMap::new();
    slots.insert(
        key.clone(),
        super::Slot {
            registered,
            instance: engine
                .instantiate(&code, &Limits::default())
                .expect("built"),
            last_used: Instant::now(),
            id: 9,
        },
    );
    // An older eviction of the same key (id 5) leaves the newer runtime (id 9) alone.
    super::drop_evicted(&mut slots, vec![(Arc::new(key.clone()), 5)]);
    assert!(slots.contains_key(&key));
    super::drop_evicted(&mut slots, vec![(Arc::new(key.clone()), 9)]);
    assert!(!slots.contains_key(&key));
}

#[test]
fn a_re_measure_that_panics_drops_its_runtime_and_the_thread_lives_on() {
    let idle = Duration::from_millis(200);
    let (pool, _) = sized_idle(idle, 1, 64 * MIB, 64 * MIB, &[("m", MIB)]);
    assert_eq!(run_in(&pool, 1, "m", "panic_later", json!(null)), None);
    // The wait is a bound on a hang, not a measure: a tick is 50 ms here.
    let until = Instant::now() + Duration::from_secs(10);
    while pool.stats().evicted_panic < 1 {
        assert!(Instant::now() < until, "never swept: {:?}", pool.stats());
        std::thread::sleep(Duration::from_millis(5));
    }
    let stats = pool.stats();
    assert_eq!((stats.evicted_panic, stats.runtimes), (1, 0), "{stats:?}");
    // The thread lives on: the next call builds a fresh runtime and runs.
    assert_eq!(run_in(&pool, 1, "m", "ok", json!(null)), None);
    assert_eq!(pool.stats().builds, 2);
}

// ── Turns by run time (RT-2) ──

#[test]
fn one_call_of_a_tenant_never_waits_behind_another_tenants_backlog() {
    let (pool, seen) = pool(PoolConfig {
        queue: 64,
        queue_per_tenant: 40,
        ..config()
    });
    // Tenant 1 holds the thread and queues 30 calls behind it; then tenant 2 queues one.
    let held = hold(&pool, &seen);
    let mark = |tenant: i64| {
        let (tx, rx) = mpsc::channel();
        pool.submit(
            ModuleKey::new(tenant, "m"),
            call("mark").params(json!(tenant)),
            later(),
            move |r| {
                // The test may have stopped listening; nothing to do then.
                let _ = tx.send(r);
            },
        );
        rx
    };
    let flood: Vec<_> = (0..30).map(|_| mark(1)).collect();
    let one = mark(2);
    assert_eq!(pool.stats().queued, 31);
    seen.gate.open();
    assert_eq!(code(&held), None);
    assert_eq!(code(&one), None);
    for rx in &flood {
        assert_eq!(code(rx), None);
    }
    // Tenant 1's next turn starts where its held turn ended, behind tenant 2's, which started at
    // the present: tenant 2 runs first, not 31st (before, one queue first in first out).
    let marks = seen
        .marks
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(marks.len(), 31);
    assert_eq!(marks.first(), Some(&2), "{marks:?}");
    let stats = pool.stats();
    assert_eq!(
        (stats.ran, stats.queued, stats.expired),
        (32, 0, 0),
        "{stats:?}"
    );
}

#[test]
fn a_closing_lane_gives_its_queued_calls_and_refuses_new_ones() {
    let fair = zn_fair::Fair::new(4, 4).expect("fair");
    let (answers, answered) = mpsc::channel();
    let queued = |tenant: i64| {
        let answers = answers.clone();
        super::Waiting {
            key: ModuleKey::new(tenant, "m"),
            call: call("ok"),
            deadline: later(),
            reply: Box::new(move |r: Result<Output, LogicError>| {
                // The test may have stopped listening; nothing to do then.
                let _ = answers.send(r.err().map(|e| e.code));
            }),
            queued: fair.try_acquire(&tenant, 1).expect("place"),
        }
    };
    let lane = super::Lane::new(4);
    lane.push(queued(1));
    let (tx, rx) = mpsc::channel();
    assert!(lane.count(tx).is_ok());
    lane.close();
    lane.push(queued(2));
    assert_eq!(
        answered.try_recv(),
        Ok(Some(LogicCode::Unavailable)),
        "refused at once once closing"
    );
    assert!(lane.count(mpsc::channel().0).is_err());
    let tick = Duration::from_secs(10);
    // The count asked first, then the call queued before the close, then the end, none waiting.
    assert!(matches!(lane.next(tick, None), super::Job::Count(_)));
    drop(rx);
    let super::Job::Call(job) = lane.next(tick, None) else {
        panic!("the queued call");
    };
    assert_eq!(job.key.tenant, 1);
    assert!(matches!(
        lane.next(tick, Some(Duration::from_millis(1))),
        super::Job::Closed
    ));
}

#[test]
fn a_lane_idle_a_whole_tick_forgives_every_debt() {
    let fair = zn_fair::Fair::new(4, 4).expect("fair");
    let lane = super::Lane::new(4);
    lane.push(super::Waiting {
        key: ModuleKey::new(1, "m"),
        call: call("ok"),
        deadline: later(),
        reply: Box::new(|_: Result<Output, LogicError>| {}),
        queued: fair.try_acquire(&1, 1).expect("place"),
    });
    assert!(matches!(
        lane.next(Duration::from_millis(1), None),
        super::Job::Call(_)
    ));
    // The turn ends with a debt (100 ms ahead of the present); nothing else comes within the tick.
    let job = lane.next(Duration::from_millis(1), Some(Duration::from_millis(100)));
    assert!(matches!(job, super::Job::Idle));
    // A spurious wake-up ends a wait early without forgiving; a whole tick always comes.
    let until = Instant::now() + Duration::from_secs(10);
    while lane.lock().turns.debts() > 0 {
        assert!(Instant::now() < until, "never forgiven");
        assert!(matches!(
            lane.next(Duration::from_millis(1), None),
            super::Job::Idle
        ));
    }
}

#[test]
fn loaded_answers_while_the_queue_is_full() {
    let (pool, seen) = pool(PoolConfig {
        queue: 2,
        queue_per_tenant: 2,
        ..config()
    });
    let held = hold(&pool, &seen);
    let queued = [
        submit(&pool, 1, "ok", later()),
        submit(&pool, 2, "ok", later()),
    ];
    assert_eq!(
        code(&submit(&pool, 3, "ok", later())),
        Some(LogicCode::Unavailable),
        "the queue is full"
    );
    let counting = std::thread::scope(|s| {
        let counting = s.spawn(|| pool.loaded());
        let until = Instant::now() + Duration::from_secs(10);
        while pool.lanes[0].lock().counts.is_empty() {
            assert!(Instant::now() < until, "the count was never asked");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Answered between two calls, ahead of the queue: right after the held call, before
        // tenant 2's runtime is built (behind the queue it would count two).
        seen.gate.open();
        counting.join().expect("counted")
    });
    assert_eq!(counting, Ok(1));
    assert_eq!(code(&held), None);
    for rx in &queued {
        assert_eq!(code(rx), None);
    }
}

/// An abandoned call whose reply panics when it is dropped: the worker drops it outside any catch.
struct PanicsOnDrop;

impl Reply for PanicsOnDrop {
    fn send(self: Box<Self>, _result: Result<Output, LogicError>) {}

    fn closed(&self) -> bool {
        true
    }
}

impl Drop for PanicsOnDrop {
    fn drop(&mut self) {
        assert!(std::thread::panicking(), "scripted panic in a reply's drop");
    }
}

#[test]
fn a_thread_that_dies_answers_what_waits_and_refuses_what_comes() {
    let (pool, seen) = pool(config());
    let held = hold(&pool, &seen);
    pool.submit(ModuleKey::new(1, "m"), call("ok"), later(), PanicsOnDrop);
    let behind = submit(&pool, 1, "ok", later());
    seen.gate.open();
    assert_eq!(code(&held), None);
    // The thread died dropping the abandoned reply: the call behind it is answered gone.
    assert_eq!(code(&behind), Some(LogicCode::Unavailable));
    assert_eq!(
        code(&submit(&pool, 2, "ok", later())),
        Some(LogicCode::Unavailable),
        "refused at once"
    );
    assert_eq!(
        pool.loaded().map_err(|e| e.code),
        Err(LogicCode::Unavailable)
    );
    assert_eq!(pool.stats().queued, 0, "no place is held");
}

/// A reply that reports its code and the timing it was given (`None`: plain [`Reply::send`]).
struct Timed(mpsc::Sender<(Option<LogicCode>, Option<Timing>)>);

impl Reply for Timed {
    fn send(self: Box<Self>, result: Result<Output, LogicError>) {
        // The test may have stopped listening; nothing to do then.
        let _ = self.0.send((result.err().map(|e| e.code), None));
    }

    fn send_timed(self: Box<Self>, result: Result<Output, LogicError>, timing: Timing) {
        let _ = self.0.send((result.err().map(|e| e.code), Some(timing)));
    }
}

fn timed(
    pool: &Pool<Scripted>,
    deadline: Instant,
) -> Receiver<(Option<LogicCode>, Option<Timing>)> {
    let (tx, rx) = mpsc::channel();
    pool.submit(ModuleKey::new(1, "m"), call("ok"), deadline, Timed(tx));
    rx
}

#[test]
fn calls_taken_off_the_queue_report_their_wait_and_run_time() {
    let (pool, seen) = pool(config());
    let held = hold(&pool, &seen);
    let submitted = Instant::now();
    let soon = timed(&pool, Instant::now() + Duration::from_millis(300));
    let in_time = timed(&pool, later());
    // Both wait at least this long behind the held call (a lower bound only: a sleep never ends
    // early).
    let behind = Duration::from_millis(600);
    std::thread::sleep(behind);
    seen.gate.open();
    assert_eq!(code(&held), None);
    let answer = |rx: &Receiver<_>| rx.recv_timeout(Duration::from_secs(10)).expect("answered");
    let (expired, expired_timing) = answer(&soon);
    assert_eq!(expired, Some(LogicCode::Expired));
    let expired_timing = expired_timing.expect("timed");
    assert!(
        expired_timing.waited_since(submitted) >= behind,
        "{expired_timing:?}"
    );
    assert_eq!(expired_timing.ran, Duration::ZERO, "it never ran");
    let (ran, ran_timing) = answer(&in_time);
    assert_eq!(ran, None);
    let ran_timing = ran_timing.expect("timed");
    assert!(
        ran_timing.waited_since(submitted) >= behind,
        "{ran_timing:?}"
    );
    assert_eq!(
        ran_timing.waited_since(ran_timing.taken + behind),
        Duration::ZERO,
        "a submission after the take waited nothing"
    );
    // Refused at submission: never on a thread, so no timing.
    let late = timed(&pool, Instant::now());
    assert_eq!(answer(&late), (Some(LogicCode::Late), None));
}

/// A reply that keeps the instant its thread said it took the call ([`Reply::taken`]).
struct Noted {
    taken: Arc<Mutex<Vec<Instant>>>,
    tx: mpsc::Sender<Option<Timing>>,
    gone: bool,
}

impl Reply for Noted {
    fn send(self: Box<Self>, _result: Result<Output, LogicError>) {
        let _ = self.tx.send(None);
    }

    fn send_timed(self: Box<Self>, _result: Result<Output, LogicError>, timing: Timing) {
        let _ = self.tx.send(Some(timing));
    }

    fn closed(&self) -> bool {
        self.gone
    }

    fn taken(&self, at: Instant) {
        self.taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(at);
    }
}

#[test]
fn a_thread_says_when_it_took_a_call_before_running_it_and_never_for_a_skipped_one() {
    let (pool, _) = pool(config());
    let noted = |gone| {
        let (tx, rx) = mpsc::channel();
        let taken = Arc::new(Mutex::new(Vec::new()));
        let reply = Noted {
            taken: Arc::clone(&taken),
            tx,
            gone,
        };
        pool.submit(ModuleKey::new(1, "m"), call("ok"), later(), reply);
        (taken, rx)
    };
    let (taken, rx) = noted(false);
    let timing = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("answered")
        .expect("timed");
    let taken = taken.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(taken, [timing.taken], "told once, at the take");
    // A call nobody waits for is skipped: never told, never answered.
    let (taken, rx) = noted(true);
    // A call of the same module key behind it, on the same thread, answered: the skipped one was
    // looked at first.
    let behind = timed(&pool, later());
    let (code, _) = behind
        .recv_timeout(Duration::from_secs(10))
        .expect("answered");
    assert_eq!(code, None);
    assert!(rx.try_recv().is_err(), "never answered");
    assert!(
        taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty(),
        "never told"
    );
}

// ── Failed builds back off | #559 ──

/// A pool with `m` installed from a file whose builds fail after its trial.
fn failing(config: PoolConfig) -> (Arc<Pool<Scripted>>, Arc<Seen>) {
    let (pool, seen) = bare(config);
    let code = compiled(&pool, "fails_later.js");
    pool.install_bytecode("m", "1", code)
        .expect("the trial passes");
    (pool, seen)
}

#[test]
fn a_failed_build_is_refused_at_once_for_its_window_and_other_tenants_still_build() {
    // A first window of an hour: every refusal below is inside it however slow the runner, so the
    // counters alone prove them, never the wall clock.
    let hour = super::MAX_LOAD_BACKOFF;
    let (pool, seen) = failing(PoolConfig {
        first_build_window: hour,
        load_backoff: hour,
        ..config()
    });
    let built = || seen.built.load(Ordering::SeqCst);
    assert_eq!(built(), 1, "the trial");
    assert_eq!(
        code_of(&pool, 1),
        Some(LogicCode::Timeout),
        "the build's own error"
    );
    assert_eq!(built(), 2);
    // Inside the window: refused, never built again, each refusal carrying the rest of its
    // window, at most the cap.
    for _ in 0..5 {
        let refused = submit(&pool, 1, "ok", later())
            .recv_timeout(Duration::from_secs(10))
            .expect("answered")
            .err()
            .map(|e| (e.code, e.retry_after()));
        let Some((code, wait)) = refused else {
            panic!("refused inside the window");
        };
        assert_eq!(code, LogicCode::Unavailable);
        assert!(wait.is_some_and(|w| !w.is_zero() && w <= hour), "{wait:?}");
    }
    assert_eq!(built(), 2, "no build inside the window");
    let stats = pool.stats();
    assert_eq!(
        (stats.builds, stats.builds_refused, stats.ran),
        (1, 5, 6),
        "{stats:?}"
    );
    // Another tenant on the thread builds on its own, and fails on its own.
    assert_eq!(code_of(&pool, 2), Some(LogicCode::Timeout));
    assert_eq!(built(), 3);
    // A new version builds at once for the tenant that failed.
    pool.install("m", "2", &Source::new("m.js", ""))
        .expect("install");
    assert_eq!(code_of(&pool, 1), None, "the new version built and ran");
    assert_eq!(pool.stats().builds_refused, 5);
}

#[test]
fn a_failed_build_is_tried_again_once_its_window_ends() {
    // The cap at its lower limit: every window 1 ms, less its jitter.
    let (pool, seen) = failing(PoolConfig {
        load_backoff: Duration::from_millis(1),
        ..config()
    });
    assert_eq!(code_of(&pool, 1), Some(LogicCode::Timeout));
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(code_of(&pool, 1), Some(LogicCode::Timeout), "built again");
    assert_eq!(
        seen.built.load(Ordering::SeqCst),
        3,
        "the trial and two builds"
    );
    let stats = pool.stats();
    assert_eq!((stats.builds, stats.builds_refused), (2, 0), "{stats:?}");
}
