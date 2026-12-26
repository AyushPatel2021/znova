//! Deletes too big for one request (docs/decisions.md 2.2 "Deletes too big for one request"): the
//! tables `zn_cascade` (one row per delete job) and `zn_cascade_work` (one row per record a job is
//! deleting) in the framework migration `sql-0011-cascade`, and the checks every writing path
//! composes into a statement it already sends, so a record a job is deleting refuses every write
//! and every new reference to it.
//!
//! Tenant tables like every planner table: `tenant_id` leads every key and index, the work rows'
//! foreign key to their job is composite, FORCE RLS on the tenant policy, DML to the application
//! role only. A work row is keyed `(tenant_id, model, id, job)`, the prefix the checks probe, so two
//! jobs reaching one record are harmless.
//!
//! A check is a `NOT EXISTS` on that key prefix ([`free_row`] for the written row itself,
//! [`free_targets`] for the records a write newly points at). It adds no statement: the caller
//! composes it into its filter. While no work row exists every probe is one index descent on an
//! empty index.

use crate::IdentError;
use crate::ddl::{
    AppRole, Check, Column, ColumnType, CreateTable, DdlOp, DefaultExpr, ForeignKey,
    FrameworkMigration, Identity, Index, IndexFilter, Literal, NamedCheck, OnDelete, PartialIndex,
    PrimaryKey, SqlText, TENANT_COLUMN, TableColumn,
};
use crate::ident::Ident;
use crate::query::{CmpOp, Col, Cond, Exists, TableRef, Value};

/// One row per delete job.
pub const JOB_TABLE: &str = "zn_cascade";
/// One row per record a job is deleting.
pub const WORK_TABLE: &str = "zn_cascade_work";
/// The migration that creates both.
pub const MIGRATION: &str = "sql-0011-cascade";
/// A job's states, in the order a job moves through them: walking the records it reaches, waiting
/// for writers that started before the last of them froze, checking what still refers to them,
/// deleting, and the three ends (`blocked` waits for an outside referrer to go and resumes).
pub const STATES: [&str; 7] = [
    "walking", "fencing", "checking", "deleting", "blocked", "refused", "done",
];
/// The state in which a job deletes; the partial index `(tenant_id) WHERE state = 'deleting'` finds
/// the tenant's deleting jobs in one probe.
pub const DELETING: &str = "deleting";
/// The alias of the work table inside a check, distinct from every alias the compiler writes.
pub const ALIAS: &str = "zn_cw";
/// The states of a live job (not refused, not done): the partial index `(tenant_id, model) WHERE
/// state IN (...)` finds a tenant's live jobs for part 3's install hold.
pub const LIVE: [&str; 5] = ["walking", "fencing", "checking", "deleting", "blocked"];
/// Bytes of a job's `edges`, the digest of the references its walk follows (part 3's install hold
/// compares it with a plan's).
pub const EDGES_BYTES: u32 = 32;
/// Most characters of a refusal code (`ZN-H417`).
const CODE_CHARS_MAX: u32 = 16;
/// Most bytes of a table name (Postgres keeps 63).
const TABLE_BYTES_MAX: u32 = 63;

fn id(name: &str) -> Result<Ident, IdentError> {
    Ident::new(name)
}

/// `<table>__<subject>__<kind>`, as `zn_engine::physical::object_name` names it.
fn object(table: &str, subject: &str, kind: &str) -> Result<Ident, IdentError> {
    id(&format!("{table}__{subject}__{kind}"))
}

fn column(name: &str, ty: ColumnType, not_null: bool) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty,
        not_null,
        default: None,
    }))
}

/// `bigint NOT NULL DEFAULT <value>`.
fn counter(name: &str, value: i64) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty: ColumnType::Bigint,
        not_null: true,
        default: Some(DefaultExpr::Value(Literal::Int(value))),
    }))
}

/// `timestamptz NOT NULL DEFAULT now()`.
fn stamp(name: &str) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty: ColumnType::Timestamptz,
        not_null: true,
        default: Some(DefaultExpr::Now),
    }))
}

