//! Conformance: the realm logic runs in is frozen before the bundle loads (docs/decisions.md 2.1 "The realm
//! is frozen before the bundle"), so module code can change neither what the SDK glue nor what the host
//! reads, on any call of a kept runtime, and ordinary code still works.

use serde_json::{Value, json};
use zn_runtime::{
    Batch, Call, Children, Column, ColumnType, Expect, LogicCode, LogicEngine, LogicInstance,
    Output, Source, Values,
};

use crate::support::{column_of, columns, limits, load, ok, source, spec};

/// The sales bundle with `patches.js` appended: module code at the bundle's top level, run after the SDK
/// libraries, the model files and the glue, before any call.
fn patched() -> Source {
    let bundle = source("sales.js").text;
    Source::new(
        "logic/sales.js",
        format!("{bundle}\n{}", include_str!("patches.js")),
    )
}

/// The currency of each of `n` records, one with two decimals: what a total cut to it reads.
fn two_decimals(n: u32) -> Column {
    let rows = || Column::new(Values::I64(vec![2; n as usize]));
    let currencies = Batch::new(n as usize)
        .with("id", rows())
        .and_then(|b| b.with("decimals", rows()))
        .expect("batch");
    Column::new(Values::Children(
        Children::new((0..=n).collect(), currencies).expect("offsets"),
    ))
}

fn text(values: &[Option<&str>]) -> Column {
    Column::str_opt(values.iter().map(|v| v.map(str::to_owned)))
}

/// What the sales bundle answers: two formulas (one over children) and two write sets (one made by the
/// glue's action recorder, one by a module function pushing into its own list).
fn answers<I: LogicInstance>(logic: &mut I) -> Vec<Output> {
    let lines = Batch::new(3)
        .with("quantity", text(&[Some("2.5000"), Some("3"), None]))
        .and_then(|b| b.with("price", text(&[Some("19.9900"), Some("0.1"), Some("1")])))
        .expect("batch");
    let amount = Call::new(
        "sales$order_line$compute$amount",
        lines,
        columns(&[spec("amount", ColumnType::Str, true)]),
    );
    let children = Batch::new(3)
        .with("amount", text(&[Some("49.98"), Some("0.30"), None]))
        .expect("batch");
    let orders = Batch::new(2)
        .with(
            "lines",
            Column::new(Values::Children(
                Children::new(vec![0, 2, 3], children).expect("offsets"),
            )),
        )
        .and_then(|b| b.with("currency", two_decimals(2)))
        .expect("batch");
    let total = Call::new(
        "sales$order$compute$total",
        orders,
        columns(&[spec("total", ColumnType::Str, true)]),
    );
    let ids = || Column::new(Values::I64(vec![7, 8, 9]));
    let states = || text(&[Some("draft"), Some("confirmed"), Some("draft")]);
    let confirm_input = Batch::new(3)
        .with("id", ids())
        .and_then(|b| b.with("state", states()))
        .and_then(|b| b.with("number", text(&[Some("Q1"), Some("Q2"), Some("Q3")])))
        .expect("batch");
    let confirm = Call::new(
        "sales$order$action$confirm",
        confirm_input,
        Expect::WriteSet,
    )
    .params(json!({ "now": 1_700_000_000_000_i64 }));
    let expire_input = Batch::new(3)
        .with("id", ids())
        .and_then(|b| b.with("state", states()))
        .expect("batch");
    let expire = Call::new("expireQuotations", expire_input, Expect::WriteSet);
    [amount, total, confirm, expire]
        .iter()
        .map(|call| ok(logic, call))
        .collect()
}

/// Every attempt in `outcomes` (`patches.js`) was refused.
fn all_refused(outcomes: &Output, when: &str) {
    let Output::Json(Value::Object(outcomes)) = outcomes else {
        panic!("{when}: outcomes expected, got {outcomes:?}")
    };
    assert_eq!(outcomes.len(), 23, "{when}: every attempt reported");
    for (name, outcome) in outcomes {
        let outcome = outcome.as_str().unwrap_or_default();
        assert!(
            outcome.starts_with("refused: "),
            "{when}: {name} was {outcome}"
        );
    }
}

