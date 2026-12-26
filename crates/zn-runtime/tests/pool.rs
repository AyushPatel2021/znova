//! The runtime pool: install, hot reload, eviction, poisoned runtimes, concurrency.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::json;
use zn_runtime::{
    Batch, Call, Expect, Limits, LogicCode, ModuleKey, Output, Pool, PoolConfig, QuickJs, Source,
};

fn version_source(n: u32) -> Source {
    Source::new(
        "logic/version.ts",
        format!(
            "let calls = 0;\nexport function version() {{ return {n}; }}\nexport function count() {{ return ++calls; }}\nexport function spin() {{ for (;;) {{}} }}\nexport function mark() {{ try {{ Array.prototype.marked = true; return \"marked\"; }} catch {{ return \"refused\"; }} }}\nexport function marked() {{ return [].marked === true; }}\n"
        ),
    )
}

fn config(threads: usize) -> PoolConfig {
    PoolConfig {
        threads,
        limits: Limits {
            cpu: Duration::from_secs(10),
            ..Limits::default()
        },
        idle: Duration::from_secs(600),
        queue: 64,
        thread_stack_bytes: 4 << 20,
        memory_budget: 64 << 30,
        queue_per_tenant: 64,
        call_deadline: Duration::from_secs(30),
        load_backoff: Duration::from_secs(30),
        tenant_memory: 64 << 30,
        first_build_window: Duration::from_secs(1),
    }
}

/// A deadline far enough away for any test call.
fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn json_call(function: &str) -> Call {
    Call::new(function, Batch::new(0), Expect::Json)
}

fn json_of(pool: &Pool<QuickJs>, key: &ModuleKey, function: &str) -> serde_json::Value {
    match pool.call(key.clone(), json_call(function)) {
        Ok(Output::Json(v)) => v,
        other => panic!("{function}: {other:?}"),
    }
}

#[test]
fn install_call_and_hot_reload() {
    let pool = Pool::new(QuickJs, config(2)).expect("pool");
    let key = ModuleKey::new(1, "sales");
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    assert_eq!(json_of(&pool, &key, "version"), json!(1));
    assert_eq!(json_of(&pool, &key, "count"), json!(1));
    assert_eq!(
        json_of(&pool, &key, "count"),
        json!(2),
        "the runtime is reused between calls"
    );

    pool.install("sales", "1.1.0", &version_source(2))
        .expect("reload");
    assert_eq!(
        pool.version("sales").expect("version"),
        Some("1.1.0".to_owned())
    );
    assert_eq!(json_of(&pool, &key, "version"), json!(2));
    assert_eq!(
        json_of(&pool, &key, "count"),
        json!(1),
        "a reload starts a fresh runtime"
    );

    let broken = Source::new("logic/version.ts", "export function version( {");
    let err = pool
        .install("sales", "1.2.0", &broken)
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(LogicCode::Load));
    assert_eq!(
        json_of(&pool, &key, "version"),
        json!(2),
        "a failed install keeps the old version"
    );
    assert_eq!(pool.loaded().expect("loaded"), 1);
}

#[test]
fn tenants_are_separate_runtimes() {
    let pool = Pool::new(QuickJs, config(2)).expect("pool");
    let (a, b) = (ModuleKey::new(1, "sales"), ModuleKey::new(2, "sales"));
    // One install, one trial and one bytecode for both tenants; a runtime each.
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    assert_eq!(json_of(&pool, &a, "count"), json!(1));
    assert_eq!(json_of(&pool, &a, "count"), json!(2));
    assert_eq!(
        json_of(&pool, &b, "count"),
        json!(1),
        "no module-scope state crosses tenants"
    );
    // A built-in prototype cannot be changed at all (the realm is frozen), so nothing can cross tenants
    // or stay for the runtime's next call.
    assert_eq!(json_of(&pool, &a, "mark"), json!("refused"));
    assert_eq!(json_of(&pool, &a, "marked"), json!(false));
    assert_eq!(json_of(&pool, &b, "marked"), json!(false));
    assert_eq!(pool.loaded().expect("loaded"), 2);
    let stats = pool.stats();
    assert_eq!((stats.trials, stats.builds), (1, 2), "{stats:?}");
}

