//! A schedule tick as two waves (docs/decisions.md 2.3 "Round trips", #664): the opening one takes
//! the tick lock and reads the states ([`tick_item`], [`schedules_item`]); the closing one, sent with
//! the `COMMIT`, enqueues the firings whose kind has no job pending ([`firings_item`], the busy check
//! and the insert in one statement), writes the new states ([`set_schedules_item`]) and moves the due
//! states of schedules the worker does not run ([`defer_unknown_item`]). A failed tick's deferral is
//! one wave too ([`defer_due_item`]). For a tenant the caller believes held the states come with
//! whether the database still holds it ([`schedules_held_item`]).

use std::collections::HashMap;

use serde_json::Value as Json;

use super::{
    DEFER_DUE, DEFER_UNKNOWN, Enqueue, SCHEDULES, SET_SCHEDULES, ScheduleState, TICK, TICK_LOCK,
    TICK_WAIT, WAKE_MISSED, bound, cell_int, cell_text, decode, int, statement,
};
use crate::db::{Answer, Fixed, Row};
use crate::error::DbError;
use crate::query::{Statement, TenantId, Value};

/// Adds every job of `$2` (as [`super::enqueue_all`]) whose kind has no job of the tenant `ready` or
/// `running` or `parked` (a parked job runs once its tenant is admitted, so it covers the firing), in
/// one statement: the busy check reads, per distinct kind, one `LATERAL` probe with `LIMIT 1` on the
/// ready, the running-kind and the parked-kind index (the probe of [`super::BUSY_KINDS`], never a
/// scan of a backlog), and the insert skips the busy kinds. Both see the statement's one
/// snapshot, so a kind is busy exactly as it was before the firings. Answers a row per job added
/// (its id, the kind NULL) and a row per busy kind (the kind, the id NULL). Public so the plan gate
/// (`tests/queue_plans.rs`) explains exactly this text.
pub const FIRINGS: &str = "WITH x AS MATERIALIZED (SELECT * FROM jsonb_to_recordset($2::jsonb) \
     AS x(\"kind\" text, \"payload\" jsonb, \"run_as_user\" int8, \"run_as_role\" text, \
     \"max_attempts\" int8, \"delay\" float8, \"key\" text)), \
     b AS MATERIALIZED (SELECT k.\"kind\" FROM (SELECT DISTINCT x.\"kind\" FROM x) AS k \
     CROSS JOIN LATERAL (SELECT 1 FROM ((SELECT 1 FROM \"zn_job\" AS q \
     WHERE q.\"tenant_id\" = $1::int8 AND q.\"state\" = 'ready' AND q.\"kind\" = k.\"kind\" \
     ORDER BY q.\"kind\", q.\"run_at\", q.\"id\" LIMIT 1) \
     UNION ALL (SELECT 1 FROM \"zn_job\" AS r WHERE r.\"tenant_id\" = $1::int8 \
     AND r.\"state\" = 'running' AND r.\"kind\" = k.\"kind\" LIMIT 1) \
     UNION ALL (SELECT 1 FROM \"zn_job\" AS s WHERE s.\"tenant_id\" = $1::int8 \
     AND s.\"state\" = 'parked' AND s.\"kind\" = k.\"kind\" LIMIT 1)) AS p LIMIT 1) AS busy), \
     i AS (INSERT INTO \"zn_job\" (\"tenant_id\", \"kind\", \"payload\", \"run_as_user\", \
     \"run_as_role\", \"max_attempts\", \"run_at\", \"idempotency_key\") \
     SELECT $1::int8, x.\"kind\", coalesce(x.\"payload\", 'null'::jsonb), x.\"run_as_user\", \
     x.\"run_as_role\", x.\"max_attempts\", now() + make_interval(secs => x.\"delay\"), x.\"key\" \
     FROM x WHERE NOT EXISTS (SELECT 1 FROM b WHERE b.\"kind\" = x.\"kind\") \
     ON CONFLICT (\"tenant_id\", \"idempotency_key\") DO NOTHING RETURNING \"id\") \
     SELECT NULL::text, i.\"id\" FROM i UNION ALL SELECT b.\"kind\", NULL::int8 FROM b";

/// What a [`firings_item`] did: the ids it added, ascending (a job whose idempotency key is already
/// taken adds nothing), and the kinds it skipped because a job of theirs was pending, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Firings {
    pub enqueued: Vec<i64>,
    pub busy: Vec<String>,
}

/// The tenant's tick lock taken without waiting, as a wave item ([`tick_of`]).
#[must_use]
pub fn tick_item(tenant: TenantId) -> Fixed {
    fixed(tenant, tick_statement(tenant), true, "schedule tick")
}

/// The database's now in epoch seconds when a [`tick_item`] took the lock, `None` when another
/// transaction holds it.
///
/// # Errors
/// `ZN-S322` when the answer is not the tick's row.
pub fn tick_of(answer: Option<&Answer>) -> Result<Option<i64>, DbError> {
    ticked(rows_of(answer, "schedule tick")?)
}

