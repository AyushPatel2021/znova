//! What a call sends and what it must return. Engine-neutral: every adapter takes a [`Call`] and returns an
//! [`Output`] checked against the call's [`Expect`].
//!
//! A logic function is called as `fn(batch, params)`. `batch` is `{ length, cols, valid }`: `cols` maps
//! each declared field to its column, `valid` maps nullable fields to their bitmap, and a one-to-many field
//! is a nested `{ length, offsets, cols, valid }`. `params` is a plain JSON value (`now`, the user's time
//! zone and similar). What the function returns depends on [`Expect`].

use std::time::Duration;

use serde_json::{Map, Value};

use crate::batch::{Batch, ColumnType};
use crate::error::LogicError;

/// One output column a compute declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSpec {
    pub name: String,
    pub ty: ColumnType,
    pub nullable: bool,
}

/// The output shape a call must return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expect {
    /// Computes and onchange-style calls: `{ cols: { <name>: column }, valid?: { <name>: bitmap } }` with
    /// exactly the declared columns, one row per input row. Strings are an array of strings, where
    /// `null` marks a null row of a nullable column; other types take a validity bitmap.
    Columns(Vec<ColumnSpec>),
    /// Constraints: an array of `{ row, message, field? }`, empty when every row passes.
    Violations,
    /// Actions: `{ ops: [{ op: "create", model, values } | { op: "update", model, id, values } |
    /// { op: "delete", model, id }], messages?: [string] }`. The host applies it in a savepoint.
    WriteSet,
    /// Any JSON value (small helper results).
    Json,
}

/// One call of an exported logic function.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub function: String,
    pub input: Batch,
    pub params: Value,
    pub expect: Expect,
    /// CPU deadline of this call; `None` uses [`Limits::cpu`]; clamped to [`Limits::max_cpu`].
    pub cpu: Option<Duration>,
}

impl Call {
    /// A call with `null` params and the default deadline.
    #[must_use]
    pub fn new(function: impl Into<String>, input: Batch, expect: Expect) -> Self {
        Self {
            function: function.into(),
            input,
            params: Value::Null,
            expect,
            cpu: None,
        }
    }

    #[must_use]
    pub fn params(mut self, params: Value) -> Self {
        self.params = params;
        self
    }

    #[must_use]
    pub fn cpu(mut self, cpu: Duration) -> Self {
        self.cpu = Some(cpu);
        self
    }
}

/// A row that failed a constraint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub row: usize,
    pub field: Option<String>,
    pub message: String,
}

/// One write an action asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteOp {
    Create {
        model: String,
        values: Map<String, Value>,
    },
    Update {
        model: String,
        id: i64,
        values: Map<String, Value>,
    },
    Delete {
        model: String,
        id: i64,
    },
}

/// The writes of an action, applied by the host through the normal access path.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WriteSet {
    pub ops: Vec<WriteOp>,
    /// Messages for the user, shown after the writes apply.
    pub messages: Vec<String>,
}

/// A checked result.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Columns(Batch),
    Violations(Vec<Violation>),
    WriteSet(WriteSet),
    Json(Value),
}

/// Resource limits of a runtime and the default deadline of its calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Memory limit of the whole runtime, enforced by the engine's allocator.
    pub memory_bytes: usize,
    /// Maximum JS stack depth in bytes.
    pub stack_bytes: usize,
    /// Largest input batch accepted ([`Batch::byte_size`]).
    pub input_bytes: usize,
    /// Largest result copied out of the engine: the sum of string bytes in output columns, or the JSON
    /// text of other results. Over it is `logic.contract`, so a result can never exhaust host memory.
    pub output_bytes: usize,
    /// Default CPU deadline of a call, and of evaluating the module when it loads.
    pub cpu: Duration,
    /// The longest deadline a call may ask for ([`Call::cpu`] is clamped to it).
    pub max_cpu: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 << 20,
            stack_bytes: 512 << 10,
            input_bytes: 32 << 20,
            output_bytes: 32 << 20,
            cpu: Duration::from_secs(1),
            max_cpu: Duration::from_secs(30),
        }
    }
}

impl Limits {
    /// The deadline of a call that asks for `requested`: the default when it asks for none, never more
    /// than [`Limits::max_cpu`].
    #[must_use]
    pub fn effective_cpu(&self, requested: Option<Duration>) -> Duration {
        requested.unwrap_or(self.cpu).min(self.max_cpu)
    }

    /// Engines read 0 as "no limit", so every limit must be positive.
    ///
    /// # Errors
    /// `logic.input` naming the first limit that is 0.
    pub fn validate(&self) -> Result<(), LogicError> {
        let zero = [
            ("memory_bytes", self.memory_bytes == 0),
            ("stack_bytes", self.stack_bytes == 0),
            ("input_bytes", self.input_bytes == 0),
            ("output_bytes", self.output_bytes == 0),
            ("cpu", self.cpu.is_zero()),
            ("max_cpu", self.max_cpu.is_zero()),
        ];
        match zero.iter().find(|(_, is_zero)| *is_zero) {
            Some((name, _)) => Err(LogicError::input(format!("limit {name} must be positive"))),
            None => Ok(()),
        }
    }
}

