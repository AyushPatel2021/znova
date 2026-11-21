//! Pool behaviour that needs a scripted engine: a panic inside a call.

use std::time::Duration;

use serde_json::json;

use super::{ModuleKey, Pool, PoolConfig};
use crate::batch::Batch;
use crate::call::{Call, Expect, Limits, Output};
use crate::engine::{Bytecode, LogicEngine, LogicInstance, Source};
use crate::error::{LogicCode, LogicError};

/// An engine whose `panic` function panics and whose other functions return 1.
struct Scripted;

struct ScriptedInstance;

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
        Ok(ScriptedInstance)
    }
}

impl LogicInstance for ScriptedInstance {
    fn call(&mut self, call: &Call) -> Result<Output, LogicError> {
        assert!(call.function != "panic", "scripted panic");
        Ok(Output::Json(json!(1)))
    }

    fn exports(&self) -> Vec<String> {
        vec!["ok".into(), "panic".into()]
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

#[test]
fn a_panic_in_a_call_fails_that_call_and_the_thread_lives_on() {
    let pool = Pool::new(Scripted, config()).expect("pool");
    let key = ModuleKey::new(1, "m");
    pool.install(key.clone(), "1", &Source::new("m.js", ""))
        .expect("install");
    let call = |f: &str| Call::new(f, Batch::new(0), Expect::Json);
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
    let pool = Pool::new(Scripted, config()).expect("pool");
    let foreign = Bytecode::new("other", "m.js", vec![]);
    let err = pool
        .install_bytecode(ModuleKey::new(1, "m"), "1", foreign)
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(LogicCode::Load));
}