/// Every schedule state of the tenant, as a wave item ([`schedules_of`]).
#[must_use]
pub fn schedules_item(tenant: TenantId) -> Fixed {
    fixed(tenant, schedules_statement(tenant), true, "schedule states")
}

/// The states a [`schedules_item`] read.
///
/// # Errors
/// `ZN-S322` when the answer is not the states' rows or one is malformed.
pub fn schedules_of(answer: Option<&Answer>) -> Result<Vec<ScheduleState>, DbError> {
    states(rows_of(answer, "schedule states")?)
}

/// [`FIRINGS`] for `jobs` (the caller bounds them: one per schedule), as a wave item ([`firings_of`]);
/// `None` for no jobs (no statement).
#[must_use]
pub fn firings_item(tenant: TenantId, jobs: &[Enqueue]) -> Option<Fixed> {
    (!jobs.is_empty()).then(|| {
        let params = bound(vec![int(tenant.0), jobs_json(jobs)]);
        fixed(
            tenant,
            statement(FIRINGS.to_owned(), params),
            true,
            "schedule firings",
        )
    })
}

/// What a [`firings_item`] answered.
///
/// # Errors
/// `ZN-S322` when the answer is not the firings' rows or a row is neither an id nor a kind.
pub fn firings_of(answer: Option<&Answer>) -> Result<Firings, DbError> {
    let mut out = Firings::default();
    for r in rows_of(answer, "schedule firings")? {
        match (cell_text(r, 0), cell_int(r, 1)) {
            (None, Some(id)) => out.enqueued.push(id),
            (Some(kind), None) => out.busy.push(kind),
            _ => {
                return Err(DbError::Decode(
                    "the schedule firings answered a malformed row".into(),
                ));
            }
        }
    }
    out.enqueued.sort_unstable();
    out.busy.sort();
    Ok(out)
}

/// The new `states` (as [`super::set_schedules`]: a name listed twice is written once, as its last
/// entry) as a wave item answering a count; `None` for no states (no statement).
#[must_use]
pub fn set_schedules_item(tenant: TenantId, states: &[ScheduleState]) -> Option<Fixed> {
    set_schedules_statement(tenant, states)
        .map(|st| fixed(tenant, st, false, "schedule state write"))
}

/// The tenant's due states whose name is not in `known` moved `secs` ahead (as
/// [`super::defer_unknown`]), as a wave item answering a count.
#[must_use]
pub fn defer_unknown_item(tenant: TenantId, known: &[String], secs: u32) -> Fixed {
    let params = bound(vec![
        int(tenant.0),
        int(i64::from(secs)),
        Value::Json(Json::from(known.to_vec())),
    ]);
    fixed(
        tenant,
        statement(DEFER_UNKNOWN.to_owned(), params),
        false,
        "unknown schedule deferral",
    )
}

/// Every due state of the tenant moved `secs` ahead (as [`super::defer_due`], after a failed tick),
/// as a wave item answering a count.
#[must_use]
pub fn defer_due_item(tenant: TenantId, secs: u32) -> Fixed {
    let params = bound(vec![int(tenant.0), int(i64::from(secs))]);
    fixed(
        tenant,
        statement(DEFER_DUE.to_owned(), params),
        false,
        "due schedule deferral",
    )
}

// ── shared with the one-statement functions of `queue.rs` ──

pub(super) fn tick_statement(tenant: TenantId) -> Statement {
    let params = bound(vec![int(i64::from(TICK_LOCK)), int(tenant.0)]);
    statement(TICK.to_owned(), params)
}

pub(super) fn ticked(rows: &[Row]) -> Result<Option<i64>, DbError> {
    let row = decode("tick", rows.first())?;
    match row.first() {
        Some(Some(Value::Bool(true))) => Ok(Some(decode("time", cell_int(row, 1))?)),
        Some(Some(Value::Bool(false))) => Ok(None),
        _ => Err(DbError::Decode("the tick lock returned no answer".into())),
    }
}

pub(super) fn schedules_statement(tenant: TenantId) -> Statement {
    statement(SCHEDULES.to_owned(), bound(vec![int(tenant.0)]))
}

pub(super) fn states(rows: &[Row]) -> Result<Vec<ScheduleState>, DbError> {
    rows.iter()
        .map(|r| {
            Ok(ScheduleState {
                name: decode("schedule name", cell_text(r, 0))?,
                cron: decode("schedule cron", cell_text(r, 1))?,
                next_at: decode("schedule time", cell_int(r, 2))?,
                missed: matches!(r.get(3), Some(Some(Value::Bool(true)))),
            })
        })
        .collect()
}

