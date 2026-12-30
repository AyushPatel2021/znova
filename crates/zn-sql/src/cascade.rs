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
    FrameworkMigration, FunctionError, Generated, Identity, Index, IndexFilter, Literal,
    NamedCheck, OnDelete, PartialIndex, PrimaryKey, SqlText, TENANT_COLUMN, TableColumn,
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
/// The live states that rely on computed values a tenant's data step may change: checking what still
/// refers to the records, deleting them, or blocked part way (the install's data half waits for a
/// tenant with such a job; docs/decisions.md 5 "The install waits for delete jobs").
pub const PHASE: [&str; 3] = ["checking", "deleting", "blocked"];
/// The live states before a job's point of no return: it deleted nothing yet, so refusing it loses
/// nothing (the install refuses a held tenant's jobs in these states).
pub const BEFORE_NO_RETURN: [&str; 3] = ["walking", "fencing", "checking"];
/// The expression of a tenant's phase key, the tenant id bound as `$1`: a delete job entering
/// [`PHASE`] holds it exclusive for a moment, the install's data half shared around its step. One
/// macro, so every statement that takes or releases the key names the same key; crate-local, so no
/// SQL leaves zn-sql (CLAUDE.md rule 7).
macro_rules! cascade_phase_key {
    () => {
        "hashtextextended('zn_cascade:' || $1::int8::text, 0)"
    };
}
pub(crate) use cascade_phase_key;
/// Bytes of a job's `edges`, the digest of the references its walk follows (part 3's install hold
/// compares it with a plan's).
pub const EDGES_BYTES: u32 = 32;
/// Most characters of a refusal code (`ZN-H417`).
const CODE_CHARS_MAX: u32 = 16;
/// The advisory key a delete job's start holds shared for its transaction and the install holds
/// exclusive around the steps that add a foreign key into a table a live job may delete from
/// (docs/decisions.md 5 "The install waits for delete jobs"): `zn_casca` in ASCII.
pub const EDGE_LOCK: i64 = 0x7a6e_5f63_6173_6361;
/// The advisory key every delete job's move into `checking` holds shared for its transaction
/// ([`crate::db::Tx::phase_entry`]) and the install holds exclusive around every contract, so no
/// job enters the phase while a contract runs (docs/decisions.md 5 "The install waits for delete
/// jobs"): `zn_contr` in ASCII.
pub const CONTRACT_LOCK: i64 = 0x7a6e_5f63_6f6e_7472;
/// The migration of part 3: the cross-tenant listing of live delete jobs, the check pass's scratch
/// table and two columns of `zn_cascade`.
pub const TENANTS_MIGRATION: &str = "sql-0012-cascade-tenants";
/// The check pass's scratch values: the computed values a delete job relies on, per job, model and
/// row, empty outside a check pass.
pub const VALUE_TABLE: &str = "zn_cascade_value";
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
                // until sql-0022-ids-always-jobs (#754 PR B)
                generated: Generated::ByDefault,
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

// ── part 3: the install hold (docs/decisions.md 5 "The install waits for delete jobs") ──

/// The start's key statement: [`EDGE_LOCK`] tried shared for the transaction, raising `ZNV01` with
/// op `$1` through `zn_guard` when the install holds it, so the start's pipeline stops at once (no
/// wait, no deadlock, no lock timeout).
const EDGE_GUARD: &str = "SELECT zn_guard(CASE WHEN pg_try_advisory_xact_lock_shared($2::int8) \
     THEN '{}'::int8[] ELSE ARRAY[0]::int8[] END, 'ZNV01', $1::int4, 0)";

impl crate::db::Tx {
    /// Holds [`EDGE_LOCK`] shared until the transaction ends, or raises `ZNV01` with `op` (a
    /// [`DbError::Verdict`]) when the install holds it exclusive: one statement, never a wait. A
    /// delete job's start sends it first, so its later statements see every foreign key an
    /// install added before it.
    ///
    /// # Errors
    /// `ZN-S330` ([`DbError::Verdict`] with `op` and the one id 0, no record's; the transaction
    /// failed) while the install holds the key;
    /// `ZN-S321`.
    ///
    /// [`DbError::Verdict`]: crate::DbError::Verdict
    pub async fn edge_guard(&self, op: u32) -> Result<(), crate::DbError> {
        let st = crate::query::Statement {
            sql: EDGE_GUARD.to_owned(),
            params: vec![Some(Value::Int(i64::from(op))), Some(Value::Int(EDGE_LOCK))],
        };
        self.rows(self.tenant(), Ok(st)).await.map(drop)
    }