/// Checks a constraint result given as JSON. `rows` is the input batch length.
///
/// # Errors
/// `logic.contract` unless the value is an array of `{ row, message, field? }` with `row` an input row
/// and `message` a non-blank string.
pub fn violations_from_json(value: Value, rows: usize) -> Result<Vec<Violation>, LogicError> {
    let Value::Array(items) = value else {
        return Err(LogicError::contract(
            "a constraint must return an array of violations",
        ));
    };
    items
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            let mut obj = object(item, &format!("violation {i}"))?;
            let row = obj
                .remove("row")
                .and_then(|r| r.as_u64())
                .and_then(|r| usize::try_from(r).ok())
                .filter(|&r| r < rows)
                .ok_or_else(|| {
                    LogicError::contract(format!("violation {i}: `row` must be an input row index"))
                })?;
            let message = text(obj.remove("message"), &format!("violation {i}: `message`"))?;
            let field = obj
                .remove("field")
                .map(|f| text(Some(f), &format!("violation {i}: `field`")))
                .transpose()?;
            no_extra(&obj, &format!("violation {i}"))?;
            Ok(Violation {
                row,
                field,
                message,
            })
        })
        .collect()
}

/// Checks an action result given as JSON.
///
/// # Errors
/// `logic.contract` unless the value has the [`Expect::WriteSet`] shape.
pub fn write_set_from_json(value: Value) -> Result<WriteSet, LogicError> {
    let mut root = object(value, "an action result")?;
    let Some(Value::Array(ops)) = root.remove("ops") else {
        return Err(LogicError::contract(
            "an action must return `{ ops: [...] }`",
        ));
    };
    let messages = match root.remove("messages") {
        None => Vec::new(),
        Some(Value::Array(m)) => m
            .into_iter()
            .map(|m| text(Some(m), "`messages` entry"))
            .collect::<Result<_, _>>()?,
        Some(_) => {
            return Err(LogicError::contract(
                "`messages` must be an array of strings",
            ));
        }
    };
    no_extra(&root, "an action result")?;
    let ops = ops
        .into_iter()
        .enumerate()
        .map(|(i, op)| write_op(op, i))
        .collect::<Result<_, _>>()?;
    Ok(WriteSet { ops, messages })
}

fn write_op(value: Value, i: usize) -> Result<WriteOp, LogicError> {
    let at = format!("op {i}");
    let mut obj = object(value, &at)?;
    let kind = text(obj.remove("op"), &format!("{at}: `op`"))?;
    let model = text(obj.remove("model"), &format!("{at}: `model`"))?;
    if !model.contains(':') {
        return Err(LogicError::contract(format!(
            "{at}: `model` must be a model id `<module>:<entity>`"
        )));
    }
    let id = |obj: &mut Map<String, Value>| {
        obj.remove("id")
            .and_then(|v| v.as_i64())
            .filter(|&id| id > 0)
            .ok_or_else(|| LogicError::contract(format!("{at}: `id` must be a positive integer")))
    };
    let values = |obj: &mut Map<String, Value>| match obj.remove("values") {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(LogicError::contract(format!(
            "{at}: `values` must be an object"
        ))),
    };
    let op = match kind.as_str() {
        "create" => WriteOp::Create {
            model,
            values: values(&mut obj)?,
        },
        "update" => WriteOp::Update {
            model,
            id: id(&mut obj)?,
            values: values(&mut obj)?,
        },
        "delete" => WriteOp::Delete {
            model,
            id: id(&mut obj)?,
        },
        _ => {
            return Err(LogicError::contract(format!(
                "{at}: `op` must be create, update or delete"
            )));
        }
    };
    no_extra(&obj, &at)?;
    Ok(op)
}

fn object(value: Value, what: &str) -> Result<Map<String, Value>, LogicError> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(LogicError::contract(format!("{what} must be an object"))),
    }
}

fn text(value: Option<Value>, what: &str) -> Result<String, LogicError> {
    match value {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s),
        _ => Err(LogicError::contract(format!(
            "{what} must be a non-blank string"
        ))),
    }
}