fn named(table: &str, column: &str, check: Check) -> Result<NamedCheck, IdentError> {
    Ok(NamedCheck {
        name: object(table, column, "ck")?,
        check,
    })
}

fn at_least_zero(table: &str, column: &str) -> Result<NamedCheck, IdentError> {
    named(
        table,
        column,
        Check::AtLeast {
            column: id(column)?,
            min: 0,
        },
    )
}

fn table_name(table: &str, column: &str) -> Result<NamedCheck, IdentError> {
    named(
        table,
        column,
        Check::Octets {
            column: id(column)?,
            min: 1,
            max: TABLE_BYTES_MAX,
        },
    )
}

fn key(table: &str, subject: &str, columns: &[&str]) -> Result<PrimaryKey, IdentError> {
    Ok(PrimaryKey {
        name: object(table, subject, "pk")?,
        columns: columns.iter().map(|c| id(c)).collect::<Result<_, _>>()?,
    })
}

fn index(table: &str, subject: &str, columns: &[&str]) -> Result<Index, IdentError> {
    Ok(Index {
        name: object(table, subject, "ix")?,
        table: id(table)?,
        columns: columns.iter().map(|c| id(c)).collect::<Result<_, _>>()?,
        unique: false,
        desc_nulls_last: Vec::new(),
    })
}

/// `zn_cascade`: the job's root model (its table), who started it, its state and walk round, the
/// fence's snapshot bound (an `xid8` value, kept as `bigint`: the epoch keeps it far below 2^63),
/// its resume cursor, the rows deleted so far, the code of a refusal and the digest of the
/// references its walk follows (`edges`, exactly [`EDGES_BYTES`]).
fn jobs(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let t = JOB_TABLE;
    let table = CreateTable {
        table: id(t)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint, true)?,
            TableColumn::Identity(Identity {
                column: id("id")?,
                sequence: object(t, "id", "seq")?,
                start: 1,
            }),
            column("model", ColumnType::Text, true)?,
            column("starter", ColumnType::Bigint, false)?,
            column("state", ColumnType::Text, true)?,
            counter("round", 0)?,
            column("fence_xid", ColumnType::Bigint, false)?,
            column("cursor", ColumnType::Jsonb, false)?,
            counter("deleted", 0)?,
            column("code", ColumnType::Text, false)?,
            column("edges", ColumnType::Bytea, true)?,
            stamp("created_at")?,
            stamp("updated_at")?,
        ],
        primary_key: key(t, "id", &[TENANT_COLUMN, "id"])?,
        checks: vec![
            table_name(t, "model")?,
            named(
                t,
                "state",
                Check::OneOf {
                    column: id("state")?,
                    values: STATES.iter().copied().filter_map(SqlText::new).collect(),
                },
            )?,
            at_least_zero(t, "round")?,
            at_least_zero(t, "fence_xid")?,
            at_least_zero(t, "deleted")?,
            named(
                t,
                "code",
                Check::MaxChars {
                    column: id("code")?,
                    max: CODE_CHARS_MAX,
                },
            )?,
            named(
                t,
                "edges",
                Check::Octets {
                    column: id("edges")?,
                    min: EDGES_BYTES,
                    max: EDGES_BYTES,
                },
            )?,
        ],
        app_role: app_role.clone(),
    };
    let deleting = DdlOp::CreatePartialIndex(PartialIndex {
        index: index(t, "deleting", &[TENANT_COLUMN])?,
        filter: IndexFilter::Equals {
            column: id("state")?,
            value: Literal::Text(SqlText::new(DELETING).ok_or(IdentError::Empty)?),
        },
    });
    let live = DdlOp::CreatePartialIndex(PartialIndex {
        index: index(t, "live", &[TENANT_COLUMN, "model"])?,
        filter: IndexFilter::OneOf {
            column: id("state")?,
            values: LIVE
                .iter()
                .map(|s| SqlText::new(s).map(Literal::Text).ok_or(IdentError::Empty))
                .collect::<Result<_, _>>()?,
        },
    });
    Ok(vec![DdlOp::CreateTable(table), deleting, live])
}