#[test]
fn uninstalled_and_unknown_modules_are_not_found() {
    let pool = Pool::new(QuickJs, config(1)).expect("pool");
    let key = ModuleKey::new(1, "sales");
    let missing = pool
        .call(key.clone(), json_call("version"))
        .err()
        .map(|e| e.code);
    assert_eq!(missing, Some(LogicCode::NotFound));
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    assert_eq!(json_of(&pool, &key, "version"), json!(1));
    assert!(pool.uninstall("sales").expect("uninstall"));
    assert!(!pool.uninstall("sales").expect("uninstall"));
    let gone = pool
        .call(key.clone(), json_call("version"))
        .err()
        .map(|e| e.code);
    assert_eq!(gone, Some(LogicCode::NotFound));
    assert_eq!(
        pool.loaded().expect("loaded"),
        0,
        "the runtime goes with the module"
    );
    assert_eq!(pool.version("sales").expect("version"), None);
}

#[test]
fn a_runtime_that_hit_a_limit_is_replaced() {
    let pool = Pool::new(QuickJs, config(1)).expect("pool");
    let key = ModuleKey::new(1, "sales");
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    assert_eq!(json_of(&pool, &key, "count"), json!(1));
    let spin = json_call("spin").cpu(Duration::from_millis(30));
    let err = pool.call(key.clone(), spin).err().map(|e| e.code);
    assert_eq!(err, Some(LogicCode::Timeout));
    assert_eq!(pool.loaded().expect("loaded"), 0);
    assert_eq!(json_of(&pool, &key, "count"), json!(1), "a fresh runtime");
}

#[test]
fn idle_runtimes_are_evicted() {
    let pool = Pool::new(
        QuickJs,
        PoolConfig {
            idle: Duration::from_millis(40),
            ..config(1)
        },
    )
    .expect("pool");
    let key = ModuleKey::new(1, "sales");
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    assert_eq!(json_of(&pool, &key, "count"), json!(1));
    let mut loaded = pool.loaded().expect("loaded");
    // Up to 10 s: a loaded runner can stall a thread for over a second; a pass costs about 50 ms.
    for _ in 0..1000 {
        if loaded == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        loaded = pool.loaded().expect("loaded");
    }
    assert_eq!(loaded, 0, "the idle sweep dropped the runtime");
    assert_eq!(json_of(&pool, &key, "count"), json!(1), "rebuilt on demand");
}

#[test]
fn a_full_budget_drops_the_least_recently_used_runtime() {
    // Runtimes holding 25 MiB each (as measured: the engine counts array buffers) in a budget
    // of 64 MiB: two are kept, the third evicts the least recently used.
    let budget = 64 << 20;
    let pool = Pool::new(
        QuickJs,
        PoolConfig {
            memory_budget: budget,
            tenant_memory: budget,
            ..config(1)
        },
    )
    .expect("pool");
    let keys: Vec<ModuleKey> = (1..=3).map(|t| ModuleKey::new(t, "sales")).collect();
    let ballast = Source::new(
        "logic/ballast.js",
        "const ballast = new Uint8Array(25 << 20);\nlet calls = 0;\nexport function count() { return ballast.length > 0 ? ++calls : 0; }\n",
    );
    pool.install("sales", "1.0.0", &ballast).expect("install");
    for key in &keys {
        assert_eq!(json_of(&pool, key, "count"), json!(1));
    }
    assert_eq!(pool.loaded().expect("loaded"), 2);
    let stats = pool.stats();
    assert_eq!(
        (stats.builds, stats.evicted_memory, stats.runtimes),
        (3, 1, 2)
    );
    let held = usize::try_from(stats.runtime_bytes).expect("fits");
    assert!(held > 50 << 20 && held <= budget, "{stats:?}");
    assert_eq!(
        json_of(&pool, &keys[2], "count"),
        json!(2),
        "the newest stayed"
    );
    assert_eq!(
        json_of(&pool, &keys[0], "count"),
        json!(1),
        "the oldest was dropped"
    );
}