    /// Refuses the transaction tenant's delete jobs in one of `states` (of a root table in `models`
    /// when given) with `code`, in one statement, and answers their ids: the install's breaker for a
    /// held tenant, whose jobs the worker never moves. The update is conditional on the state, so a
    /// worker's own move of the same job (also conditional) serialises on the row and exactly one
    /// wins; nothing was deleted before `deleting`, so refusing a job in `walking`, `fencing` or
    /// `checking` is clean.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` for an answer of another shape.
    pub async fn refuse_jobs(
        &self,
        states: &[&str],
        models: Option<&[String]>,
        code: &str,
    ) -> Result<Vec<i64>, crate::DbError> {
        let list = |items: Vec<String>| Value::Json(serde_json::Value::from(items));
        let st = crate::query::Statement {
            sql: REFUSE.to_owned(),
            params: vec![
                Some(list(states.iter().map(|s| (*s).to_owned()).collect())),
                models.map(|m| list(m.to_vec())),
                Some(Value::Text(code.to_owned())),
                Some(Value::Int(self.tenant().0)),
            ],
        };
        self.rows(self.tenant(), Ok(st))
            .await?
            .iter()
            .map(|row| match row.as_slice() {
                [Some(Value::Int(id))] => Ok(*id),
                _ => Err(crate::DbError::Decode(
                    "a refused delete job's row has another shape".to_owned(),
                )),
            })
            .collect()
    }
}

/// The breaker's statement ([`crate::db::Tx::refuse_jobs`]): the tenant's jobs in the states `$1`, of
/// the root tables `$2` (any when null), refused with code `$3`; it clears `ahead` as the dead
/// refusal does, so a refused job never reads as waiting (#936).
const REFUSE: &str = "UPDATE zn_cascade SET state = 'refused', code = $3::text, ahead = NULL, \
     updated_at = now() \
     WHERE tenant_id = $4::int8 \
     AND state = ANY (ARRAY(SELECT jsonb_array_elements_text($1::jsonb))) \
     AND ($2::jsonb IS NULL OR model = ANY (ARRAY(SELECT jsonb_array_elements_text($2::jsonb)))) \
     RETURNING id";

/// `int4[] NULL`.
fn ints(name: &str) -> Result<TableColumn, IdentError> {
    column(name, ColumnType::Int4Array, false)
}

