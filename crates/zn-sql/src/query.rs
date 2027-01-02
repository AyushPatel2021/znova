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
    /// `col IN (values)`, bound as one array parameter (`col = ANY($n::type[])`).
    ///
    /// - Empty list: `In []` renders `FALSE`; `NOT IN []` (`negated: true`) renders `TRUE`.
    /// - Negated, it is plain SQL `NOT IN` (`col <> ALL($n::type[])`) with no `IS NOT TRUE` wrapping:
    ///   a NULL column matches neither form. The engine always adds `OR col IS NULL` itself where
    ///   its two-valued semantics include those rows.
    In {
        col: Col,
        values: Vec<Value>,
        negated: bool,
    },
    IsNull {
        col: Col,
        negated: bool,
    },
    /// `col LIKE pattern` (`ILIKE` when `case_insensitive`). `pattern` uses `%` and `_` wildcards and
    /// arrives backslash-escaped from the engine: a literal `%`, `_` or `\` in user text is `\%`, `\_`
    /// or `\\`. The renderer always emits an explicit backslash escape clause, written `ESCAPE E'\\'`
    /// (an E-string, so it is one backslash under every `standard_conforming_strings` setting).
    /// Negated, it renders `(col LIKE pattern ESCAPE ...) IS NOT TRUE`, so NULL rows match.
    Like {
        col: Col,
        pattern: String,
        case_insensitive: bool,
        negated: bool,
    },
    And(Vec<Cond>),
    Or(Vec<Cond>),
    /// Renders `(<c>) IS NOT TRUE`, never a bare `NOT`. Filters are two-valued: `Not(owner = 7)` keeps
    /// rows where `owner` is NULL, matching `Ne` (`IS DISTINCT FROM`). `Not` of a constant folds.
    /// Directly around an `Exists`, which is never null, it renders `NOT EXISTS (...)` in a statement
    /// that neither locks nor writes a row, for the anti join.
    Not(Box<Cond>),
    /// `EXISTS (SELECT 1 FROM <table> AS <alias> WHERE <alias>.tenant_id = $tenant AND
    /// <alias>.tenant_id = <outer>.tenant_id AND <join> AND <filter>)`, where `<outer>` is the nearest
    /// enclosing alias. The tenant join lets the planner use the composite keys.
    Exists(Box<Exists>),
    /// A row comparison, `(c1, c2, ...) <op> ($1, $2, ...)`: the columns in order against the values
    /// in order, compared lexicographically the way SQL compares rows (`docs/decisions.md` section 3
    /// "Continuations"). Postgres serves it as one index condition on an index over the columns in
    /// that order (ascending for `>`, read backwards or descending for `<`), where the equivalent
    /// `OR` of the terms only bounds the first column. Under SQL's rules a null on either side makes
    /// the comparison unknown at the first pair it reaches, so the row never matches: use it only
    /// over columns that hold no nulls. `Ne` renders `IS DISTINCT FROM` as for one column. An empty
    /// list is refused (`ZN-S302`); one pair renders as a parenthesised comparison; keyset never builds
    /// one.
    Row {
        terms: Vec<(Col, Value)>,
        op: CmpOp,
    },
    /// A row membership, `(c1, c2, ...) IN (SELECT * FROM unnest($a::t1[], $b::t2[], ...))`: the
    /// columns in order are one of `rows`, each row a value per column. One array parameter per
    /// column whatever the row count; every value of a column is one kind. The version guard of
    /// an import or an undo is `(id, version) IN (...)` (docs/decisions.md 3.1 "Undo"): a record
    /// matches only at the version the caller read. An empty `rows` renders `FALSE`; no column,
    /// a row of another width, a column of mixed kinds or more than
    /// [`crate::render::MAX_ROW_IN_ROWS`] rows is refused (`ZN-S302`, `ZN-S303`, `ZN-S308`,
    /// `ZN-S314`). As in SQL, a null on either side never matches: use it over columns that hold
    /// no nulls.
    RowIn {
        cols: Vec<Col>,
        rows: Vec<Vec<Value>>,
    },
    /// `col <op> timezone($zone::text, $local::timestamp)`: the column against a local time in a
    /// time zone, the instant resolved by Postgres's own zone data (`crate::render` `bucket.rs`;
    /// docs/decisions.md 7.1 "A date's midnight in its own offset"). SQL only: a [`LocalTime`] is
    /// no [`Value`], so no row, parameter or Rust evaluator holds one; only the renderer reads it.
    /// `Ne` renders `IS DISTINCT FROM`, as for [`Cond::Cmp`].
    Local {
        col: Col,
        op: CmpOp,
        at: LocalTime,
    },
    /// A condition about delete jobs on a row of the enclosing statement ([`CascadeTerm`]: the
    /// rows a job's records hide, the `ZN-H446` probe), rendered by zn-sql alone from the job
    /// tables' constants (docs/decisions.md 2.2 "Deletes too big for one request", part 3b).
    Cascade(Box<CascadeTerm>),
}

/// A correlated subquery used for related-record paths such as `group.name`.
#[derive(Debug, Clone, PartialEq)]
pub struct Exists {
    pub from: TableRef,
    /// Join to the outer row, e.g. `inner.id = outer.group`. Combined with `filter` by AND.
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
    /// Columns of `from` shown on some rows only: as a group key a hidden value is null, and a
    /// measure leaves it out.
    pub masks: Vec<Mask>,
}

/// Multi-row insert. `tenant_id` is written by the renderer, never supplied as a column.
#[derive(Debug, Clone, PartialEq)]
pub struct Insert {
    pub tenant: TenantId,
    pub table: Ident,
    /// The alias the `computed` expressions name the new row by (the engine passes `t0`). Never
    /// written into the statement: the renderer maps it to the row being inserted. Unused without
    /// `computed`.
    pub alias: Ident,
    pub columns: Vec<Ident>,
    /// Same-row formula columns, computed inside the statement from the row's values, in order (one
    /// may read an earlier one). An `Expr::Col` on `alias` must name a column in `columns` or one
    /// earlier here (`ZN-S312`).
    pub computed: Vec<(Ident, Expr)>,
    /// Every row has exactly `columns.len()` values; `None` is SQL NULL.
    pub rows: Vec<Vec<Option<Value>>>,
    pub returning: Vec<Ident>,
    /// The money columns this insert writes, each checked against its currency's decimals in the
    /// statement (`zn_money_fit`, docs/decisions.md 7.20 part 4). Every write path fills it, empty
    /// for a model without money; a field, never an argument, so no path can leave it out.
    pub money: Vec<Fit>,
}

/// Batched update: one statement sets per-row values, `UPDATE ... FROM (VALUES ...)` keyed by `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub tenant: TenantId,
    pub from: TableRef,
    pub columns: Vec<Ident>,
    /// Same-row formula columns, set in the same statement after `columns`, in order (one may read
    /// an earlier one). An `Expr::Col` on `from.alias` reads the new value of a column in `columns`,
    /// an earlier computed column's expression, or else the stored value.
    pub computed: Vec<(Ident, Expr)>,
    /// `(id, values)`; each `values` has exactly `columns.len()` entries.
    pub rows: Vec<(i64, Vec<Option<Value>>)>,
    /// Access-rule condition the target rows must also satisfy. Callers compare the affected row
    /// count with `rows.len()` to detect denied rows.
    pub filter: Cond,
    /// Columns whose values before this update each updated row returns, after its id
    /// (`RETURNING old`, Postgres 18), in the same statement: what an import's ledger keeps for
    /// undo (docs/decisions.md 3.1). Empty: nothing is returned and the answer is a count.
    pub old: Vec<Ident>,
    /// The money columns of the table that this update must keep fitting their currency's decimals
    /// (docs/decisions.md 7.20 part 4): one written here is checked (`zn_money_fit`), and one not
    /// written whose currency column is written is re-fitted to the new currency. Empty for a model
    /// without money.
    pub money: Vec<Fit>,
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

