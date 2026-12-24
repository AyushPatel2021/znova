//! The DDL of the job queue: `zn_job` and `zn_job_schedule`, tenant tables with FORCE RLS and grants
//! to the application role (docs/decisions.md 2.3). zn-jobs puts them in its framework migration.

use super::{JOB_TABLE, SCHEDULE_TABLE, STATES};
use crate::IdentError;
use crate::ddl::{
    AppRole, Check, Column, ColumnType, CreateTable, DdlOp, DefaultExpr, Identity, Index,
    IndexFilter, Literal, NamedCheck, PartialIndex, PrimaryKey, SqlText, TENANT_COLUMN,
    TableColumn,
};
use crate::ident::Ident;

fn id(name: &str) -> Result<Ident, IdentError> {
    Ident::new(name)
}

/// `<table>__<subject>__<kind>`, as `zn_engine::physical::object_name` names it.
fn object(table: &str, subject: &str, kind: &str) -> Result<Ident, IdentError> {
    id(&format!("{table}__{subject}__{kind}"))
}

fn column(
    name: &str,
    ty: ColumnType,
    not_null: bool,
    default: Option<DefaultExpr>,
) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty,
        not_null,
        default,
    }))
}

fn identity(table: &str) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Identity(Identity {
        column: id("id")?,
        sequence: object(table, "id", "seq")?,
        start: 1,
    }))
}

fn max_chars(table: &str, name: &str, max: u32) -> Result<NamedCheck, IdentError> {
    Ok(NamedCheck {
        name: object(table, name, "ck")?,
        check: Check::MaxChars {
            column: id(name)?,
            max,
        },
    })
}

fn job(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let t = JOB_TABLE;
    let ready = SqlText::new(STATES[0]).map(|s| DefaultExpr::Value(Literal::Text(s)));
    let zero = Some(DefaultExpr::Value(Literal::Int(0)));
    let now = Some(DefaultExpr::Now);
    let table = CreateTable {
        table: id(t)?,
        columns: vec![
            identity(t)?,
            column(TENANT_COLUMN, ColumnType::Bigint, true, None)?,
            column("kind", ColumnType::Text, true, None)?,
            column("payload", ColumnType::Jsonb, true, None)?,
            column("run_as_user", ColumnType::Bigint, false, None)?,
            column("run_as_role", ColumnType::Text, false, None)?,
            column("state", ColumnType::Text, true, ready)?,
            column("attempts", ColumnType::Bigint, true, zero)?,
            column("max_attempts", ColumnType::Bigint, true, None)?,
            column("run_at", ColumnType::Timestamptz, true, now.clone())?,
            column("lease_until", ColumnType::Timestamptz, false, None)?,
            column("lease_token", ColumnType::Text, false, None)?,
            column("idempotency_key", ColumnType::Text, false, None)?,
            column("last_error", ColumnType::Text, false, None)?,
            column("created_at", ColumnType::Timestamptz, true, now)?,
            column("finished_at", ColumnType::Timestamptz, false, None)?,
        ],
        primary_key: PrimaryKey {
            name: object(t, "id", "pk")?,
            columns: vec![id(TENANT_COLUMN)?, id("id")?],
        },
        checks: vec![
            NamedCheck {
                name: object(t, "state", "ck")?,
                check: Check::OneOf {
                    column: id("state")?,
                    values: STATES.into_iter().filter_map(SqlText::new).collect(),
                },
            },
            max_chars(t, "kind", 128)?,
            max_chars(t, "run_as_role", 128)?,
            max_chars(t, "lease_token", 64)?,
            max_chars(t, "idempotency_key", 256)?,
            max_chars(t, "last_error", 2000)?,
        ],
        app_role: app_role.clone(),
    };
    let key = Index {
        name: object(t, "idempotency_key", "uq")?,
        table: id(t)?,
        columns: vec![id(TENANT_COLUMN)?, id("idempotency_key")?],
        unique: true,
        desc_nulls_last: Vec::new(),
    };
    let due = Index {
        name: object(t, "state", "ix")?,
        table: id(t)?,
        columns: vec![id(TENANT_COLUMN)?, id("state")?, id("run_at")?],
        unique: false,
        desc_nulls_last: Vec::new(),
    };
    Ok(vec![
        DdlOp::CreateTable(table),
        DdlOp::CreateIndex(key),
        DdlOp::CreateIndex(due),
    ])
}