/// Each residue the reviews found, patched from module code at load and at call time, is refused, and
/// the formulas and write sets answer exactly what the unpatched bundle answers, on every call of the
/// same runtime.
pub fn residues_change_nothing<E: LogicEngine>(engine: &E) {
    let expected = answers(&mut load(engine, "sales.js"));
    // The answers themselves, so a frozen realm that broke the glue cannot pass by breaking both.
    let amount = column_of(&expected[0], "amount");
    assert_eq!(
        amount.values(),
        &Values::Str(vec!["49.98".into(), "0.30".into(), String::new()])
    );
    let total = column_of(&expected[1], "total");
    assert_eq!(
        (total.values(), total.is_valid(1)),
        (&Values::Str(vec!["50.28".into(), "0.00".into()]), true)
    );
    for (i, ops) in [(2, 2), (3, 2)] {
        let Output::WriteSet(ws) = &expected[i] else {
            panic!("write set expected")
        };
        assert_eq!(ws.ops.len(), ops, "{:?}", ws.ops);
    }

    let mut logic = engine
        .load(&patched(), &limits())
        .unwrap_or_else(|e| panic!("the patched bundle loads: {e}"));
    let none = || Call::new("patches_at_load", Batch::new(0), Expect::Json);
    all_refused(&ok(&mut logic, &none()), "at load");
    assert_eq!(answers(&mut logic), expected, "after the load-time patches");
    let now = Call::new("patches_now", Batch::new(0), Expect::Json);
    all_refused(&ok(&mut logic, &now), "at call time");
    assert_eq!(answers(&mut logic), expected, "on the next calls");
    all_refused(&ok(&mut logic, &now), "again");
    assert_eq!(answers(&mut logic), expected, "and after that");
}

/// A patch left unguarded at the top level fails the load with the engine's or the realm's own refusal.
pub fn unguarded_patch_fails_the_load<E: LogicEngine>(engine: &E) {
    let cases = [
        ("Object.prototype.amount = 1;", "logic/value.js"),
        (
            "Object.defineProperty(Array.prototype, \"0\", { set() {} });",
            "logic/setter.js",
        ),
        ("globalThis.BigInt = String;", "logic/global.js"),
    ];
    for (patch, file) in cases {
        let source = Source::new(
            file,
            format!("{patch}\nexport function f() {{ return 1; }}\n"),
        );
        let err = engine.load(&source, &limits()).err();
        assert_eq!(
            err.as_ref().map(|e| e.code),
            Some(LogicCode::Load),
            "{patch}"
        );
    }
    let method = Source::new(
        "logic/method.js",
        "Object.prototype.toString = () => \"x\";\nexport function f() { return 1; }\n",
    );
    let err = engine
        .load(&method, &limits())
        .err()
        .expect("the load fails");
    assert_eq!(err.code, LogicCode::Load);
    assert!(
        err.message
            .contains("toString of a built-in prototype cannot be changed: the realm is frozen"),
        "{}",
        err.message
    );
}

/// Nothing reachable from the global object or through syntax is left unfrozen, `host` included.
pub fn nothing_reachable_is_open<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "frozen.js");
    let out = ok(
        &mut logic,
        &Call::new("unfrozen", Batch::new(0), Expect::Json),
    );
    let Output::Json(found) = out else {
        panic!("json expected")
    };
    assert_eq!(found["unfrozen"], json!([]), "{found}");
    assert!(
        found["checked"].as_u64().unwrap_or_default() > 500,
        "the walk saw the realm: {found}"
    );
}

/// Ordinary code keeps working: error subclasses naming themselves, members assigned over inherited
/// ones, its own constructors and classes, collections, arrays, generators, JSON and `BigInt`.
pub fn ordinary_code_works<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "frozen.js");
    let call = Call::new("ordinary", Batch::new(0), Expect::Json);
    let expected = json!({
        "error": "LimitError: over the limit true string",
        "plain": "plain a field 8 shadowed",
        "money": "5 EUR",
        "fn": "fn",
        "type_error": "Custom: t",
        "line": "[{\"qty\":2,\"kind\":\"line\"}]",
        "unit": "pcs",
        "collections": "2 2 ab",
        "list": "1,2,3,4,6, 6 2",
        "generator": 2,
        "frozen": true,
        "tag": "[object Array]",
        "own": true,
        "big": "100000000000000000000",
    });
    for _ in 0..2 {
        assert_eq!(ok(&mut logic, &call), Output::Json(expected.clone()));
    }
}

/// `InternalError`, the class the engine makes uncatchable, is never reachable: not as a global, not as a
/// property of one, and not through a caught engine error's `constructor`, because an uncatchable error
/// raised in a load-time job reaches neither the async function's `finally` nor a rejection handler. The
/// load still succeeds and the runtime is kept (no call has run, so no call data is at stake).
pub fn internal_error_stays_unreachable<E: LogicEngine>(engine: &E) {
    let mut logic = load(engine, "internal.js");
    assert!(!logic.poisoned());
    assert_eq!(
        ok(&mut logic, &Call::new("probe", Batch::new(0), Expect::Json)),
        Output::Json(json!({
            "global": "undefined",
            "on_global": false,
            "seen": [],
            "hidden": [],
        }))
    );
}