/// Removes rows of a `ref_many` link table, `(tenant_id, source, target)`: the links from one source
/// record to the listed targets. Like every statement it carries its tenant, so it can only remove the
/// tenant's own links. Access is the caller's job: the engine checks the source record's update scope
/// before building one. Adding links is an [`InsertLinks`] (or a plain [`Insert`] of `(source, target)`
/// rows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteLinks {
    pub tenant: TenantId,
    /// The link table.
    pub table: Ident,
    /// Its source and target columns (`zn_engine::physical::LINK_SOURCE` / `LINK_TARGET`).
    pub source: Ident,
    pub target: Ident,
    /// The record the links start from.
    pub source_id: i64,
    /// Bound as one array parameter whatever their number; must not be empty.
    pub target_ids: Vec<i64>,
}

/// One screen's read as one statement: the root rows, the record each `ref` column names (joined
/// under the target's read scope, so an unreadable one comes back as no id), the related rows of each
/// record nested as one array per record (capped), and a capped count of every root row the filter
/// matches. Rendered by [`crate::render::read`] / [`crate::render::scoped_read`]; run with
/// [`crate::Db::read`] or [`crate::Tx::read`], which decode the answer into a
/// [`crate::db::ReadRows`].
///
/// Aliases must be unique along every nesting chain (the renderer refuses a shadowing one,
/// `ZN-S304`). Join aliases use names the engine's compiler never gives an `Exists` table (it uses
/// `t0`, `t1`, ...), so a condition rebased onto a join alias ([`Cond::rebase`]) cannot capture
/// another table's columns.
#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    /// The root rows: table, columns, filter (the caller's scope), order, page.
    pub root: Select,
    /// The records the root rows' `ref` columns name.
    pub refs: Vec<RefJoin>,
    /// The files the root rows' `file` columns name, with their blobs.
    pub files: Vec<FileJoin>,
    /// Related rows per root row (`children`, `ref_many` links).
    pub nested: Vec<Nested>,
    /// `Some(cap)`: also count the root rows `root.filter` matches, ignoring the page, stopping
    /// after `cap + 1`; the answer says whether the cap was passed. At most
    /// [`crate::render::MAX_LIMIT`].
    pub count: Option<u32>,
    /// The names the answer is written under, where the caller writes it as JSON (only their
    /// lengths count: the answer's size, `db/read/size.rs`). Never part of the statement.
    pub names: Names,
    /// The rows after a keyset cursor, kept apart from `root.filter` so the renderer may read them
    /// as branches (`Keyset`); `None` on a first page and wherever the keyset sits in the filter.
    /// Boxed: most reads have none, and a [`Read`] travels inside a write wave's items.
    pub keyset: Option<Box<Keyset>>,
    /// The conditions of an `OR` among `root.filter`'s conjuncts, each served in the page's order by
    /// an index of its own (`docs/decisions.md` section 5 "Indexes for declared paths", *One branch
    /// per rule*): two or more, on a page cut first without an offset and ordered last by `id`, the
    /// page reads one ordered, limited branch per arm, `root.filter` with that `OR` replaced by the
    /// arm, and keeps the first rows of their union once each. The renderer finds the `OR` itself and
    /// reads the filter whole when it holds none whose conditions are exactly these, in order, so a
    /// branch never reads a row the filter would not. Empty (or one) reads the filter whole, as does
    /// the count.
    pub arms: Vec<Cond>,
    /// Columns of `root.from` shown on some rows only, whichever part of the read names them.
    pub masks: Vec<Mask>,
}

/// `LEFT JOIN <from> ON <from>.tenant_id = $1 AND <from>.tenant_id = <parent>.tenant_id AND
/// <from>.id = <column> AND <filter>`: the record a `ref` column names, only when `filter` (the
/// target's read scope, rebased onto `from.alias`) lets the caller read it. Its `id` comes back
/// `NULL` otherwise, which is how an unreadable reference is hidden; `display` is the target's
/// display column, returned beside it.
#[derive(Debug, Clone, PartialEq)]
pub struct RefJoin {
    /// The parent column holding the target id (`t0.customer`, or a nested row's column).
    pub column: Col,
    pub from: TableRef,
    pub filter: Cond,
    pub display: Option<Ident>,
    /// `true` renders an inner `JOIN`: the parent row is dropped when the target is unreadable
    /// (the target of a `ref_many` link row).
    pub inner: bool,
}

/// Related rows of each root row, as one array per root row, in `order`, at most `cap` of them:
/// `LEFT JOIN LATERAL (SELECT array_agg(ROW(...) ORDER BY ...) FROM (SELECT <columns>, <refs> FROM
/// <from> [joins] WHERE <from>.tenant_id = $1 AND <from>.tenant_id = <parent>.tenant_id AND
/// <join.0> = <join.1> AND <filter> ORDER BY <order> LIMIT cap + 1) ...) ON true`. The answer
/// carries at most `cap` rows and says whether there were more.
#[derive(Debug, Clone, PartialEq)]
pub struct Nested {
    pub from: TableRef,
    /// Columns of `from` (or of its refs' aliases) per related row.
    pub columns: Vec<Col>,
    /// `(inner, outer)`: the related row's column and the root column it must equal, e.g.
    /// `(n1.order, t0.id)` for `children`, `(n2.source, t0.id)` for a link table.
    pub join: (Col, Col),
    /// The related model's read scope rebased onto `from.alias` (`Cond::True` for a link table,
    /// whose rows are reached through the source record).
    pub filter: Cond,
    /// The records the related rows' `ref` columns name.
    pub refs: Vec<RefJoin>,
    /// The files the related rows' `file` columns name, with their blobs.
    pub files: Vec<FileJoin>,
    /// Should end in a unique column so the cut at `cap` is stable.
    pub order: Vec<OrderBy>,
    /// At most [`crate::render::MAX_LIMIT`].
    pub cap: u32,
    /// Columns of `from` shown on some rows only, whichever part of the list names them.
    pub masks: Vec<Mask>,
}

/// The byte lengths of the names a [`Read`]'s answer is written under, when the caller writes it
/// as JSON: a field keeps its name when it is renamed, its column does not, so a key may be longer
/// than its column's name. A length of 0, or one missing, stands for the column's own name (a
/// value written under no key, such as a sort key read for a cursor, counts it all the same).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Names {
    /// Per root column.
    pub root: Vec<u32>,
    /// Per nested read, in order.
    pub nested: Vec<NestedNames>,
}

/// The names of one nested read's answer ([`Names`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NestedNames {
    /// The list's own key; 0 for the longest a name can be.
    pub list: u32,
    /// Per column of its rows.
    pub columns: Vec<u32>,
}

impl Cond {
    /// The same condition with every column on alias `from` moved to `to`: a scope compiled at the
    /// root alias, placed on a joined table. Tables of `Exists` subqueries keep their own aliases.
    #[must_use]
    pub fn rebase(&self, from: &Ident, to: &Ident) -> Self {
        let col = |c: &Col| Col {
            alias: if c.alias == *from {
                to.clone()
            } else {
                c.alias.clone()
            },
            column: c.column.clone(),
        };
        match self {
            Self::True | Self::False => self.clone(),
            Self::Cmp { col: c, op, value } => Self::Cmp {
                col: col(c),
                op: *op,
                value: value.clone(),
            },
            Self::Local { col: c, op, at } => Self::Local {
                col: col(c),
                op: *op,
                at: at.clone(),
            },
            Self::In {
                col: c,
                values,
                negated,
            } => Self::In {
                col: col(c),
                values: values.clone(),
                negated: *negated,
            },
            Self::IsNull { col: c, negated } => Self::IsNull {
                col: col(c),
                negated: *negated,
            },
            Self::Like {
                col: c,
                pattern,
                case_insensitive,
                negated,
            } => Self::Like {
                col: col(c),
                pattern: pattern.clone(),
                case_insensitive: *case_insensitive,
                negated: *negated,
            },
            Self::And(cs) => Self::And(cs.iter().map(|c| c.rebase(from, to)).collect()),
            Self::Or(cs) => Self::Or(cs.iter().map(|c| c.rebase(from, to)).collect()),
            Self::Not(c) => Self::Not(Box::new(c.rebase(from, to))),
            Self::Exists(e) => Self::Exists(Box::new(Exists {
                from: e.from.clone(),
                join: e.join.iter().map(|(a, b)| (col(a), col(b))).collect(),
                filter: e.filter.rebase(from, to),
            })),
            Self::Row { terms, op } => Self::Row {
                terms: terms.iter().map(|(c, v)| (col(c), v.clone())).collect(),
                op: *op,
            },
            Self::RowIn { cols, rows } => Self::RowIn {
                cols: cols.iter().map(col).collect(),
                rows: rows.clone(),
            },
            Self::Cascade(t) => Self::Cascade(Box::new(t.map_cols(&col))),
        }
    }
}