fn no_extra(obj: &Map<String, Value>, what: &str) -> Result<(), LogicError> {
    match obj.keys().next() {
        None => Ok(()),
        Some(key) => Err(LogicError::contract(format!(
            "{what} has an unknown key {key:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::LogicCode;

    fn contract_message<T: std::fmt::Debug>(r: Result<T, LogicError>) -> String {
        match r {
            Err(e) if e.code == LogicCode::Contract => e.message,
            other => panic!("expected logic.contract, got {other:?}"),
        }
    }

    #[test]
    fn violations_parse_and_check_every_field() {
        let ok = violations_from_json(
            json!([{ "row": 1, "message": "too low", "field": "qty" }, { "row": 0, "message": "x" }]),
            2,
        );
        assert_eq!(
            ok,
            Ok(vec![
                Violation {
                    row: 1,
                    field: Some("qty".into()),
                    message: "too low".into()
                },
                Violation {
                    row: 0,
                    field: None,
                    message: "x".into()
                },
            ])
        );
        let cases = [
            (json!({}), "array"),
            (json!([1]), "object"),
            (json!([{ "row": 2, "message": "m" }]), "row"),
            (json!([{ "row": -1, "message": "m" }]), "row"),
            (json!([{ "row": 0, "message": " " }]), "message"),
            (json!([{ "row": 0, "message": "m", "field": 3 }]), "field"),
            (
                json!([{ "row": 0, "message": "m", "extra": 1 }]),
                "unknown key",
            ),
        ];
        for (value, expected) in cases {
            let msg = contract_message(violations_from_json(value, 2));
            assert!(msg.contains(expected), "{msg}");
        }
    }

    #[test]
    fn write_sets_parse_every_op() {
        let ws = write_set_from_json(json!({
            "ops": [
                { "op": "create", "model": "sales:order", "values": { "note": "a" } },
                { "op": "update", "model": "sales:order", "id": 4, "values": {} },
                { "op": "delete", "model": "sales:order", "id": 5 },
            ],
            "messages": ["done"],
        }));
        let mut note = Map::new();
        note.insert("note".into(), json!("a"));
        assert_eq!(
            ws,
            Ok(WriteSet {
                ops: vec![
                    WriteOp::Create {
                        model: "sales:order".into(),
                        values: note
                    },
                    WriteOp::Update {
                        model: "sales:order".into(),
                        id: 4,
                        values: Map::new()
                    },
                    WriteOp::Delete {
                        model: "sales:order".into(),
                        id: 5
                    },
                ],
                messages: vec!["done".into()],
            })
        );
        assert_eq!(
            write_set_from_json(json!({ "ops": [] })),
            Ok(WriteSet::default())
        );
    }

    #[test]
    fn write_sets_refuse_malformed_shapes() {
        let op = |o: Value| json!({ "ops": [o] });
        let cases = [
            (json!([]), "must be an object"),
            (json!({}), "ops"),
            (json!({ "ops": [], "messages": "x" }), "messages"),
            (json!({ "ops": [], "messages": [1] }), "messages"),
            (json!({ "ops": [], "other": 1 }), "unknown key"),
            (
                op(json!({ "op": "create", "model": "order", "values": {} })),
                "model id",
            ),
            (
                op(json!({ "op": "upsert", "model": "a:b" })),
                "create, update or delete",
            ),
            (
                op(json!({ "op": "create", "model": "a:b", "values": [] })),
                "values",
            ),
            (
                op(json!({ "op": "update", "model": "a:b", "id": 0, "values": {} })),
                "positive",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": "1" })),
                "positive",
            ),
            (
                op(json!({ "op": "delete", "model": "a:b", "id": 1, "x": 1 })),
                "unknown key",
            ),
            (op(json!({ "model": "a:b" })), "`op`"),
        ];
        for (value, expected) in cases {
            let msg = contract_message(write_set_from_json(value));
            assert!(msg.contains(expected), "{msg}");
        }
    }

    #[test]
    fn call_builder_and_default_limits() {
        let call = Call::new("f", Batch::new(0), Expect::Json)
            .params(json!({ "now": 1 }))
            .cpu(Duration::from_millis(5));
        assert_eq!(call.cpu, Some(Duration::from_millis(5)));
        assert_eq!(call.params, json!({ "now": 1 }));
        let limits = Limits::default();
        assert!(limits.memory_bytes > limits.stack_bytes && limits.cpu > Duration::ZERO);
        assert_eq!(limits.validate(), Ok(()));
    }

    #[test]
    fn deadlines_are_clamped_to_the_maximum() {
        let limits = Limits::default();
        assert_eq!(limits.effective_cpu(None), limits.cpu);
        assert_eq!(
            limits.effective_cpu(Some(Duration::from_millis(5))),
            Duration::from_millis(5)
        );
        assert_eq!(limits.effective_cpu(Some(Duration::MAX)), limits.max_cpu);
    }

    #[test]
    fn zero_limits_are_refused() {
        type Zero = fn(&mut Limits);
        let cases: [(&str, Zero); 6] = [
            ("memory_bytes", |l| l.memory_bytes = 0),
            ("stack_bytes", |l| l.stack_bytes = 0),
            ("input_bytes", |l| l.input_bytes = 0),
            ("output_bytes", |l| l.output_bytes = 0),
            ("cpu", |l| l.cpu = Duration::ZERO),
            ("max_cpu", |l| l.max_cpu = Duration::ZERO),
        ];
        for (name, zero) in cases {
            let mut limits = Limits::default();
            zero(&mut limits);
            let err = limits
                .validate()
                .map_err(|e| (e.code, e.message.contains(name)));
            assert_eq!(err, Err((LogicCode::Input, true)), "{name}");
        }
    }
}