#[test]
fn many_callers_at_once() {
    let pool = std::sync::Arc::new(Pool::new(QuickJs, config(3)).expect("pool"));
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    let (tx, rx) = mpsc::channel();
    for tenant in 0..6 {
        for _ in 0..20 {
            let tx = tx.clone();
            pool.submit(
                ModuleKey::new(tenant, "sales"),
                json_call("count"),
                later(),
                move |r| {
                    tx.send((tenant, r)).expect("collector alive");
                },
            );
        }
    }
    drop(tx);
    let mut max = [0_u64; 6];
    for (tenant, result) in rx {
        let Ok(Output::Json(v)) = result else {
            panic!("{result:?}")
        };
        let n = v.as_u64().expect("a count");
        let slot = &mut max[usize::try_from(tenant).expect("small")];
        *slot = (*slot).max(n);
    }
    assert_eq!(
        max, [20; 6],
        "each tenant's calls ran one after another on its own runtime"
    );
}

#[test]
fn a_reload_that_fails_to_load_keeps_the_old_version() {
    let pool = Pool::new(
        QuickJs,
        PoolConfig {
            limits: Limits {
                load_cpu: Duration::from_millis(100),
                ..Limits::default()
            },
            ..config(1)
        },
    )
    .expect("pool");
    let key = ModuleKey::new(1, "sales");
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    let throws = Source::new(
        "logic/version.ts",
        "throw new Error(\"broken\");\nexport function version() { return 2; }\n",
    );
    let loops = Source::new(
        "logic/version.ts",
        "for (;;) {}\nexport function version() { return 3; }\n",
    );
    for (source, code) in [(throws, LogicCode::Load), (loops, LogicCode::Timeout)] {
        let err = pool
            .install("sales", "2.0.0", &source)
            .err()
            .map(|e| e.code);
        assert_eq!(err, Some(code));
        assert_eq!(
            pool.version("sales").expect("version"),
            Some("1.0.0".to_owned())
        );
        assert_eq!(json_of(&pool, &key, "version"), json!(1));
    }
}

#[test]
fn a_full_queue_answers_busy() {
    let pool = Pool::new(
        QuickJs,
        PoolConfig {
            queue: 1,
            queue_per_tenant: 1,
            ..config(1)
        },
    )
    .expect("pool");
    // Two tenants on the one thread, so the queue's total, not a tenant's share, refuses.
    let key = ModuleKey::new(1, "sales");
    let other = ModuleKey::new(2, "sales");
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    let (tx, rx) = mpsc::channel();
    let spin = json_call("spin").cpu(Duration::from_secs(2));
    let first = tx.clone();
    pool.submit(key.clone(), spin, later(), move |r| {
        first.send(("spin", r)).expect("alive");
    });
    // Until the thread takes the spinning call the queue (depth 1) is full, and a submission is
    // refused at once, on this thread. Retry until one is queued instead of sleeping a fixed time.
    let queued = (0..2000).find_map(|_| {
        let (probe, answer) = mpsc::channel();
        pool.submit(other.clone(), json_call("version"), later(), move |r| {
            probe.send(r).expect("alive");
        });
        match answer.try_recv() {
            // Busy, not gone: a dead engine thread would answer `unavailable` too, for ever.
            Ok(Err(e)) if e.code == LogicCode::Unavailable && e.message.contains("busy") => {
                std::thread::sleep(Duration::from_millis(1));
                None
            }
            Ok(other) => panic!("the probe was answered at once: {other:?}"),
            Err(_) => Some(answer),
        }
    });
    let queued = queued.expect("the engine thread never took the spinning call");
    let refused = tx.clone();
    pool.submit(key.clone(), json_call("version"), later(), move |r| {
        refused.send(("refused", r)).expect("alive");
    });
    drop(tx);
    let mut results: Vec<(&str, Option<LogicCode>)> = rx
        .iter()
        .chain([("queued", queued.recv().expect("answered"))])
        .map(|(name, r)| (name, r.err().map(|e| e.code)))
        .collect();
    results.sort_by_key(|(name, _)| *name);
    assert_eq!(
        results,
        vec![
            ("queued", None),
            ("refused", Some(LogicCode::Unavailable)),
            ("spin", Some(LogicCode::Timeout)),
        ]
    );
    // The spinning runtime hit its limit and was dropped; tenant 2's stays.
    assert_eq!(pool.loaded().expect("loaded"), 1);
}