/// How a decimal with more digits than its scale is cut (`@znova/sdk/decimal` `Rounding`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Rounding {
    /// Half away from zero.
    #[default]
    HalfUp,
    /// Half to the even neighbour.
    HalfEven,
    /// Toward zero.
    Down,
    /// Away from zero.
    Up,
    /// Toward negative infinity.
    Floor,
    /// Toward positive infinity.
    Ceiling,
}

/// An exact decimal expression on the row of the statement's table (docs/decisions.md 4, formula
/// computes). Every value is `numeric`; a NULL operand makes the result NULL; nothing is rounded
/// except where a node says so. Rendered by `render/expr.rs`.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// A `numeric` or `int8` column of a table in scope, read as `numeric`. `stored` is the
    /// column's declared type: a new value of the statement's own row (a same-row formula's input)
    /// is read as that type stores it, so the formula gives the digits a later `Recompute` over the
    /// stored row gives.
    Col { col: Col, stored: Stored },
    /// A decimal literal in canonical form (`-?(0|[1-9][0-9]*)(\.[0-9]+)?`), bound as one `numeric`
    /// parameter; any other text is refused (`ZN-S313`).
    Lit(String),
    /// Exact sum (scale: the larger of the two).
    Add(Box<Expr>, Box<Expr>),
    /// Exact difference (scale: the larger of the two).
    Sub(Box<Expr>, Box<Expr>),
    /// Exact product (scale: the sum of the two).
    Mul(Box<Expr>, Box<Expr>),
    /// The exact quotient cut to `scale` by `mode`; NULL when `den` is zero.
    Div {
        num: Box<Expr>,
        den: Box<Expr>,
        scale: Scale,
        mode: Rounding,
    },
    /// `arg` with exactly `scale` decimals, cut by `mode` (zero-padded when it has fewer).
    Round {
        arg: Box<Expr>,
        scale: Scale,
        mode: Rounding,
    },
    /// A value of the record a `ref` column names, read as the framework (no read scope: computes
    /// read trusted, decisions 2.2); NULL when the column is NULL.
    Related(Box<Related>),
    /// The sum of `of` over related rows, NULL terms skipped, 0 over none.
    Sum(Box<Sum>),
    /// `value` with its currency's decimals at hand: every [`Scale::Currency`] cut inside it cuts to
    /// the decimals of the currency `currency` names, read once per row (docs/decisions.md 7.20
    /// part 5). The innermost one wins.
    Money(Box<Money>),
}

/// `(SELECT <value> FROM <from> WHERE <from>.tenant_id = $1 AND <from>.tenant_id =
/// <column's table>.tenant_id AND <from>.id = <column>)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Related {
    /// The `ref` column on the outer row.
    pub column: Col,
    pub from: TableRef,
    /// On `from.alias`; may itself be `Related` (a path of several hops).
    pub value: Expr,
}

/// Which rows a [`Sum`] adds up.
#[derive(Debug, Clone, PartialEq)]
pub enum Rows {
    /// `children`: rows of `from` whose `inverse` column holds the outer row's `id`.
    Children { from: TableRef, inverse: Ident },
    /// `ref_many`: rows of `from` linked from the outer row through `link` (`source`, `target`).
    Links {
        link: TableRef,
        source: Ident,
        target: Ident,
        from: TableRef,
    },
}

/// `coalesce(sum(<of>), 0)` over the rows `rows` picks for the outer row.
#[derive(Debug, Clone, PartialEq)]
pub struct Sum {
    pub rows: Rows,
    /// On the related table's alias.
    pub of: Expr,
    /// The run-time currency check of a sum of the rows' money (docs/decisions.md 7.20 part 5,
    /// "Mixing, at run time"); `None` for a sum whose term reads no money.
    pub mix: Option<Mix>,
}

/// Recomputes formula columns of the rows `rows` picks, writing only rows whose value changes:
/// a child aggregate after its children were written, or a formula whose inputs another statement
/// of the same transaction changed. Leaves `version`, `updated_at` and `updated_by` alone (a
/// recompute is no user's edit, decisions 2.2). Returns the ids of the rows it changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Recompute {
    pub tenant: TenantId,
    pub from: TableRef,
    /// In dependency order: a later expression may read an earlier column (it reads the new value).
    pub set: Vec<(Ident, Expr)>,
    /// The rows to recompute, on `from.alias` (`id = ANY(...)`, or a walk back as `Exists`).
    pub rows: Cond,
}

/// The declared type of a formula input column: how Postgres stores a value written to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Stored {
    /// `int8`, or `numeric` without a type modifier (`money`): stored as written.
    #[default]
    Exact,
    /// `numeric(precision, scale)`: stored rounded half up to `scale` decimals, refused (`22003`)
    /// above `precision` digits. `precision` is at least 1 (`ZN-S312` otherwise).
    Fixed { precision: u8, scale: u8 },
}

impl Expr {
    /// A column whose declared type stores values as written ([`Stored::Exact`]).
    #[must_use]
    pub fn col(col: Col) -> Self {
        Self::Col {
            col,
            stored: Stored::Exact,
        }
    }
}

/// Most values one read answer may hold ([`Read::cells`]) unless the pool sets another bound
/// ([`crate::DbConfig::answer_cells`], the server's `ZN_ANSWER_CELLS`). A read above the pool's
/// bound is refused before it is sent (`ZN-S332`, [`crate::Db::read`], [`crate::Tx::read`]); callers
/// cut their pages to it first, so no data is ever refused for being large: about 4-8 MB of JSON at typical widths.
/// A form (one record, 3 nested fields of 1,000 rows of 10 values) is about 30,000; the default list
/// page (80 rows of 40 columns) 3,200 plus its refs. An export or report that needs more reads in keyset
/// pages, each within it.
pub const MAX_ANSWER_CELLS: u64 = 250_000;

impl Read {
    /// Most values the answer can hold, as the statement sends them and the decoder reads them
    /// (`render/read.rs`, `db/read.rs`). Per root row: its columns, two per ref (id and display, an
    /// upper bound: a ref without a display sends one), one for each nested field's array, and per
    /// nested field `cap + 1` related rows (one more than the cap is read to learn whether the list
    /// was cut) of their columns and two per ref; one per mask of each; with a count, two more per row (the count and the
    /// page marker). Times the page: the smaller of `root.limit` and the number of ids a point read
    /// lists at the top of its filter (`<root>.id = v` is one, `<root>.id IN (...)` the list's
    /// length); with a count an empty page still sends one row, so the page is at least one. A range
    /// read without a limit has no bound and counts as `u64::MAX`. Saturates instead of overflowing,
    /// so the result only ever errs on the large side.
    #[must_use]
    pub fn cells(&self) -> u64 {
        let nested = self.nested.iter().fold(0u64, |sum, n| {
            let rows = u64::from(n.cap).saturating_add(1);
            sum.saturating_add(1)
                .saturating_add(rows.saturating_mul(width(
                    n.columns.len() + n.masks.len(),
                    n.refs.len(),
                    n.files.len(),
                )))
        });
        let lead = if self.count.is_some() { 2 } else { 0 };
        let own = self.root.columns.len() + self.masks.len();
        let row = width(own, self.refs.len(), self.files.len())
            .saturating_add(nested)
            .saturating_add(lead);
        let page = match (self.root.limit, picked_ids(&self.root)) {
            (Some(limit), Some(ids)) => u64::from(limit).min(ids),
            (Some(limit), None) => u64::from(limit),
            (None, Some(ids)) => ids,
            (None, None) => u64::MAX,
        };
        let page = if self.count.is_some() {
            page.max(1)
        } else {
            page
        };
        page.saturating_mul(row)
    }
}

