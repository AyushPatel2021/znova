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
pub use write_set::{
    Labels, MAX_ADDRESS, MAX_MAIL_EXTRA, MAX_MAIL_KEY, is_address, is_format, write_set_from_json,
};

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
    /// Computes and edit-handler calls: `{ cols: { <name>: column }, valid?: { <name>: bitmap } }` with
    /// exactly the declared columns, one row per input row. Strings are an array of strings, where
    /// `null` marks a null row of a nullable column; other types take a validity bitmap.
    Columns(Vec<ColumnSpec>),
    /// Constraints: an array of `{ row, message, field? }`, empty when every row passes.
    Violations,
    /// Actions: `{ ops: [{ op: "create", model, tmp?, values } | { op: "update", model, id, values } |
    /// { op: "delete", model, id } | { op: "send_mail", mail, record, to?, cc?, bcc?, key?, at? }],
    /// messages?: [string] }`. An `id` is a positive safe integer, its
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
    /// Mail to send after commit (`ctx.after.mail`, docs/decisions.md section 4 "Mail definitions"):
    /// the host checks the definition, the caller's roles and the record, and queues the send in the
    /// action's transaction, so a rolled-back action sends nothing.
    SendMail {
        /// The definition, `<module>:<name>`.
        mail: String,
        /// The record the mail is about: a stored id or a record an earlier `create` made.
        record: IdRef,
        /// Extra addresses, at most [`MAX_MAIL_EXTRA`] over `to`, `cc` and `bcc` together; only for
        /// a caller holding the definition's `extra` role.
        to: Vec<String>,
        cc: Vec<String>,
        bcc: Vec<String>,
        /// Idempotency key, at most [`MAX_MAIL_KEY`] characters: a repeated key sends nothing new.
        key: Option<String>,
        /// Send not before this time, epoch milliseconds (UTC), as datetimes cross.
        at: Option<i64>,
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
    /// The screen the answer opens (`ctx.open`, docs/decisions.md 2.2 and 4.5), its shape checked:
    /// the host judges it against the action's targets and the registry before any op applies.
    pub open: Option<Open>,
}

/// A checked result.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Columns(Batch),
    Violations(Vec<Violation>),
    WriteSet(WriteSet),
    Json(Value),
}

// ── the screen an action's answer opens (docs/decisions.md 2.2, 4.5) | #919 ──

/// The screen a write set opens, as the logic gave it: shape only. Which of `id` and `filter` it may
/// give together, whether the model, view and target exist and are allowed, and whether a `tmp`
/// label is declared are the host's to judge (`ZN-L630`-`ZN-L632`).
#[derive(Debug, Clone, PartialEq)]
pub struct Open {
    /// `<module>:<entity>`; `None`: the action's model.
    pub model: Option<String>,
    /// One record: a stored id or the record a `create` of the set makes.
    pub id: Option<IdRef>,
    /// A list narrowed by this filter JSON (the filter AST), compiled by the host.
    pub filter: Option<Value>,
    /// The view, `<module>:<name>`; `None`: the client picks.
    pub view: Option<String>,
    /// One of the action's declared targets; `None`: the client applies the declared order.
    pub target: Option<String>,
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