#[test]
fn a_panicking_reply_does_not_kill_the_engine_thread() {
    let pool = Pool::new(QuickJs, config(1)).expect("pool");
    let key = ModuleKey::new(1, "sales");
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    pool.submit(key.clone(), json_call("version"), later(), |_| {
        panic!("a caller bug")
    });
    assert_eq!(json_of(&pool, &key, "version"), json!(1));
    assert_eq!(json_of(&pool, &key, "count"), json!(1));
}

#[test]
fn an_invalid_config_is_refused() {
    let err = Pool::new(
        QuickJs,
        PoolConfig {
            threads: 0,
            ..config(1)
        },
    )
    .err()
    .map(|e| e.code);
    assert_eq!(err, Some(LogicCode::Input));
}

#[test]
fn a_call_queued_past_its_deadline_never_runs() {
    let pool = Pool::new(QuickJs, config(1)).expect("pool");
    let (busy, other) = (ModuleKey::new(1, "sales"), ModuleKey::new(2, "sales"));
    pool.install("sales", "1.0.0", &version_source(1))
        .expect("install");
    let (tx, rx) = mpsc::channel();
    let spin = json_call("spin").cpu(Duration::from_millis(300));
    let first = tx.clone();
    pool.submit(busy, spin, later(), move |r| {
        first.send(("spin", r)).expect("alive");
    });
    // Queued behind the spinning call with 50 ms to live: skipped when its turn comes.
    let soon = Instant::now() + Duration::from_millis(50);
    pool.submit(other.clone(), json_call("count"), soon, move |r| {
        tx.send(("count", r)).expect("alive");
    });
    let mut answers: Vec<(&str, Option<LogicCode>)> = rx
        .iter()
        .take(2)
        .map(|(name, r)| (name, r.err().map(|e| e.code)))
        .collect();
    answers.sort_by_key(|(name, _)| *name);
    assert_eq!(
        answers,
        vec![
            ("count", Some(LogicCode::Expired)),
            ("spin", Some(LogicCode::Timeout))
        ]
    );
    // Tenant 2's counter never moved: the expired call did not run.
    assert_eq!(json_of(&pool, &other, "count"), json!(1));
    let stats = pool.stats();
    assert_eq!((stats.expired, stats.queued), (1, 0), "{stats:?}");
}

#[test]
fn memory_kept_in_module_scope_is_accounted_within_a_tick() {
    // A call stores 20 MiB in module scope. Whether the call measured it (slow, or the 16th) or
    // not, the tick's re-measure accounts it, well before the 10-minute idle sweep.
    // Kept 200 ms: a tick of 50 ms, so the wait ends almost at once.
    let pool = Pool::new(
        QuickJs,
        PoolConfig {
            idle: Duration::from_millis(200),
            ..config(1)
        },
    )
    .expect("pool");
    let source = Source::new(
        "logic/store.js",
        "const kept = [];\nexport function store() { kept.push(new Uint8Array(20 << 20)); return kept.length; }\n",
    );
    pool.install("sales", "1.0.0", &source).expect("install");
    let key = ModuleKey::new(1, "sales");
    assert_eq!(json_of(&pool, &key, "store"), json!(1));
    // The wait bounds a hang, it measures nothing.
    let until = Instant::now() + Duration::from_secs(10);
    while pool.stats().runtime_bytes < 20 << 20 {
        assert!(
            Instant::now() < until,
            "never accounted: {:?}",
            pool.stats()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(pool.stats().builds, 1);
}