/// Values per row: one per column, two per ref, [`FILE_WIDTH`] per file.
fn width(columns: usize, refs: usize, files: usize) -> u64 {
    let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    wide(columns)
        .saturating_add(wide(refs).saturating_mul(2))
        .saturating_add(wide(files).saturating_mul(wide(FILE_WIDTH)))
}

/// The most rows `q`'s filter can pick by id: the smallest id list among `<root>.id = v` (one),
/// `<root>.id IN (...)` and a row membership whose columns include `<root>.id` (at most one record
/// per row) at its top, alone or in a top-level `And` (one level of nested `And` too, where the
/// point-read classifier also looks). `None` when it picks no rows by id.
fn picked_ids(q: &Select) -> Option<u64> {
    let by_id = |c: &Cond| match c {
        Cond::Cmp {
            col, op: CmpOp::Eq, ..
        } if is_id(q, col) => Some(1),
        Cond::In {
            col,
            values,
            negated: false,
        } if is_id(q, col) => Some(u64::try_from(values.len()).unwrap_or(u64::MAX)),
        Cond::RowIn { cols, rows } if cols.iter().any(|c| is_id(q, c)) => {
            Some(u64::try_from(rows.len()).unwrap_or(u64::MAX))
        }
        _ => None,
    };
    match &q.filter {
        Cond::And(parts) => parts
            .iter()
            .flat_map(|p| match p {
                Cond::And(inner) => inner.iter().filter_map(by_id).collect::<Vec<_>>(),
                c => by_id(c).into_iter().collect(),
            })
            .min(),
        c => by_id(c),
    }
}

/// Whether `col` is the root table's `id`.
fn is_id(q: &Select, col: &Col) -> bool {
    col.alias == q.from.alias && col.column.as_str() == "id"
}

/// Most ids a [`Guard`] probe names in its verdict (`LIMIT` of each probe): enough to point at the
/// records, bounded whatever the write's size.
pub const GUARD_IDS: u32 = 10;

/// A verdict computed in SQL: a [`Guard`] check that fails raises its SQLSTATE (class `ZN`, which
/// Postgres never uses), so a wave needs no answer in Rust before its `COMMIT`
/// (docs/decisions.md 8 "Waves").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// `ZNV01`: a record is missing or unreadable (both answer the same, rule 19).
    Missing,
    /// `ZNV02`: a record changed since the caller read it (its version moved).
    Version,
    /// `ZNV03`: a record is outside the caller's scope for the operation after the write.
    OutOfScope,
    /// `ZNV04`: a reference names a record that is missing or unreadable.
    Reference,
    /// `ZNV05`: the model's check constraint at this index is broken.
    Check(u32),
}

impl Verdict {
    /// The SQLSTATE the check raises.
    #[must_use]
    pub fn sqlstate(self) -> &'static str {
        match self {
            Self::Missing => "ZNV01",
            Self::Version => "ZNV02",
            Self::OutOfScope => "ZNV03",
            Self::Reference => "ZNV04",
            Self::Check(_) => "ZNV05",
        }
    }

    /// The index a [`Verdict::Check`] carries (the guard's `rule` argument), 0 for the others.
    #[must_use]
    pub fn rule(self) -> u32 {
        match self {
            Self::Check(i) => i,
            Self::Missing | Self::Version | Self::OutOfScope | Self::Reference => 0,
        }
    }

    /// The verdict a raised SQLSTATE names, with the `rule` it carried.
    #[must_use]
    pub fn from_sqlstate(sqlstate: &str, rule: u32) -> Option<Self> {
        Some(match sqlstate {
            "ZNV01" => Self::Missing,
            "ZNV02" => Self::Version,
            "ZNV03" => Self::OutOfScope,
            "ZNV04" => Self::Reference,
            "ZNV05" => Self::Check(rule),
            _ => return None,
        })
    }
}

/// Which rows a [`Check`] looks at, and which of them fail it.
#[derive(Debug, Clone, PartialEq)]
pub enum Probe {
    /// Rows of `from` among `ids` that match `fail` (on `from.alias`): rows that break a rule after
    /// the write.
    Rows {
        from: TableRef,
        ids: Vec<i64>,
        fail: Cond,
    },
    /// Listed ids with no row of `from` matching `ok` (on `from.alias`): a reference to a missing or
    /// unreadable record.
    Absent {
        from: TableRef,
        ids: Vec<i64>,
        ok: Cond,
    },
}

/// One check of a [`Guard`].
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub verdict: Verdict,
    /// The op of the write set this check belongs to (in the error's `DETAIL`, mapped back by the
    /// caller).
    pub op: u32,
    pub rows: Probe,
}

/// One statement holding checks, evaluated left to right; the first failing check raises its
/// [`Verdict`] with the op and at most [`GUARD_IDS`] failing ids (`ZN-S330`): ids and the op only,
/// never values. Rendered by [`crate::render::guard`]; it calls the `zn_guard` function
/// ([`crate::wave::framework_migrations`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Guard {
    pub tenant: TenantId,
    pub checks: Vec<Check>,
}

/// Locks the rows of `from` matching `rows` (on `from.alias`) in id order (`FOR NO KEY UPDATE`)
/// and answers their ids. More than `cap` rows fail the statement in SQL (`ZN-S334`), so a wave
/// whose `COMMIT` is already sent cannot commit past it. `cap` is at least 1 and at most the pool's
/// [`crate::DbConfig::lock_cap`] (the server's `ZN_LOCK_CAP`); a caller with more rows hands the
/// work to a job that walks them in keyset pages.
#[derive(Debug, Clone, PartialEq)]
pub struct Lock {
    pub tenant: TenantId,
    pub from: TableRef,
    pub rows: Cond,
    pub cap: u32,
}

/// Removes the links of one source record of a `ref_many` link table, `(tenant_id, source,
/// target)`, except those to `keep`, and only to targets that are rows of `of` matching `readable`
/// (on `of.alias`, the caller's read scope of the target model): links the caller cannot see stay.
/// One statement whatever the number of links, so writing a whole set never reads the links into
/// the caller. `keep` is bound as one array and may be empty (every readable link goes).
#[derive(Debug, Clone, PartialEq)]
pub struct KeepLinks {
    pub tenant: TenantId,
    /// The link table and its source and target columns.
    pub table: Ident,
    pub source: Ident,
    pub target: Ident,
    pub source_id: i64,
    pub keep: Vec<i64>,
    /// The target model's table, and the condition a target must meet to be seen.
    pub of: TableRef,
    pub readable: Cond,
}

/// Adds a change to a stored sum on its owner rows (delta recompute, docs/decisions.md 4 "Delta
/// recompute"): `column = coalesce(column, 0) + delta` for each `(owner, delta)`, in one statement
/// whatever the number of owners, so a child write costs O(changed owners) instead of reading every
/// child again. Like a [`Recompute`] it leaves `version`, `updated_at` and `updated_by` alone, and
/// a zero delta writes nothing. Returns the ids of the rows it changed. `zn_logic::formula::delta`
/// gives the deltas, with the digits SQL gives; a delta with more decimals than the column keeps is
/// refused before anything is sent (`ZN-S312`), so the column never rounds one. Owners are written
/// in id order, so two adjusts over overlapping owners lock them in the same order.
#[derive(Debug, Clone, PartialEq)]
pub struct Adjust {
    pub tenant: TenantId,
    pub table: Ident,
    pub column: Ident,
    /// The column's declared type: a `Fixed` column refuses a delta with more than its scale.
    pub stored: Stored,
    /// Owner row ids, each once (`ZN-S310`): callers add up the deltas of one owner first.
    pub owners: Vec<i64>,
    /// One canonical decimal per owner, in the same order (`ZN-S303` otherwise, `ZN-S313` for a
    /// malformed one).
    pub deltas: Vec<String>,
    /// The currency check of a sum of children's money into a money column (docs/decisions.md
    /// 7.20 part 5); `None` for a sum of a `decimal` term.
    pub currencies: Option<AdjustMix>,
}

