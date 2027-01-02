//! The DDL of the job queue: `zn_job` and `zn_job_schedule`, tenant tables with FORCE RLS and grants
//! to the application role (docs/decisions.md 2.3). zn-jobs puts them in its framework migration.

use super::{JOB_TABLE, RELEASED_STATES, SCHEDULE_TABLE, STATES};
use crate::IdentError;
use crate::ddl::{
    AppRole, Check, Column, ColumnType, Compare, CreateTable, DdlOp, DefaultExpr, Generated,
    Identity, Index, IndexFilter, Literal, NamedCheck, PartialIndex, PrimaryKey, SqlText,
    TENANT_COLUMN, TableColumn,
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

fn identity(table: &str, generated: Generated) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Identity(Identity {
        column: id("id")?,
        sequence: object(table, "id", "seq")?,
        start: 1,
        generated,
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
            identity(t, Generated::Always)?,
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
                    values: STATES[..RELEASED_STATES]
                        .iter()
                        .copied()
                        .filter_map(SqlText::new)
                        .collect(),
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
    // Released with `jobs-0001-queue`, so built still; `jobs-0009-drop-state-ix` drops it (#595,
    // [`state_index_drop`]).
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
            identity(t, Generated::Always)?,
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
    let finished = STATES[2..RELEASED_STATES]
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

// ── the running jobs by kind and by attempt | lease kinds (#598) ──

/// `state = 'running' AND attempts <compare> max_attempts`.
fn running(compare: Compare) -> Result<IndexFilter, IdentError> {
    let running = SqlText::new(STATES[1])
        .map(Literal::Text)
        // Only a NUL makes a text unrenderable.
        .ok_or(IdentError::InvalidChar('\0'))?;
    Ok(IndexFilter::EqualsAndCompare {
        column: id("state")?,
        value: running,
        left: id("attempts")?,
        compare,
        right: id("max_attempts")?,
    })
}

/// The ops of `jobs-0004-lease-kinds` (#598), two partial indexes built concurrently that split the
/// running jobs by their attempts, so no branch of the lease walks rows it never takes:
/// - `zn_job__kind_lease__ix (tenant_id, kind, lease_until) WHERE state = 'running' AND attempts <
///   max_attempts`: the lease's expired branch per kind (a backlog of expired jobs of kinds the worker
///   does not run is never read), the walk of the kinds of running jobs with attempts left, and the
///   burial of those of a kind no worker ran within the grace;
/// - `zn_job__last_attempt__ix (tenant_id, lease_until) WHERE state = 'running' AND attempts >=
///   max_attempts`: the burial of the jobs whose lease ran out on their last attempt, which no longer
///   walks the running jobs with attempts left before them.
///
/// A row enters the second only when it is leased for its last attempt, so a lease writes one index
/// entry more than before (the first), measured in docs/decisions.md 2.3 "Leases".
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn lease_kind_indexes() -> Result<Vec<DdlOp>, IdentError> {
    let t = JOB_TABLE;
    let index = |subject: &str, columns: &[&str]| -> Result<Index, IdentError> {
        Ok(Index {
            name: object(t, subject, "ix")?,
            table: id(t)?,
            columns: columns.iter().map(|c| id(c)).collect::<Result<_, _>>()?,
            unique: false,
            desc_nulls_last: Vec::new(),
        })
    };
    Ok(vec![
        DdlOp::CreatePartialIndex(PartialIndex {
            index: index("kind_lease", &[TENANT_COLUMN, "kind", "lease_until"])?,
            filter: running(Compare::Less)?,
        }),
        DdlOp::CreatePartialIndex(PartialIndex {
            index: index("last_attempt", &[TENANT_COLUMN, "lease_until"])?,
            filter: running(Compare::AtLeast)?,
        }),
    ])
}

// ── the dead jobs by kind | requeue of a dead job (#660) ──

/// The ops of `jobs-0007-dead-kind` (#660), one partial index built concurrently:
/// `zn_job__dead_kind__ix (tenant_id, kind, id) WHERE state = 'dead'`, which a requeue by kind reads
/// in keyset pages by id ([`super::PICK_BY_KIND`]), so a page reads in proportion to the page, never
/// the kind's other dead rows or another kind's. Without it a page read the purge's index and sorted
/// the ties of one burial's `finished_at`. A death writes one index entry more.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn dead_kind_index() -> Result<Vec<DdlOp>, IdentError> {
    let t = JOB_TABLE;
    let dead = SqlText::new(STATES[3])
        .map(Literal::Text)
        // Only a NUL makes a text unrenderable.
        .ok_or(IdentError::InvalidChar('\0'))?;
    Ok(vec![DdlOp::CreatePartialIndex(PartialIndex {
        index: Index {
            name: object(t, "dead_kind", "ix")?,
            table: id(t)?,
            columns: vec![id(TENANT_COLUMN)?, id("kind")?, id("id")?],
            unique: false,
            desc_nulls_last: Vec::new(),
        },
        filter: IndexFilter::Equals {
            column: id("state")?,
            value: dead,
        },
    })])
}

// ── the running jobs by kind | the busy and firing probes (#717) ──

/// The ops of `jobs-0008-running-kind` (#717), one partial index built concurrently:
/// `zn_job__running_kind__ix (tenant_id, kind) WHERE state = 'running'`, which the running branch of
/// the busy check ([`super::BUSY_KINDS`]) and of a tick's firings ([`super::FIRINGS`]) probe with
/// `LIMIT 1`. Neither `zn_job__kind_lease__ix` (running jobs with attempts left only) nor
/// `zn_job__running__ix` (by `lease_until`, not kind) answers that probe, so a kind with no running
/// job walked every running row of the tenant, or the whole table (measured 122 to 161 ms, a
/// sequential scan of 1.01M rows, beside 90,000 running jobs; 0.7 ms and 2 buffers with this index).
/// A lease writes one index entry more.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn running_kind_index() -> Result<Vec<DdlOp>, IdentError> {
    let t = JOB_TABLE;
    let running = SqlText::new(STATES[1])
        .map(Literal::Text)
        // Only a NUL makes a text unrenderable.
        .ok_or(IdentError::InvalidChar('\0'))?;
    Ok(vec![DdlOp::CreatePartialIndex(PartialIndex {
        index: Index {
            name: object(t, "running_kind", "ix")?,
            table: id(t)?,
            columns: vec![id(TENANT_COLUMN)?, id("kind")?],
            unique: false,
            desc_nulls_last: Vec::new(),
        },
        filter: IndexFilter::Equals {
            column: id("state")?,
            value: running,
        },
    })])
}

// ── the state index leaves | drop the state index (#595) ──

/// The ops of `jobs-0009-drop-state-ix` (#595), the contract that ends `zn_job__state__ix
/// (tenant_id, state, run_at)` of `jobs-0001-queue`, dropped concurrently (`IF EXISTS`, so a second
/// run and a fresh install, where `jobs-0001-queue` still builds it on the empty table, end alike).
/// No statement reads it: each state's readers have their own partial index (the ready ones
/// `zn_job__kind_ready__ix` and `zn_job__ready__ix`, the running ones `zn_job__running_kind__ix`,
/// `zn_job__kind_lease__ix`, `zn_job__last_attempt__ix` and `zn_job__running__ix`, the finished ones
/// `zn_job__finished__ix` and `zn_job__dead_kind__ix`), and the rest probe the primary key
/// (`tests/queue_plans.rs` proves each plan with the index still in place). It held every row and
/// every state change wrote an entry into it: 45 to 51 MB at 1M jobs, scanned 10 times against
/// 10,236 on the running index (the reviews of 2026-12-24 and 2026-12-25b).
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn state_index_drop() -> Result<Vec<DdlOp>, IdentError> {
    Ok(vec![DdlOp::DropIndex {
        name: object(JOB_TABLE, "state", "ix")?,
    }])
}

// ── a suspended tenant's jobs set aside | parked jobs (#753) ──

/// The state check of `zn_job` over every one of [`STATES`].
fn state_check() -> Result<NamedCheck, IdentError> {
    Ok(NamedCheck {
        name: object(JOB_TABLE, "state", "ck")?,
        check: Check::OneOf {
            column: id("state")?,
            values: STATES.into_iter().filter_map(SqlText::new).collect(),
        },
    })
}

/// The ops of `jobs-0010-parked` (#753, docs/decisions.md 2.3 "Parked jobs of a suspended tenant"):
/// - the state check widened to `parked` and `held` (#749's, which writes it later), dropped and added
///   again `NOT VALID` in one statement, so no moment is left without a check and no row is read
///   under its brief `ACCESS EXCLUSIVE` lock;
/// - then validated in its own step, which reads every row under `SHARE UPDATE EXCLUSIVE`, so the
///   queue's writers go on;
/// - then `zn_job__parked__ix (tenant_id) WHERE state = 'parked'`, built concurrently, which the walk
///   of the tenants holding parked jobs and each tenant's unpark page read until
///   [`parked_index_drop`]; the queue's other rows never touch it.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn parked_states() -> Result<Vec<DdlOp>, IdentError> {
    let t = JOB_TABLE;
    let parked = SqlText::new(STATES[4])
        .map(Literal::Text)
        // Only a NUL makes a text unrenderable.
        .ok_or(IdentError::InvalidChar('\0'))?;
    Ok(vec![
        DdlOp::AddCheck {
            table: id(t)?,
            check: state_check()?,
            replace: true,
        },
        DdlOp::ValidateConstraint {
            table: id(t)?,
            name: object(t, "state", "ck")?,
        },
        DdlOp::CreatePartialIndex(PartialIndex {
            index: Index {
                name: object(t, "parked", "ix")?,
                table: id(t)?,
                columns: vec![id(TENANT_COLUMN)?],
                unique: false,
                desc_nulls_last: Vec::new(),
            },
            filter: IndexFilter::Equals {
                column: id("state")?,
                value: parked,
            },
        }),
    ])
}