/// `zn_cascade_work`: a record (its model's table and id) a job is deleting, the walk round that
/// last reached it and how many references to it remain (`NULL` until the check pass counts them).
/// Keyed by the checks' prefix; the job's own rows by `(tenant_id, job, model, id)` (its foreign key
/// and its pages); the ready queue by the same columns over the rows nothing references any more.
fn work(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let t = WORK_TABLE;
    let table = CreateTable {
        table: id(t)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint, true)?,
            column("model", ColumnType::Text, true)?,
            column("id", ColumnType::Bigint, true)?,
            column("job", ColumnType::Bigint, true)?,
            counter("round", 0)?,
            column("blockers", ColumnType::Bigint, false)?,
        ],
        primary_key: key(t, "key", &[TENANT_COLUMN, "model", "id", "job"])?,
        checks: vec![
            table_name(t, "model")?,
            at_least_zero(t, "round")?,
            at_least_zero(t, "blockers")?,
        ],
        app_role: app_role.clone(),
    };
    let columns = [TENANT_COLUMN, "job", "model", "id"];
    let fk = object(t, "job", "fk")?;
    Ok(vec![
        DdlOp::CreateTable(table),
        DdlOp::CreateIndex(index(t, "job", &columns)?),
        DdlOp::CreatePartialIndex(PartialIndex {
            index: index(t, "ready", &columns)?,
            filter: IndexFilter::Equals {
                column: id("blockers")?,
                value: Literal::Int(0),
            },
        }),
        DdlOp::AddForeignKey(ForeignKey {
            table: id(t)?,
            name: fk.clone(),
            columns: vec![id(TENANT_COLUMN)?, id("job")?],
            ref_table: id(JOB_TABLE)?,
            ref_columns: vec![id(TENANT_COLUMN)?, id("id")?],
            on_delete: OnDelete::Cascade,
            replace: false,
        }),
        // The table is new and empty: the validation checks nothing.
        DdlOp::ValidateConstraint {
            table: id(t)?,
            name: fk,
        },
    ])
}

/// The ops of `sql-0011-cascade`: both tables, their indexes and the work rows' foreign key, granting
/// DML to `app_role`, in dependency order. Risk R0: new, empty tables.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn tables(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let mut ops = jobs(app_role)?;
    ops.extend(work(app_role)?);
    Ok(ops)
}

/// zn-sql's delete jobs' migration: `sql-0011-cascade` ([`tables`]).
///
/// # Errors
/// Never in practice (see [`tables`]).
pub fn framework_migrations(app_role: &AppRole) -> Result<Vec<FrameworkMigration>, IdentError> {
    Ok(vec![FrameworkMigration {
        id: MIGRATION,
        ops: tables(app_role)?,
    }])
}

fn work_ref() -> Result<TableRef, IdentError> {
    Ok(TableRef {
        table: id(WORK_TABLE)?,
        alias: id(ALIAS)?,
    })
}

fn work_col(name: &str) -> Result<Col, IdentError> {
    Ok(Col {
        alias: id(ALIAS)?,
        column: id(name)?,
    })
}

fn of_model(table: &Ident) -> Result<Cond, IdentError> {
    Ok(Cond::Cmp {
        col: work_col("model")?,
        op: CmpOp::Eq,
        value: Value::Text(table.as_str().to_owned()),
    })
}

/// `EXISTS` a work row for the row `id` names (a column of the enclosing statement's alias) of the
/// model whose table is `table`: the row is being deleted.
///
/// # Errors
/// Never in practice: the names are constants.
pub fn frozen_row(table: &Ident, id: Col) -> Result<Cond, IdentError> {
    Ok(Cond::Exists(Box::new(Exists {
        from: work_ref()?,
        join: vec![(work_col("id")?, id)],
        filter: of_model(table)?,
    })))
}