/// Adds rows to a `ref_many` link table, `(tenant_id, source, target)`: every `(source, target)` of
/// `pairs`, from any number of source records (all the new records of one create and one field), in
/// one statement per [`crate::render::MAX_LINK_PAIRS`] pairs. The pairs are bound as two arrays
/// (`unnest`), so the text and its two parameters stay the same whatever their number. Access is the
/// caller's job, as for [`DeleteLinks`]: every target was checked readable and every source is a
/// record of this write. A link already held raises the primary key's `23505`, like an [`Insert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertLinks {
    pub tenant: TenantId,
    /// The link table and its source and target columns.
    pub table: Ident,
    pub source: Ident,
    pub target: Ident,
    /// `(source, target)` ids; must not be empty.
    pub pairs: Vec<(i64, i64)>,
}

/// The row lock a locking read takes ([`crate::render::select_skip_locked`]): the weakest mode the
/// write that follows needs, so the read waits for (or skips) exactly the rows that write would.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowLock {
    /// `FOR NO KEY UPDATE`: what an `UPDATE` that changes no key column takes. A concurrent insert's
    /// foreign key check (`FOR KEY SHARE`) does not conflict with it.
    NoKeyUpdate,
    /// `FOR UPDATE`: what a `DELETE` takes. It conflicts with every other row lock, `FOR KEY SHARE`
    /// included.
    Update,
}

/// The rows after a keyset cursor of a [`Read`]'s root (`docs/decisions.md` section 3 "Keyset pages
/// split by runs"), built by [`crate::keyset::split`]: one predicate written two ways. `nested` is
/// [`crate::keyset()`]'s condition, which the count reads, and so does a page with an `offset` or
/// one not cut first. `branches` are the same rows as disjoint conditions in index order, each one
/// range of the order's index; the page cut first reads one branch where the nested condition would
/// stand, and several as a chain of materialized parts, each limited to what the parts before it
/// left of the page.
#[derive(Debug, Clone, PartialEq)]
pub struct Keyset {
    pub nested: Cond,
    /// At least one; their union is `nested`, and no row holds two.
    pub branches: Vec<Cond>,
}

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

/// The values a [`FileJoin`] returns per row: the file's id, name and type, the blob's size and
/// state.
pub const FILE_WIDTH: usize = 5;

/// The file a `file` column names, with its blob: `LEFT JOIN zn_file AS <file> ON
/// <file>.tenant_id = $1 AND <file>.id = <column> AND <file>.tenant_id = <parent>.tenant_id LEFT
/// JOIN zn_blob AS <blob> ON <blob>.tenant_id = $1 AND <blob>.id = <file>.blob_id AND
/// <blob>.tenant_id = <file>.tenant_id`, returning [`FILE_WIDTH`] values. No read scope of its own:
/// a file is read through the record that holds it (whose field the caller may read), and both
/// tables are under the tenant's row-level security. Both joins are outer, so a record without a
/// file keeps its row and reads `NULL`s.
#[derive(Debug, Clone, PartialEq)]
pub struct FileJoin {
    /// The parent column holding the file id (`t0.photo__file`, or a nested row's column).
    pub column: Col,
    /// The alias of the file row.
    pub file: Ident,
    /// The alias of its blob row.
    pub blob: Ident,
}

// ── Counter bumps (docs/decisions.md 7.7 "Ending sessions") ──

/// Raises an `int8` counter column of the rows of `from` whose `key` column is in `keys`, in SQL,
/// under each row's lock: `UPDATE <table> AS <alias> SET <column> = GREATEST(<alias>.<column> + 1,
/// $floor::int8), <set>... WHERE <alias>.tenant_id = $1 AND <alias>.<key> = ANY($keys::int8[])`.
/// The new value is above every value a committed write left, read or not, so it is never one the
/// column held before. No read comes first, so it joins a wave as one statement. A user's auth
/// epoch moved when the user is disabled (every session of the user ends) is the use. Answers the
/// rows changed. An `int8` overflow (`22003`) would fail the statement, and with it the wave; with a
/// floor in microseconds since the epoch the column stays below 2^63 for about 290,000 years.
#[derive(Debug, Clone, PartialEq)]
pub struct Bump {
    pub tenant: TenantId,
    pub from: TableRef,
    /// The counter column (`int8`).
    pub column: Ident,
    /// The least new value (the current time in microseconds for an epoch).
    pub floor: i64,
    /// More columns set to fixed values in the same statement (an `updated_at`).
    pub set: Vec<(Ident, Value)>,
    /// The column the rows are picked by, and its values (one array parameter whatever their
    /// number).
    pub key: Ident,
    pub keys: Vec<i64>,
}

// ── What a delete reaches (docs/decisions.md 2.2 "On the write path, as built") ──

/// The rows a delete of `roots` reaches over `edges`, each once, read by one statement: a CTE per
/// tag, each joined on the tags it is reached from, when no tag reaches itself, else `WITH
/// RECURSIVE` with `UNION` (`render::declare_reach`); a row reached twice (a diamond) comes once
/// and a cycle in the data ends. Answers `(tag, id)` rows: the roots under [`Reach::ROOT`] and every
/// row an edge reached under that edge's `tag`. An edge whose `tag` is some edge's `from` is followed on
/// (a cascade); one whose `tag` no edge leaves from is read one level deep (an emptied reference).
/// Every table is read with its tenant filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reach {
    pub tenant: TenantId,
    pub roots: Vec<i64>,
    pub edges: Vec<ReachEdge>,
    /// The roots' table, whose rows `roots` the walk's lock takes `FOR UPDATE` by `id`, with the
    /// rows below them it reaches (`render::lock_reach`, #741).
    pub root: Ident,
    /// More tags the walk's lock takes besides the roots and every tag an edge leaves from: the
    /// rows of a tag another transaction can still attach a row to that the delete removes
    /// unwalked (a deleted model a `ref_many` link targets, whose link rows the database's cascade
    /// removes). Each is an edge's `tag` (`render::lock_reach`, #741).
    pub locked: Vec<i64>,
}

impl Reach {
    /// The tag of the roots.
    pub const ROOT: i64 = 0;
}

/// One edge of a [`Reach`]: the rows of `table` whose `column` holds the id of a row found under
/// tag `from`, answered as their `pick` column under tag `tag`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachEdge {
    pub from: i64,
    pub table: Ident,
    pub column: Ident,
    pub pick: Ident,
    pub tag: i64,
}

// ── Caller checks: the first failing written row of each (docs/decisions.md 2.2 "Caller checks") ──

/// One caller check of a [`Failing`]: the rows of `from` a write judged by it, each with the
/// position of the op that wrote it, and the check's condition `pass` on `from.alias`, compiled
/// with allowing polarity. A row fails when `pass` is not true for it (false or null).
#[derive(Debug, Clone, PartialEq)]
pub struct FailingCheck {
    pub from: TableRef,
    /// `(id, op position)` of every row the check judges; a row written by two ops is listed
    /// twice, and the lowest position of a failing row is answered.
    pub rows: Vec<(i64, u32)>,
    pub pass: Cond,
}

/// For each check, the lowest op position of a listed row for which `pass` is not true, or
/// nothing when every row passes: one `SELECT`, a `UNION ALL` branch per check (`LIMIT 1` each),
/// that never raises, so the transaction stays usable and a scope refusal can still be told first.
/// Rendered by [`crate::render::failing`].
#[derive(Debug, Clone, PartialEq)]
pub struct Failing {
    pub tenant: TenantId,
    pub checks: Vec<FailingCheck>,
}

// ── Local times in a zone (docs/decisions.md 7.1 "A date's midnight in its own offset", #810) ──

