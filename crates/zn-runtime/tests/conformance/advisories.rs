//! Conformance: the reachable shapes of published engine memory-safety bugs answer cleanly. Each case
//! names the advisory it guards; an engine affected by one corrupts its own heap here (the test process
//! crashes, or a memory checker flags the read) instead of answering. The gate against an affected
//! engine is cargo-deny's advisory check; these cases pin the shapes, so a later engine that brings one
//! back fails here too, advisory or not.

use serde_json::json;
use zn_runtime::{Batch, Call, Expect, Limits, LogicCode, LogicEngine, LogicInstance, Output};

use crate::support::{fails, limits, load, ok, source};

fn json_call(function: &str) -> Call {
    Call::new(function, Batch::new(0), Expect::Json)
}

/// RUSTSEC-2026-0709, upstream fix b15a5f1: `Map.prototype.clear` and `Set.prototype.clear` freed a
/// record an iterator still pinned. Every shape of the upstream regression test empties the collection,
/// twice on the same runtime, and repeated so freed records are reused.
pub fn map_set_clear_with_pinned_records<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "advisories.js");
    for _ in 0..2 {
        for function in ["map_clear", "set_clear", "map_clear_run"] {
            assert_eq!(
                ok(&mut logic, &json_call(function)),
                Output::Json(json!(0)),
                "{function}"
            );
        }
        assert_eq!(
            ok(&mut logic, &json_call("iterator_after_clear")),
            Output::Json(json!({ "first": "a", "done": true, "size": 1 }))
        );
        assert_eq!(
            ok(&mut logic, &json_call("clear_repeated")),
            Output::Json(json!(0))
        );
    }
}

/// RUSTSEC-2026-0709, upstream fix b3f3934: `FinalizationRegistry.prototype.unregister` freed an entry
/// it was still walking. Logic never gets the constructor (nor `WeakRef`): not as a global, and not as a
/// property of any global.
pub fn no_finalization_registry<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "advisories.js");
    assert_eq!(
        ok(&mut logic, &json_call("weak_collections")),
        Output::Json(json!({
            "registry": "undefined",
            "weak_ref": "undefined",
            "on_global": false,
            "hidden": [],
        }))
    );
}

/// RUSTSEC-2026-0709 follow-up: the fixed engine makes every `InternalError` uncatchable, so it skips
/// the logic's `finally` blocks and can leave module state half written. A string past the engine's
/// length limit ("string too long", built as a rope that holds about 1 MiB) is `logic.error` with the
/// engine's message, logic cannot catch it, and the runtime is retired although its memory is low.
pub fn string_too_long_retires_the_runtime<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "advisories.js");
    let err = fails(&mut logic, &json_call("rope_too_long"), LogicCode::Error);
    assert_eq!(err.message, "string too long");
    assert!(
        logic.memory_used() < limits().memory_bytes / 4,
        "retired by the error, not by memory: {} bytes",
        logic.memory_used()
    );
    assert!(
        logic.poisoned(),
        "a runtime whose finally blocks did not run is not reused"
    );
    fails(&mut logic, &json_call("map_clear"), LogicCode::Unavailable);
}

/// RUSTSEC-2026-0709 follow-up: a regexp whose backtracking stack outgrows the memory limit ("out of
/// memory in regexp execution") is `logic.memory` like any other allocation over the limit, logic
/// cannot catch it, and the runtime is retired.
pub fn regexp_out_of_memory_retires_the_runtime<E: LogicEngine>(engine: &E) {
    let small = Limits {
        memory_bytes: 16 << 20,
        ..limits()
    };
    let mut logic = engine.load(&source("advisories.js"), &small).expect("load");
    fails(
        &mut logic,
        &json_call("regexp_out_of_memory"),
        LogicCode::Memory,
    );
    assert!(logic.poisoned());
    fails(&mut logic, &json_call("map_clear"), LogicCode::Unavailable);
}