fn schedule(app_role: &AppRole) -> Result<DdlOp, IdentError> {
    let t = SCHEDULE_TABLE;
    Ok(DdlOp::CreateTable(CreateTable {
        table: id(t)?,
        columns: vec![
            identity(t)?,
            column(TENANT_COLUMN, ColumnType::Bigint, true, None)?,
            column("name", ColumnType::Text, true, None)?,
            column("cron", ColumnType::Text, true, None)?,
            column("next_at", ColumnType::Timestamptz, true, None)?,
        ],
        primary_key: PrimaryKey {
            name: object(t, "name", "pk")?,
            columns: vec![id(TENANT_COLUMN)?, id("name")?],
        },
        checks: vec![max_chars(t, "name", 160)?, max_chars(t, "cron", 100)?],
        app_role: app_role.clone(),
    }))
}

/// The ops that create the queue tables, granting DML to `app_role`.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn tables(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let mut ops = job(app_role)?;
    ops.push(schedule(app_role)?);
    Ok(ops)
}

/// The ops of `jobs-0002-lease`: `zn_job_schedule.missed` (`boolean NOT NULL DEFAULT false`: a firing
/// missed while the tenant was not admitted, run once on admission), and `zn_job (tenant_id, kind,
/// run_at, id) WHERE state = 'ready'`, the index the lease's per-kind ready branch and the busy check
/// read (audit 3 T6), built concurrently.
/// The other partial indexes of the queue (ready jobs by `run_at`, running jobs by `lease_until`) come
/// with `sql-0001-across`, whose listings walk them.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn lease_indexes() -> Result<Vec<DdlOp>, IdentError> {
    let t = JOB_TABLE;
    let ready = SqlText::new(STATES[0])
        .map(Literal::Text)
        // Only a NUL makes a text unrenderable.
        .ok_or(IdentError::InvalidChar('\0'))?;
    // A constant default: Postgres adds the column without rewriting the table.
    let missed = DdlOp::AddColumn {
        table: id(SCHEDULE_TABLE)?,
        column: Column {
            name: id("missed")?,
            ty: ColumnType::Boolean,
            not_null: true,
            default: Some(DefaultExpr::Value(Literal::Bool(false))),
        },
    };
    Ok(vec![
        missed,
        DdlOp::CreatePartialIndex(PartialIndex {
            index: Index {
                name: object(t, "kind_ready", "ix")?,
                table: id(t)?,
                columns: vec![id(TENANT_COLUMN)?, id("kind")?, id("run_at")?, id("id")?],
                unique: false,
                desc_nulls_last: Vec::new(),
            },
            filter: IndexFilter::Equals {
                column: id("state")?,
                value: ready,
            },
        }),
    ])
}

// ── the purge's index | job purge index ──

/// The ops of `jobs-0003-purge`: `zn_job (tenant_id, state, finished_at) WHERE state IN ('done',
/// 'dead')`, the index the hourly purge (`PURGE`) reads, built concurrently. Without it each sweep
/// walked every finished job of the tenant still inside its retention (measured 173 to 240 ms on 1.26M
/// rows when nothing was due, 0.3 ms with it). Only finished jobs are in it, so the queue's ready and
/// running rows never touch it.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn purge_index() -> Result<Vec<DdlOp>, IdentError> {
    let t = JOB_TABLE;
    let finished = STATES[2..]
        .iter()
        .map(|state| {
            SqlText::new(state)
                .map(Literal::Text)
                // Only a NUL makes a text unrenderable.
                .ok_or(IdentError::InvalidChar('\0'))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(vec![DdlOp::CreatePartialIndex(PartialIndex {
        index: Index {
            name: object(t, "finished", "ix")?,
            table: id(t)?,
            columns: vec![id(TENANT_COLUMN)?, id("state")?, id("finished_at")?],
            unique: false,
            desc_nulls_last: Vec::new(),
        },
        filter: IndexFilter::OneOf {
            column: id("state")?,
            values: finished,
        },
    })])
}