pub(super) fn set_schedules_statement(
    tenant: TenantId,
    states: &[ScheduleState],
) -> Option<Statement> {
    if states.is_empty() {
        return None;
    }
    // An upsert may not touch a row twice: the last entry of a name wins, as row by row.
    let mut at: HashMap<&str, usize> = HashMap::new();
    let mut list: Vec<Json> = Vec::with_capacity(states.len());
    for st in states {
        let row = serde_json::json!({
            "name": st.name, "cron": st.cron, "next_at": st.next_at, "missed": st.missed,
        });
        if let Some(slot) = at.get(st.name.as_str()).and_then(|&i| list.get_mut(i)) {
            *slot = row;
        } else {
            at.insert(&st.name, list.len());
            list.push(row);
        }
    }
    let params = bound(vec![int(tenant.0), Value::Json(Json::Array(list))]);
    Some(statement(SET_SCHEDULES.to_owned(), params))
}

/// `jobs` as the `$2` of [`super::enqueue_all`] and [`FIRINGS`].
pub(super) fn jobs_json(jobs: &[Enqueue]) -> Value {
    let list: Vec<Json> = jobs
        .iter()
        .map(|job| {
            serde_json::json!({
                "kind": job.kind,
                "payload": job.payload,
                "run_as_user": job.run_as_user,
                "run_as_role": job.run_as_role,
                "max_attempts": job.max_attempts.max(1),
                "delay": job.delay_secs,
                "key": job.idempotency_key,
            })
        })
        .collect();
    Value::Json(Json::Array(list))
}

fn fixed(tenant: TenantId, statement: Statement, rows: bool, what: &'static str) -> Fixed {
    Fixed {
        tenant,
        statement,
        rows,
        what,
        audit: None,
    }
}

fn rows_of<'a>(answer: Option<&'a Answer>, what: &str) -> Result<&'a [Row], DbError> {
    match answer {
        Some(Answer::Rows(rows)) => Ok(rows),
        _ => Err(DbError::Decode(format!("the {what} answered no rows"))),
    }
}

// ── a held tenant's states, and whether the hold is still there | #994 ──

/// Every schedule state of the tenant as [`SCHEDULES`] reads them, each row with whether the tenant
/// has a hold row now ([`crate::across::HOLD_TABLE`], one probe of its primary key for the whole
/// statement), so a tick for a tenant its worker's view calls held knows whether the hold ended
/// since, in the read it sends anyway. The table is the install executor's: sent only for a tenant
/// a hold view listed, so the table is there.
const SCHEDULES_HELD: &str = "SELECT \"name\", \"cron\", floor(extract(epoch FROM \"next_at\"))::int8, \
     \"missed\", EXISTS (SELECT 1 FROM \"zn_tenant_hold\" AS h WHERE h.\"tenant_id\" = $1::int8) \
     FROM \"zn_job_schedule\" WHERE \"tenant_id\" = $1::int8";

/// [`schedules_item`] with whether the tenant is still held ([`schedules_held_of`]).
#[must_use]
pub fn schedules_held_item(tenant: TenantId) -> Fixed {
    let st = statement(SCHEDULES_HELD.to_owned(), bound(vec![int(tenant.0)]));
    fixed(tenant, st, true, "schedule states of a held tenant")
}

/// The states a [`schedules_held_item`] read, and whether the tenant has a hold now (`true` for a
/// tenant with no state: there is nothing to decide on).
///
/// # Errors
/// `ZN-S322` when the answer is not the states' rows or one is malformed.
pub fn schedules_held_of(answer: Option<&Answer>) -> Result<(Vec<ScheduleState>, bool), DbError> {
    let rows = rows_of(answer, "schedule states of a held tenant")?;
    let held = match rows.first().map(|r| r.get(4)) {
        None => true,
        Some(Some(Some(Value::Bool(held)))) => *held,
        Some(_) => {
            return Err(DbError::Decode(
                "the schedule states came without the tenant's hold".into(),
            ));
        }
    };
    Ok((states(rows)?, held))
}

/// The missed schedules' wake ([`super::wake_missed`]) as a wave item answering a count.
#[must_use]
pub fn wake_missed_item(tenant: TenantId) -> Fixed {
    fixed(
        tenant,
        wake_statement(tenant),
        false,
        "missed schedule wake",
    )
}

pub(super) fn wake_statement(tenant: TenantId) -> Statement {
    statement(WAKE_MISSED.to_owned(), bound(vec![int(tenant.0)]))
}

/// The wait for the tenant's running tick ([`super::tick_wait`]) as a wave item answering a count,
/// its own item before the one that reads what that tick wrote.
#[must_use]
pub fn tick_wait_item(tenant: TenantId) -> Fixed {
    fixed(
        tenant,
        tick_wait_statement(tenant),
        false,
        "schedule tick wait",
    )
}

pub(super) fn tick_wait_statement(tenant: TenantId) -> Statement {
    let params = bound(vec![int(i64::from(TICK_LOCK)), int(tenant.0)]);
    statement(TICK_WAIT.to_owned(), params)
}

#[cfg(test)]
mod tests;