/// A wall-clock time in a time zone, never an instant in Rust: Postgres resolves it with its own
/// zone data (`timezone(zone, local)`), each date in the offset it has that day. A local time that
/// does not exist (a gap) is taken at the offset before the change, an ambiguous one (a repeated
/// hour) as the later occurrence: Postgres's rules, pinned by `crates/zn-sql/tests/local_time.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTime {
    /// An ISO local date (`2026-07-01`, its midnight) or date-time without an offset
    /// (`2026-07-01T06:00:00`), sent as text, declared `timestamp`.
    pub local: String,
    /// An IANA zone name Postgres knows (`pg_timezone_names`), sent as text, declared `text`; shared by every bound
    /// of one condition, so a list of days allocates it once.
    pub zone: std::sync::Arc<str>,
}

// ── Aggregate reads: statements that read every row their filter matches (#606) ──

/// Whether a statement must read every row its filter matches before it answers, and so takes a
/// slot of the pool's aggregate share before anything else (docs/decisions.md 8 "Aggregate share").
/// Fixed by the statement's type, never passed by a caller: every [`Aggregate`] is whole and every
/// [`Read`] is not, for the reasons each impl gives. A new statement type answers for itself here.
pub trait Whole {
    fn whole(&self) -> bool;
}

impl Whole for Aggregate {
    /// Always: its groups and measures are computed over the whole filter; `limit` cuts the groups
    /// it returns, never the rows it reads.
    fn whole(&self) -> bool {
        true
    }
}

impl Whole for Read {
    /// Never: its page is limited, its count stops one row past its cap (`LIMIT cap + 1` under the
    /// `count(*)`), each nested list reads `LIMIT cap + 1` rows under its `array_agg`, and its
    /// references are joined per row. A page sorted on an order no index covers is still a page, so
    /// the main list never waits on an aggregate slot.
    fn whole(&self) -> bool {
        false
    }
}

// ── The grouped records read (docs/decisions.md 4.2 part 3, #602) ──

/// The records of each group of a [`GroupedRead`]: per group, its first `cap` rows of `from` in
/// `order` (plus one, to learn whether it holds more), with the records their `ref` columns name
/// and their files, read by one lateral per group. Like a [`Nested`] read without its join to a
/// parent row: a row belongs to a group when each of its `keys` columns holds the group's key.
///
/// Each key column says whether it may hold nulls: a column that never does is matched by one
/// `=` branch, a nullable one by two branches gated on the group's key (`= key` when it is set,
/// `IS NULL` when it is not), each one index range; past [`crate::render::GATED_NULL_TERMS`]
/// nullable keys, one null-safe branch (`IS NOT DISTINCT FROM`), which no index range serves.
/// Every branch orders by its key columns first, then by `order`, so the null branch is one index
/// range too (docs/decisions.md 4.2 part 3, "key columns first").
#[derive(Debug, Clone, PartialEq)]
pub struct GroupRecords {
    pub from: TableRef,
    /// Columns of `from` (or of its refs' aliases) per record.
    pub columns: Vec<Col>,
    /// Per group term, in the order of the groups' keys: the column of `from` it reads, and
    /// whether it may hold nulls.
    pub keys: Vec<(Col, bool)>,
    /// The caller's read scope and the request's filter on `from.alias`: the rows the groups
    /// count, without the group page's keyset.
    pub filter: Cond,
    /// The records the rows' `ref` columns name.
    pub refs: Vec<RefJoin>,
    /// The files the rows' `file` columns name, with their blobs.
    pub files: Vec<FileJoin>,
    /// Ends in a unique column, so the cut at `cap` is stable.
    pub order: Vec<OrderBy>,
    /// At most [`crate::render::MAX_LIMIT`].
    pub cap: u32,
    /// The byte lengths of the names each column's value is written under ([`Names`]).
    pub names: Vec<u32>,
    /// How the groups' records are read: one index range per group, or one partitioned scan for
    /// the whole page when no index leads with the keys (docs/decisions.md section 5, *A view's
    /// grouping*, #841).
    pub path: KeyPath,
    /// Columns of `from` shown on some rows only: the same ones as the groups' ([`Aggregate::masks`])
    /// for a group key, or a record would be listed under another group than it is counted in.
    pub masks: Vec<Mask>,
}

/// A page of groups, each with its count, its measures and its first records, in one statement
/// and one snapshot (docs/decisions.md 4.2 part 3): the group page is `groups`, an [`Aggregate`]
/// whose first measure is the count and whose `limit` is the page; each group's `ref` keys are
/// joined under their targets' read scopes (`key_refs`, each [`RefJoin::column`] one of
/// `groups.group_by`); each group's records are `records`. Rendered by
/// [`crate::render::grouped_read`] / [`crate::render::scoped_grouped_read`]; run with
/// [`crate::Db::grouped`], which decodes the answer into [`crate::db::GroupedRows`].
#[derive(Debug, Clone, PartialEq)]
pub struct GroupedRead {
    pub groups: Aggregate,
    pub key_refs: Vec<RefJoin>,
    pub records: GroupRecords,
}

impl GroupedRead {
    /// Most values the answer can hold, as the statement sends them and the decoder reads them
    /// (`render/grouped.rs`, `db/read/grouped.rs`): per group its keys, two per `ref` key (id and
    /// display), its measures (the count among them), its records' array, and `cap + 1` records of
    /// their columns, two per ref, [`FILE_WIDTH`] per file and one per mask. Times the page, `groups.limit`
    /// (one group without a grouping; a page without a limit has no bound and counts as
    /// `u64::MAX`). Saturates, so it only ever errs on the large side.
    #[must_use]
    pub fn cells(&self) -> u64 {
        let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let r = &self.records;
        let records = u64::from(r.cap).saturating_add(1).saturating_mul(width(
            r.columns.len() + r.masks.len(),
            r.refs.len(),
            r.files.len(),
        ));
        let group = wide(self.groups.group_by.len())
            .saturating_add(wide(self.key_refs.len()).saturating_mul(2))
            .saturating_add(wide(self.groups.measures.len()))
            .saturating_add(1)
            .saturating_add(records);
        let page = match (self.groups.group_by.is_empty(), self.groups.limit) {
            (true, _) => 1,
            (false, Some(limit)) => u64::from(limit),
            (false, None) => u64::MAX,
        };
        page.saturating_mul(group)
    }
}

impl Whole for GroupedRead {
    /// Always: each group's count and measures are computed over every row of the filter in that
    /// group, like an [`Aggregate`]'s; only the records each group lists are a page.
    fn whole(&self) -> bool {
        true
    }
}

// ── Money (docs/decisions.md 7.20) ──

/// The scale of a cut ([`Expr::Round`], [`Expr::Div`]): a fixed number of decimals, or the
/// decimals of the currency of the nearest enclosing [`Expr::Money`] (`ZN-S360` outside one).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scale {
    Digits(u8),
    Currency,
}

/// The model that holds currencies, as the framework reads it: its table and the column of its
/// declared decimals (the currency capability, docs/decisions.md 7.20 part 2). Read as the
/// framework, by `tenant_id = $1` and the currency's key; the renderer names it `"zn$c<k>"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrencyTable {
    pub table: Ident,
    pub decimals: Ident,
}

/// [`Expr::Money`]: `value`, whose currency cuts read the decimals of the currency `currency`
/// names. `currency` is a `ref` column of a row in scope (the target row of a same-row formula
/// reads its new value).
#[derive(Debug, Clone, PartialEq)]
pub struct Money {
    pub currency: Col,
    pub table: CurrencyTable,
    pub value: Expr,
}

/// The currency check of a [`Sum`]: `term` is the rows' currency column; `owner` the target's
/// currency column on the outer row when the sum goes into money (every row in that currency), or
/// `None` into a `decimal` (the rows in one currency). A null currency never mixes; every row
/// counts, also one whose term is null.
#[derive(Debug, Clone, PartialEq)]
pub struct Mix {
    pub term: Ident,
    pub owner: Option<Col>,
}

