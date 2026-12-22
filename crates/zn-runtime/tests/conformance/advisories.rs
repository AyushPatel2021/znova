//! Conformance: the reachable shapes of published engine memory-safety bugs answer cleanly. Each case
//! names the advisory it guards; an engine affected by one corrupts its own heap here (the test process
//! crashes, or a memory checker flags the read) instead of answering.

use serde_json::json;
use zn_runtime::{Batch, Call, Expect, LogicEngine, Output};

use crate::support::{load, ok};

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
