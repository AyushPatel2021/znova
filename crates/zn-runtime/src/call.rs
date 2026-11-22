//! What a call sends and what it must return. Engine-neutral: every adapter takes a [`Call`] and returns an
//! [`Output`] checked against the call's [`Expect`].
//!
//! A logic function is called as `fn(batch, params)`. `batch` is `{ length, cols, valid }`: `cols` maps
//! each declared field to its column, `valid` maps nullable fields to their bitmap, and a one-to-many field
//! is a nested `{ length, offsets, cols, valid }`. `params` is a plain JSON value (`now`, the user's time
//! zone and similar). What the function returns depends on [`Expect`].

mod json;
mod limits;
mod write_set;

use std::time::Duration;

use serde_json::{Map, Value};

use crate::batch::{Batch, ColumnType};
pub(crate) use json::json_cost;
pub use json::violations_from_json;
pub use limits::Limits;
pub use write_set::{Labels, write_set_from_json};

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
    /// Actions: `{ ops: [{ op: "create", model, tmp?, values } | { op: "update", model, id, values } |
    /// { op: "delete", model, id }], messages?: [string] }`. An `id` is a positive safe integer, its
    /// decimal text, or `{ tmp: "<label>" }` naming the record an earlier `create` with that `tmp` makes
    /// (see [`Labels`]). The host applies it in a savepoint.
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
        /// A label later ops of the same set use, as `{ "tmp": "<label>" }`, for the new record's id.
        tmp: Option<String>,
        /// Field values as JSON. A `ref` value or `ref_many` entry may be `{ "tmp": "<label>" }`; the host
        /// resolves it with [`Labels::id`], knowing which fields are references.
        values: Map<String, Value>,
    },
    Update {
        model: String,
        id: IdRef,
        values: Map<String, Value>,
    },
    Delete {
        model: String,
        id: IdRef,
    },
}

/// An id where a write set expects one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdRef {
    /// A stored record.
    Id(i64),
    /// The record the `create` op with this `tmp` label makes, earlier in the same set.
    Tmp(String),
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn call_builder_sets_params_and_deadline() {
        let call = Call::new("f", Batch::new(0), Expect::Json);
        assert_eq!((call.params.clone(), call.cpu), (Value::Null, None));
        let call = call
            .params(json!({ "now": 1 }))
            .cpu(Duration::from_millis(5));
        assert_eq!(call.cpu, Some(Duration::from_millis(5)));
        assert_eq!(call.params, json!({ "now": 1 }));
    }
}