/// `zn_cascade_value`: the computed values a job's check pass relies on, per row it recomputed
/// (`vals`, by field), the round that last made the row due and the groups (`due`) and logic
/// constraints (`checks`) still due on it. Keyed `(tenant_id, model, id, job)` like the work rows;
/// indexed by job and round (the pass's pages) and by job (its clean-up); its rows go with their
/// job (`ON DELETE CASCADE`).
fn values(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let t = VALUE_TABLE;
    let table = CreateTable {
        table: id(t)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint, true)?,
            column("job", ColumnType::Bigint, true)?,
            column("model", ColumnType::Text, true)?,
            column("id", ColumnType::Bigint, true)?,
            counter("round", 0)?,
            ints("due")?,
            ints("checks")?,
            column("vals", ColumnType::Jsonb, false)?,
        ],
        primary_key: key(t, "key", &[TENANT_COLUMN, "model", "id", "job"])?,
        checks: vec![table_name(t, "model")?, at_least_zero(t, "round")?],
        app_role: app_role.clone(),
    };
    let fk = object(t, "job", "fk")?;
    Ok(vec![
        DdlOp::CreateTable(table),
        DdlOp::CreateIndex(index(
            t,
            "round",
            &[TENANT_COLUMN, "job", "round", "model", "id"],
        )?),
        DdlOp::CreateIndex(index(t, "job", &[TENANT_COLUMN, "job", "model", "id"])?),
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

/// `zn_cascade.<name> bigint NULL`: no default, so the add rewrites nothing.
fn nullable(name: &str) -> Result<DdlOp, IdentError> {
    Ok(DdlOp::AddColumn {
        table: id(JOB_TABLE)?,
        column: Column {
            name: id(name)?,
            ty: ColumnType::Bigint,
            not_null: false,
            default: None,
        },
    })
}

/// `sql-0012-cascade-tenants`: `zn_cascade.ahead` (the job a waiting job is behind) and
/// `zn_cascade.queue_job` (its queue job), `zn_cascade_value`, and the listing
/// `zn_cascade_tenants` ([`crate::across::cascade_function`]), owned by `across_role`. It binds
/// `zn_cascade` when created, so it applies after `sql-0011-cascade`. Risk R0: two nullable
/// columns without a default and a new, empty table. Then `sql-0023-cascade-walk`
/// ([`walk_migrations`]), which needs both tables.
///
/// # Errors
/// Never in practice: every name and the body are constants the tests prove valid.
pub fn tenant_migrations(
    app_role: &AppRole,
    across_role: &AppRole,
) -> Result<Vec<FrameworkMigration>, FunctionError> {
    let name = |e: IdentError| FunctionError::name(TENANTS_MIGRATION, &e);
    let mut ops = vec![
        nullable("ahead").map_err(name)?,
        nullable("queue_job").map_err(name)?,
    ];
    ops.extend(values(app_role).map_err(name)?);
    ops.push(crate::across::cascade_function(app_role, across_role)?);
    let mut out = vec![FrameworkMigration {
        id: TENANTS_MIGRATION,
        ops,
    }];
    out.extend(walk_migrations().map_err(name)?);
    Ok(out)
}

// ── a move into checking holds back a contract (review of #768) ──

/// The statement a delete job's move into `checking` sends first: [`CONTRACT_LOCK`] tried shared
/// and the transaction tenant's phase key tried exclusive, both for the transaction, raising `ZNV01`
/// with op `$3` through `zn_guard` when either is held (a contract running, or the install's data
/// half on the tenant), so the move stays put and is tried again on a later visit: one statement,
/// never a wait.
const PHASE_ENTRY: &str = concat!(
    "SELECT zn_guard(CASE WHEN pg_try_advisory_xact_lock_shared($2::int8) \
     AND pg_try_advisory_xact_lock(",
    cascade_phase_key!(),
    ") THEN '{}'::int8[] ELSE ARRAY[0]::int8[] END, 'ZNV01', $3::int4, 0)"
);

impl crate::db::Tx {
    /// Holds [`CONTRACT_LOCK`] shared and the transaction tenant's phase key exclusive until the
    /// transaction ends, or raises `ZNV01` with `op` (a [`DbError::Verdict`]) when the install
    /// holds either: one statement, never a wait. A delete job's move into `checking` sends it
    /// first, in the same transaction as the move.
    ///
    /// # Errors
    /// `ZN-S330` ([`DbError::Verdict`] with `op` and the one id 0; the transaction failed) while
    /// the install holds a key; `ZN-S321`.
    ///
    /// [`DbError::Verdict`]: crate::DbError::Verdict
    pub async fn phase_entry(&self, op: u32) -> Result<(), crate::DbError> {
        let st = crate::query::Statement {
            sql: PHASE_ENTRY.to_owned(),
            params: vec![
                Some(Value::Int(self.tenant().0)),
                Some(Value::Int(CONTRACT_LOCK)),
                Some(Value::Int(i64::from(op))),
            ],
        };
        self.rows(self.tenant(), Ok(st)).await.map(drop)
    }
}

// ── part 3b: the states a hiding term reads and the overlay's encoding (#833 step 2) ──

/// The states of a job whose records an outside write's logic loads read as gone
/// ([`crate::query::Jobs::Hiding`]): past the point of no return, `deleting`, and `blocked`,
/// which is deleting, waiting for an outside referrer (docs/decisions.md 2.2, part 3b).
pub const HIDING: [&str; 2] = ["deleting", "blocked"];

mod encode;
pub use encode::{encode, vals};

// ── part 3b: the delete job's statements (docs/decisions.md 2.2 "Removing users" is step 3; this
// is step 5a, "The delete job's statements") ──

/// The queue states of a job that still runs or will: a delete job whose queue job is in one of
/// them is waited for by younger jobs' moves into `checking`; a `dead` or `done` one is not. Every
/// queue state but those two ([`crate::queue::STATES`], a unit test ties them): a `held` queue
/// row resumes, so it is live (#936).
pub const LIVE_QUEUE: [&str; 4] = ["ready", "running", "parked", "held"];
/// The queue kind of a delete job, run as the framework.
pub const JOB_KIND: &str = "zn.cascade.delete";
/// The migration of the walk's round index and the cursor's bound.
pub const WALK_MIGRATION: &str = "sql-0023-cascade-walk";

mod cursor;
mod edges;
mod job;
mod route;
mod start;
pub use cursor::{
    After, Clean, Cursor, CursorError, MAX_CURSOR_OCTETS, Refusal, Walk, printed_octets,
};
pub use edges::Reach;
pub use job::{
    JobRow, JobState, MAX_REVIVALS, PhaseMove, Phased, REVIVALS, Revisited, Revive, WalkEdge,
    Walked,
};
pub use route::{Ahead, JobStatus};
pub use start::{LIVE_JOBS, MAX_LIVE_JOBS, Start, Started};
// Appended: a refused start's dead refusals in a fresh transaction (#954).
pub use start::DeadRefused;

/// `sql-0023-cascade-walk`: the walk's frontier index `zn_cascade_work__round__ix (tenant_id, job,
/// round, model, id)` (built concurrently), so each level reads only its own rows, and the bound of
/// a job's cursor, `zn_cascade__cursor__ck` (`octet_length(cursor::text) <= 512`,
/// [`MAX_CURSOR_OCTETS`]), added `NOT VALID` and then validated (the table holds only refused or
/// test rows). Risk R0: a new index and a check every row written by this release passes.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn walk_migrations() -> Result<Vec<FrameworkMigration>, IdentError> {
    let check = object(JOB_TABLE, "cursor", "ck")?;
    let max = u32::try_from(MAX_CURSOR_OCTETS).map_err(|_| IdentError::Empty)?;
    Ok(vec![FrameworkMigration {
        id: WALK_MIGRATION,
        ops: vec![
            DdlOp::CreateIndex(index(
                WORK_TABLE,
                "round",
                &[TENANT_COLUMN, "job", "round", "model", "id"],
            )?),
            DdlOp::AddCheck {
                table: id(JOB_TABLE)?,
                check: NamedCheck {
                    name: check.clone(),
                    check: Check::JsonOctets {
                        column: id("cursor")?,
                        max,
                    },
                },
                replace: false,
            },
            DdlOp::ValidateConstraint {
                table: id(JOB_TABLE)?,
                name: check,
            },
        ],
    }])
}