/// [`frozen_row`] negated: the row `id` names is not being deleted. Composed into the filter of a
/// statement already sent, it costs no statement.
///
/// # Errors
/// As [`frozen_row`].
pub fn free_row(table: &Ident, id: Col) -> Result<Cond, IdentError> {
    Ok(Cond::Not(Box::new(frozen_row(table, id)?)))
}

/// `EXISTS` a work row for any of `ids` of the model whose table is `table`: one of them is being
/// deleted. Uncorrelated but for the tenant (Postgres runs it once per statement); `FALSE` for no
/// ids.
///
/// # Errors
/// As [`frozen_row`].
pub fn frozen_targets(table: &Ident, ids: &[i64]) -> Result<Cond, IdentError> {
    if ids.is_empty() {
        return Ok(Cond::False);
    }
    Ok(Cond::Exists(Box::new(Exists {
        from: work_ref()?,
        join: Vec::new(),
        filter: Cond::And(vec![
            of_model(table)?,
            Cond::In {
                col: work_col("id")?,
                values: ids.iter().copied().map(Value::Int).collect(),
                negated: false,
            },
        ]),
    })))
}

/// [`frozen_targets`] negated: none of `ids` is being deleted (`TRUE` for no ids).
///
/// # Errors
/// As [`frozen_row`].
pub fn free_targets(table: &Ident, ids: &[i64]) -> Result<Cond, IdentError> {
    if ids.is_empty() {
        return Ok(Cond::True);
    }
    Ok(Cond::Not(Box::new(frozen_targets(table, ids)?)))
}

// ── A create's own references, checked inside its insert ──

/// The rows of an insert whose value in `column` (a reference to the model whose table is
/// `target`) a delete job must not be deleting: the create's own defaults or computed values set
/// it, so nobody read-checked it for the caller. Such a cell is written `CASE WHEN EXISTS (a work
/// row for it) THEN 0 ELSE <value> END`: a record being deleted makes the insert fail its foreign
/// key exactly as a missing one does (`23503`, no row numbered 0), in the same statement, so the
/// caller cannot tell the two apart and a success sends nothing more (docs/decisions.md 2.2 "The
/// answer").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertGuard {
    pub column: Ident,
    pub target: Ident,
    pub rows: Vec<bool>,
}

/// A column's guard, when it has one: the target table and the rows it guards.
pub(crate) type GuardAt<'g> = Option<(&'g Ident, &'g [bool])>;

/// Each insert column's guard: its target table and the rows it guards; `ZN-S317` for a guard of a
/// column the insert does not write, of another number of rows, or twice.
pub(crate) fn guard_rows<'g>(
    columns: &[Ident],
    rows: usize,
    guards: &'g [InsertGuard],
) -> Result<Vec<GuardAt<'g>>, crate::RenderError> {
    let mut out: Vec<GuardAt<'g>> = vec![None; columns.len()];
    for g in guards {
        let Some(i) = columns.iter().position(|c| *c == g.column) else {
            return Err(crate::RenderError::Guard(
                "an insert guard of a column the insert does not write",
            ));
        };
        if g.rows.len() != rows || out[i].is_some() {
            return Err(crate::RenderError::Guard(
                "an insert guard of another number of rows, or twice",
            ));
        }
        out[i] = Some((&g.target, g.rows.as_slice()));
    }
    Ok(out)
}

/// The guarded cell `v` of a reference to `target`'s table (see [`InsertGuard`]).
pub(crate) fn guarded_cell(w: &mut crate::render::writer::Writer, v: &Value, target: &Ident) {
    w.push("CASE WHEN EXISTS (SELECT FROM ");
    w.push("\"zn_cascade_work\" WHERE \"zn_cascade_work\".\"tenant_id\" = ");
    w.push(crate::render::writer::TENANT);
    w.push(" AND \"zn_cascade_work\".\"model\" = ");
    w.value(&Value::Text(target.as_str().to_owned()));
    w.push(" AND \"zn_cascade_work\".\"id\" = ");
    w.value(v);
    w.push(") THEN 0::int8 ELSE ");
    w.value(v);
    w.push(" END");
}

#[cfg(test)]
mod tests;
