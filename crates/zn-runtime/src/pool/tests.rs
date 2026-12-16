//! Pool behaviour that needs a scripted engine: a panic inside a call, calls held on their thread
//! behind a gate (deadlines, abandoned callers, the tenant's share of the queue), the CPU
//! deadline a call is given, and trial loads held behind a gate (one trial per module bytecode,
//! shared by installs at the same time; runtimes counted per tenant).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Barrier, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::json;

use super::{ModuleKey, Pool, PoolConfig, PoolStats, Reply};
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
/// `throws` then fails as `logic.load`, one named with `panics` panics.
#[derive(Default)]
struct Scripted {
    seen: Arc<Seen>,
}

struct ScriptedInstance {
    seen: Arc<Seen>,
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
        self.seen.built.fetch_add(1, Ordering::SeqCst);
        let file = code.file();
        if file.contains("slow") {
            self.seen.build_gate.pass();
        }
        assert!(!file.contains("panics"), "scripted panic in a build");
        if file.contains("throws") {
            return Err(LogicError::new(LogicCode::Load, "scripted top-level throw"));
        }
        Ok(ScriptedInstance {
            seen: Arc::clone(&self.seen),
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
        Ok(Output::Json(json!(1)))
    }

    fn exports(&self) -> Vec<String> {
        vec!["ok".into(), "panic".into(), "wait".into()]
    }

    fn memory_used(&self) -> usize {
        0
    }

    fn poisoned(&self) -> bool {
        false
    }
}

fn config() -> PoolConfig {
    PoolConfig {
        threads: 1,
        idle: Duration::from_secs(600),
        max_per_thread: 4,
        memory_budget: 1 << 30,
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
    // The first install to arrive leads the trial, held at the gate. Each other one either waits
    // on that flight or, arriving after it ended, finds the version loaded; this helper does not
    // tell the two apart, only that none runs a trial of its own (the waiting path itself is
    // proven by the deadline and panic tests below).
    builds_started(seen, 1);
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
    assert_eq!(
        pool.loaded(),
        Ok(4),
        "a full thread drops its oldest runtime"
    );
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
    let (pool, _) = pool(PoolConfig {
        max_per_thread: 2,
        ..config()
    });
    pool.install("n", "1", &Source::new("n.js", ""))
        .expect("install");
    for tenant in 1..=1000 {
        assert_eq!(code_of(&pool, tenant), None);
    }
    let modules = pool.shared.modules.read().expect("registry").len();
    assert_eq!(modules, 2, "m and n, for 1,000 tenants");
    // The runtimes stay within their bound: at most `max_per_thread` on the one thread.
    assert_eq!(pool.loaded(), Ok(2));
    let stats = pool.stats();
    assert_eq!((stats.trials, stats.builds), (2, 1000), "{stats:?}");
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
