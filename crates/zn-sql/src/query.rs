//! The query model: the only input from which SQL text is produced.
//!
//! The engine resolves filters, access rules and paths into these types; this crate renders them.
//! Tenant isolation is structural: every `Select`, `Update` and `Delete` carries a [`TenantId`], and the
//! renderer adds `<alias>.tenant_id = $n` for every table reference, including tables inside
//! `Exists` subqueries. No value of these types can express a statement without that predicate.

use crate::ident::Ident;

/// The tenant a statement is scoped to. Rendered as a bound parameter, never inlined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TenantId(pub i64);

/// A table in a statement, with the alias every column reference uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRef {
    pub table: Ident,
    pub alias: Ident,
}

/// `<alias>.<column>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Col {
    pub alias: Ident,
    pub column: Ident,
}

/// A value bound as a query parameter. Values are never interpolated into SQL text.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    /// Exact decimal in canonical string form (`-12.3400`); bound as `numeric`.
    Decimal(String),
    /// ISO date `YYYY-MM-DD`; bound as `date`.
    Date(String),
    /// RFC 3339 instant; bound as `timestamptz`.
    Timestamp(String),
    Json(serde_json::Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// A boolean condition. `Ne` follows two-valued logic: a NULL column is "not equal" to any value,
/// unlike raw SQL `<>`; the renderer emits `IS DISTINCT FROM` for it.
#[derive(Debug, Clone, PartialEq)]
pub enum Cond {
    True,
    False,
    Cmp {
        col: Col,
        op: CmpOp,
        value: Value,
    },
    /// An empty list renders as `False` (negated: `True`). Negated, it is SQL `NOT IN`: a NULL column
    /// matches neither form, so the engine adds `IsNull` where its semantics include those rows.
    In {
        col: Col,
        values: Vec<Value>,
        negated: bool,
    },
    IsNull {
        col: Col,
        negated: bool,
    },
    /// `pattern` uses `%` and `_` wildcards; the engine escapes `%`, `_` and `\` in user text with a
    /// backslash, and the renderer always writes `ESCAPE E'\\'`.
    Like {
        col: Col,
        pattern: String,
        case_insensitive: bool,
        negated: bool,
    },
    And(Vec<Cond>),
    Or(Vec<Cond>),
    Not(Box<Cond>),
    /// `EXISTS (SELECT 1 FROM <table> WHERE <table>.tenant_id = $tenant AND <join> AND <filter>)`.
    Exists(Box<Exists>),
}

/// A correlated subquery used for related-record paths such as `stage.name`.
#[derive(Debug, Clone, PartialEq)]
pub struct Exists {
    pub from: TableRef,
    /// Join to the outer row, e.g. `inner.id = outer.stage`. Combined with `filter` by AND.
    pub join: Vec<(Col, Col)>,
    pub filter: Cond,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderBy {
    pub col: Col,
    pub dir: Dir,
    /// `true` renders `NULLS FIRST`, `false` renders `NULLS LAST`.
    pub nulls_first: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    pub tenant: TenantId,
    pub from: TableRef,
    pub columns: Vec<Col>,
    pub filter: Cond,
    pub order: Vec<OrderBy>,
    /// Bound as a parameter. The engine caps it; the renderer rejects values above `MAX_LIMIT`.
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agg {
    Count,
    Sum,
    Min,
    Max,
    Avg,
}

/// `SELECT <group>, <agg(col)>... FROM ... WHERE ... GROUP BY <group>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Aggregate {
    pub tenant: TenantId,
    pub from: TableRef,
    pub group_by: Vec<Col>,
    /// `None` column means `count(*)`.
    pub measures: Vec<(Agg, Option<Col>)>,
    pub filter: Cond,
    pub limit: Option<u32>,
}

/// Multi-row insert. `tenant_id` is written by the renderer, never supplied as a column.
#[derive(Debug, Clone, PartialEq)]
pub struct Insert {
    pub tenant: TenantId,
    pub table: Ident,
    pub columns: Vec<Ident>,
    /// Every row has exactly `columns.len()` values; `None` is SQL NULL.
    pub rows: Vec<Vec<Option<Value>>>,
    pub returning: Vec<Ident>,
}

/// Batched update: one statement sets per-row values, `UPDATE ... FROM (VALUES ...)` keyed by `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub tenant: TenantId,
    pub from: TableRef,
    pub columns: Vec<Ident>,
    /// `(id, values)`; each `values` has exactly `columns.len()` entries.
    pub rows: Vec<(i64, Vec<Option<Value>>)>,
    /// Access-rule condition the target rows must also satisfy. Callers compare the affected row
    /// count with `rows.len()` to detect denied rows.
    pub filter: Cond,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Delete {
    pub tenant: TenantId,
    pub from: TableRef,
    pub ids: Vec<i64>,
    pub filter: Cond,
}

/// Rendered SQL plus its parameters, in `$1..$n` order.
#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    pub sql: String,
    pub params: Vec<Option<Value>>,
}