/// The currency check of an [`Adjust`] into money: `owner` is the owner table's currency column,
/// and `of` one entry per owner, in the order of [`Adjust::owners`]: the currency of the children
/// whose change made its delta (a zero delta included), `None` when none of them has one. A caller
/// that finds two currencies among one owner's children refuses itself (`ZN-H871`): one of them is
/// another currency than the owner's, whatever it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjustMix {
    pub owner: Ident,
    pub of: Vec<Option<i64>>,
}

/// A money column an [`Insert`] or [`Update`] keeps fitting its currency's decimals: `column` (in
/// the statement's `columns` or `computed`, or for an update any column of the table), `currency`
/// the `ref` column naming its currency, and `at` the index the error names (`ZN-S361`'s `at`,
/// the write path's field pointer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fit {
    pub column: Ident,
    pub currency: Ident,
    pub table: CurrencyTable,
    pub at: u16,
}

/// One page of a model's stored money checked against its currencies' decimals (decisions 7.20,
/// "Stored values from before the fit check"): the rows of `table` after the id `after`, at most
/// `rows` of them in id order, read without a lock: only the rows it re-cuts are locked, by its
/// update, each re-tested on its committed value (#939). A value whose digits past its decimals are
/// all zeros is re-cut to them (`1.500` at 2 decimals becomes `1.50`, no value changes, so neither
/// `version` nor `updated_at` moves); any other value that does not fit is counted and kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecutPage {
    pub tenant: TenantId,
    pub table: Ident,
    /// The model's money columns, each with its currency column (`Fit::at` is not read).
    pub fits: Vec<Fit>,
    pub after: i64,
    pub rows: u32,
}

/// What a [`RecutPage`] did: the last id it read (`None`: no row after `after`, the model is
/// done), the rows it read, the rows it re-cut, and per fit (in the page's order) the values that do
/// not fit and were kept. Fewer `rows` than the page's [`RecutPage::rows`] also means done: no row
/// was left after `last`, so the caller needs no further, empty page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recut {
    pub last: Option<i64>,
    pub rows: u64,
    pub recut: u64,
    pub unfit: Vec<u64>,
}

/// How a [`GroupRecords`] reads each group's records (docs/decisions.md section 5, *A view's
/// grouping*, #841). Chosen by the caller from the indexes the planner builds, never guessed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPath {
    /// An index the planner builds leads, after `tenant_id`, with exactly the key columns (in any
    /// order): each group's records are read by a lateral of their own, one index range each,
    /// stopping at the cap.
    Index,
    /// No index leads with the key columns, so each group of the page goes by its own count (the
    /// group page's first measure, `count(*)`): the groups of at most `rows` records are read by
    /// one scan of the rows the groups count, restricted to those groups' keys, which numbers each
    /// group's rows in the records' order (`row_number() OVER (PARTITION BY <keys> ...)`) and keeps
    /// the first `cap + 1` of each; each larger group by a lateral of its own, as [`Self::Index`],
    /// which reads the filter in the records' order up to the group's `cap + 1`-th row: about
    /// `cap + 1` times its share of the rows when its rows are spread evenly along the order, but
    /// up to the whole filter when the key follows the order (a period or batch field on records
    /// ordered by a sequence or date); [`Walk::Order`] bounds each large group's read by its count
    /// when an index holds the records' whole order. A lateral per small group would read the
    /// whole range of the filter once per group (groups x rows); a scan of a large group would
    /// sort all of its rows to keep `cap + 1`. Both sides sit in the one
    /// statement; a side no group of the page takes reads nothing. Under [`Walk::Laterals`] a
    /// large group takes its lateral only when it also holds more than an eighth of the page's
    /// records ([`crate::render::LATERAL_SHARE`], #891); the others go to the scan. `rows` is the
    /// server's `ZN_GROUP_SCAN_ROWS`; 0 makes every group large: under [`Walk::Order`] every group
    /// is walked first, under [`Walk::Laterals`] a group still takes its lateral only past the
    /// share. `walk` says how a large group is read ([`Walk`]).
    Scan { rows: u32, walk: Walk },
}

// ── Rows removed by a key column (docs/decisions.md 2.2 "Removing users", #833 step 3) ──

/// Deletes the rows of `from` whose `key` column is one of `keys` and answers the key of each row
/// it deleted: `DELETE FROM <table> AS <alias> WHERE <alias>.tenant_id = $1 AND <alias>.<key> =
/// ANY($keys::int8[]) RETURNING <alias>.<key>`. One statement and no read before it, whatever the
/// number of keys (one array parameter, sorted and without repeats). Rows that reference the
/// deleted ones through a cascading foreign key go with them. The caller removing users' credentials
/// is the use (`zn_auth::credential::remove_users`). [`crate::Tx::delete_keyed`] refuses more keys
/// than the pool's lock cap before anything is sent.
#[derive(Debug, Clone, PartialEq)]
pub struct DeleteKeyed {
    pub tenant: TenantId,
    pub from: TableRef,
    /// The `int8` column the rows are picked by, and its values.
    pub key: Ident,
    pub keys: Vec<i64>,
}

// ── delete jobs: the hiding term, the `ZN-H446` probe and the overlay read (#833 step 2) ──

/// A condition about delete jobs on one row of the enclosing statement ([`Cond::Cascade`]). Each
/// term probes a key prefix of a job table on the row's own columns and costs no statement: the
/// caller composes it into a statement it already sends (docs/decisions.md 2.2 "Deletes too big
/// for one request", part 3b). A new kind of term is a new variant here, never of [`Cond`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CascadeTerm {
    /// The row is not hidden by the jobs' records ([`Without`]).
    Without(Without),
    /// No delete job but the caller's own relies on the row's computed values ([`NotRelied`]).
    NotRelied(NotRelied),
}

impl CascadeTerm {
    /// Every column of the enclosing statement the term reads, so a caller walking a [`Cond`]
    /// for the columns it reads (a stored compute, an alias) sees the term's too.
    #[must_use]
    pub fn cols(&self) -> Vec<&Col> {
        match self {
            Self::Without(w) => w
                .row
                .iter()
                .map(|(_, id)| id)
                .chain(w.refs.iter().map(|(c, _)| c))
                .collect(),
            Self::NotRelied(p) => vec![&p.id],
        }
    }

    /// The same term with every column it reads passed through `col` ([`Cond::rebase`]).
    fn map_cols(&self, col: &dyn Fn(&Col) -> Col) -> Self {
        match self {
            Self::Without(w) => Self::Without(Without {
                jobs: w.jobs,
                row: w.row.as_ref().map(|(table, id)| (table.clone(), col(id))),
                refs: w.refs.iter().map(|(c, t)| (col(c), t.clone())).collect(),
            }),
            Self::NotRelied(p) => Self::NotRelied(NotRelied {
                table: p.table.clone(),
                id: col(&p.id),
                own_job: p.own_job,
            }),
        }
    }
}

/// Which delete jobs' records a [`Without`] term hides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jobs {
    /// One job's, whatever its state: the job's own check pass and delete pages.
    One(i64),
    /// Every job of the tenant past its point of no return (`zn_sql::cascade::HIDING`:
    /// `deleting`, and `blocked`, which is deleting, waiting): what an outside write's logic loads
    /// read, so a write sees the tree as gone, as the check pass did. Behind one uncorrelated
    /// gate, evaluated once per statement, so with no such job the term costs that probe alone.
    Hiding,
}

/// `Visibility::Without(job)`: the row is not hidden by the records of [`Without::jobs`]. A row
/// is hidden when it is one of the records (a work row names it: a member or a root), or when one
/// of [`Without::refs`] points at one (an attached row's cascade reference to a member, a link
/// row's source or target). Which columns those are is the catalog's knowledge, so the caller
/// names them; the renderer knows only the job tables. One work-key probe per named column,
/// composed into the read (docs/decisions.md 2.2, part 3b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Without {
    pub jobs: Jobs,
    /// The row's own record, `(its table, its id column)`; `None` for a link row, no record.
    pub row: Option<(Ident, Col)>,
    /// The row's columns that point at a record a job may hold, each with that record's table.
    pub refs: Vec<(Col, Ident)>,
}

