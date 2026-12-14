//! Pool behaviour that needs a scripted engine: a panic inside a call, calls held on their thread
//! behind a gate (deadlines, abandoned callers, the tenant's share of the queue), and the CPU
//! deadline a call is given.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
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

/// What the scripted runtimes saw: calls started, and the CPU deadline of each.
#[derive(Default)]
struct Seen {
    calls: AtomicUsize,
    cpu: Mutex<Vec<Option<Duration>>>,
    gate: Gate,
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
/// whose other functions return 1. Every call it starts is counted.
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
        _code: &Bytecode,
        _limits: &Limits,
    ) -> Result<ScriptedInstance, LogicError> {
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

/// A pool of one thread with `config`, and modules installed for tenants 1 and 2.
fn pool(config: PoolConfig) -> (Pool<Scripted>, Arc<Seen>) {
    let engine = Scripted::default();
    let seen = Arc::clone(&engine.seen);
    let pool = Pool::new(engine, config).expect("pool");
    for tenant in [1, 2] {
        pool.install(ModuleKey::new(tenant, "m"), "1", &Source::new("m.js", ""))
            .expect("install");
    }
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
        .install_bytecode(ModuleKey::new(1, "m"), "1", foreign)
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