// ── parked jobs by kind | #994 ──

/// `zn_job__parked_kind__ix (tenant_id, kind) WHERE state = 'parked'` (`jobs-0014-parked-kind`), which
/// the parked branch of the busy check ([`super::BUSY_KINDS`]) and of a tick's firings
/// ([`super::FIRINGS`]) probe with `LIMIT 1`: an index of the tenant only would read every parked row
/// of the tenant for a kind with no parked job. It leads with the tenant, so the unpark page
/// ([`super::UNPARK`]) and the walk of the tenants holding parked jobs (`zn_parked_tenants`, one
/// descent per tenant) read it too (#1028). Built concurrently.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn parked_kind_index() -> Result<Vec<DdlOp>, IdentError> {
    let t = JOB_TABLE;
    let parked = SqlText::new(STATES[4])
        .map(Literal::Text)
        // Only a NUL makes a text unrenderable.
        .ok_or(IdentError::InvalidChar('\0'))?;
    Ok(vec![DdlOp::CreatePartialIndex(PartialIndex {
        index: Index {
            name: object(t, "parked_kind", "ix")?,
            table: id(t)?,
            columns: vec![id(TENANT_COLUMN)?, id("kind")?],
            unique: false,
            desc_nulls_last: Vec::new(),
        },
        filter: IndexFilter::Equals {
            column: id("state")?,
            value: parked,
        },
    })])
}

// ── the older parked index leaves | #1028 ──

/// The ops of `jobs-0015-drop-parked-ix` (#1028), the contract that ends `zn_job__parked__ix
/// (tenant_id)` of `jobs-0010-parked`, dropped concurrently (`IF EXISTS`, so a second run and a
/// fresh install, where `jobs-0010-parked` still builds it on the empty table, end alike).
/// `zn_job__parked_kind__ix` ([`parked_kind_index`]), which the release before builds, serves every
/// statement that reads parked jobs, and no statement names an index, so the release before runs
/// without this one. With both there the planner may take this one for a kind's probe and read every
/// parked row of the tenant (4,241 buffers beside 300,000 parked jobs).
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn parked_index_drop() -> Result<Vec<DdlOp>, IdentError> {
    Ok(vec![DdlOp::DropIndex {
        name: object(JOB_TABLE, "parked", "ix")?,
    }])
}