/// The `ZN-H446` probe: no delete job in `zn_sql::cascade::PHASE` (`checking`, `deleting`,
/// `blocked`) other than `own_job` holds a check-pass value of the row (`zn_cascade_value`), so a
/// write may change the row's computed values. Composed into a recompute `UPDATE`'s filter and a
/// constraint load's root filter: a row it leaves out is a row a job relies on, told by the rows
/// affected falling short (`LogicFault::Relied`, `409 ZN-H446`). It reads the value table's
/// primary key prefix `(tenant_id, model, id)`, behind one uncorrelated gate on the tenant's jobs
/// in the phase, so with no such job it costs the gate alone (docs/decisions.md 2.2, part 3b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotRelied {
    /// The row's table, as the value rows name it.
    pub table: Ident,
    /// The row's id column.
    pub id: Col,
    /// The job whose own pages write: its values never refuse its own writes. `None` outside a
    /// job (a request, an import, an action, a schedule).
    pub own_job: Option<i64>,
}

/// The overlay of a delete job's check pass: the stored computed columns of [`OverlaySelect`]'s
/// table, each read from the job's value of the row (`zn_cascade_value.vals`) when it holds one,
/// else from the live column. Private to the job's own check-pass loads: every other read reads
/// the live column (docs/decisions.md 2.2, part 3b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlay {
    /// The job whose values the read takes.
    pub job: i64,
    /// The overlaid columns of the root table, each with its type (`CASE WHEN vals ? key THEN
    /// (vals ->> key)::<type> ELSE <column> END`; `jsonb` reads its wrapped value). At most once
    /// each, never `id` or `tenant_id`, each one the select reads from its root table.
    pub columns: Vec<(Ident, crate::ddl::ColumnType)>,
}

/// A [`Select`] whose root table reads [`Overlay`]'s columns through the job's values: one
/// lateral `LIMIT 1` read of the value table by its whole key per row, no statement more. Rendered by
/// `zn_sql::render::overlay_select`; an overlay out of shape is `ZN-S398`.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlaySelect {
    pub select: Select,
    pub overlay: Overlay,
}

// ── outside writes meet the delete job: which rows a job relies on (#833 step 4) ──

/// Which of a page's live rows a delete job relies on: for each row of [`Reliance::from`] among
/// [`Reliance::ids`] that also passes [`Reliance::filter`], its id, the job in
/// `zn_sql::cascade::PHASE` (other than [`Reliance::own_job`]) holding a check-pass value of it or
/// none, and [`Reliance::columns`] ([`RelianceRow`]). An outside write's settle reads it instead of
/// a plain read in the same one statement: a constraint page's live ids, a recompute page's stored
/// values (so every due row is probed, changed or not), and, after a recompute write fell short,
/// whether a job took a row meanwhile (`ZN-H446`) or it was deleted. Rendered by
/// `zn_sql::render::reliance` with the text of the [`NotRelied`] probe (docs/decisions.md 2.2,
/// part 3b).
#[derive(Debug, Clone, PartialEq)]
pub struct Reliance {
    pub tenant: TenantId,
    /// The rows' table, as the value rows name it, and the alias the filter reads it by.
    pub from: TableRef,
    /// More columns of the root table to read after the id and the job, in order (may be empty).
    pub columns: Vec<Col>,
    /// The rows asked about, at most [`crate::render::MAX_ROW_IN_ROWS`] (the caller's page); an
    /// empty list sends nothing.
    pub ids: Vec<i64>,
    /// The job whose own pages ask: its values never count. `None` outside a job.
    pub own_job: Option<i64>,
    /// More the rows must pass (a hiding term, or [`Cond::True`]).
    pub filter: Cond,
}

/// A row a [`Reliance`] read answers.
#[derive(Debug, Clone, PartialEq)]
pub struct RelianceRow {
    pub id: i64,
    /// The job in the phase holding a value of the row, or none.
    pub job: Option<i64>,
    /// [`Reliance::columns`], in order.
    pub values: Vec<Option<Value>>,
}

// ── How a large group of an unindexed grouping is read (docs/decisions.md section 5, #881) ──

/// How [`KeyPath::Scan`] reads a group of more than its `rows` records. Chosen by the caller from
/// the indexes the planner builds (`Model::held`), never from names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Walk {
    /// No index the planner builds holds the records' whole order: a lateral per large group reads
    /// the filter in the records' order up to its `cap + 1`-th row, one read of the filter each, so
    /// only a large group holding more than `1/LATERAL_SHARE` of the page's records takes one
    /// ([`crate::render::LATERAL_SHARE`], #891): a page runs fewer than that many laterals and the
    /// scan side sorts at most the page's rows, never groups x rows.
    Laterals,
    /// An index the planner builds holds the records' whole order: each large group walks it from
    /// its seek ([`Seek`]), reading at most its own count of rows, and a walk that comes back short
    /// sends its group to the scan of the small ones.
    Order { seek: Seek },
}

/// Where a large group's walk ([`Walk::Order`]) starts: the first order term's extreme over the
/// group's filtered rows, by the aggregate its type has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seek {
    /// `min` for an ascending first term, `max` for a descending one.
    Extreme,
    /// `bool_and` for an ascending `bool` first term, `bool_or` for a descending one (Postgres has
    /// no `min` or `max` for `bool`).
    Bool,
    /// The first term's type has neither: the walk starts at the tenant's first row, still bounded
    /// by the group's count.
    None,
}

// ── The readable ones of listed ids of several tables, in one statement (rule 17, #955) ──

/// One table of a [`Listed`]: of `ids`, the rows of `from` that pass `filter` (the caller's read
/// scope on `from.alias`), each answered with its id and, when `number` names a column of
/// `from.alias`, that column read as an integer (a currency's decimals).
#[derive(Debug, Clone, PartialEq)]
pub struct ListedTable {
    pub from: TableRef,
    pub filter: Cond,
    /// At least one; a repeat answers its row once.
    pub ids: Vec<i64>,
    /// An integer column read with each row, or `None` for none.
    pub number: Option<Col>,
}

/// Of each table's listed ids, those whose rows pass the table's filter, in one `SELECT`: a
/// `UNION ALL` branch per table, its ids bound as one array, so the statement grows with the
/// tables, never with the ids (rendered by [`crate::render::listed`]). The caller lists one table
/// per model at most.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub tenant: TenantId,
    pub tables: Vec<ListedTable>,
}

impl Listed {
    /// The most values its answer can hold: three per listed id (its table's number, the id, the
    /// number column). Saturates, so it only ever errs on the large side.
    #[must_use]
    pub fn cells(&self) -> u64 {
        self.tables.iter().fold(0u64, |sum, t| {
            let ids = u64::try_from(t.ids.len()).unwrap_or(u64::MAX);
            sum.saturating_add(ids.saturating_mul(3))
        })
    }
}

/// A row a [`Listed`] read answers: one listed id whose row passes its table's filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListedRow {
    /// The table's position in [`Listed::tables`].
    pub table: usize,
    pub id: i64,
    /// The table's [`ListedTable::number`] of the row; `None` without one, or when it is null.
    pub number: Option<i64>,
}

// ── Masked columns (docs/decisions.md section 7 "Masked columns", #1080) ──

/// Columns of one table that a read shows on some of its rows only: on a row where `shown` does not
/// hold, every place the statement would give one of them away reads null (a column, a group key, a
/// measure, the record or file a reference names), and the answer says which rows those are
/// ([`crate::db::ReadRow::hidden`]). One mask per condition, with every column it stands for.
///
/// A mask says nothing about conditions and orders, which read the column itself: whoever builds the
/// statement keeps a hidden value out of them (`shown` beside the comparison).
#[derive(Debug, Clone, PartialEq)]
pub struct Mask {
    pub columns: Vec<Ident>,
    /// On the table's alias.
    pub shown: Cond,
}

impl Mask {
    /// Whether `c` is one of its columns, the table being `alias`.
    #[must_use]
    pub fn names(&self, alias: &Ident, c: &Col) -> bool {
        c.alias == *alias && self.columns.contains(&c.column)
    }
}
