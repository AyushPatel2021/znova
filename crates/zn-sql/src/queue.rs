//! The job queue's statements (docs/decisions.md 2.3): fixed and parameterised, each run in a [`Tx`] of
//! one tenant and filtered on that tenant besides row-level security. The query model has no `FOR
//! UPDATE SKIP LOCKED`, `ON CONFLICT` or advisory locks, and only the queue needs them, so they live
//! here, next to the tables they read ([`tables`]).
//!
//! Every time is the database's (`now()` of the statement's transaction), so workers on different
//! machines agree on when a lease ends. Times cross as whole epoch seconds, except a lease's length
//! (fractional seconds, so a worker's own deadline never outlives it).

mod tables;

use serde_json::Value as Json;

use crate::db::{Row, Tx};
use crate::error::DbError;
use crate::query::{Statement, Value};

pub use tables::tables;

/// The queue: one row per job.
pub const JOB_TABLE: &str = "zn_job";
/// When each schedule of the tenant fires next.
pub const SCHEDULE_TABLE: &str = "zn_job_schedule";
/// Job states: waiting for `run_at`, leased by a worker, finished, given up.
pub const STATES: [&str; 4] = ["ready", "running", "done", "dead"];
/// The advisory-lock namespace of the tick (`znjb`); the second key is the tenant.
pub const TICK_LOCK: i32 = 0x7a6e_6a62;

const ENQUEUE: &str = "INSERT INTO \"zn_job\" (\"tenant_id\", \"kind\", \"payload\", \"run_as_user\", \
     \"run_as_role\", \"max_attempts\", \"run_at\", \"idempotency_key\") VALUES ($1::int8, $2::text, \
     $3::jsonb, $4::int8, $5::text, $6::int8, now() + make_interval(secs => $7::float8), $8::text) \
     ON CONFLICT (\"tenant_id\", \"idempotency_key\") DO NOTHING RETURNING \"id\"";
/// A running job whose lease ran out on its last attempt will not be leased again.
const BURY_EXPIRED: &str = "UPDATE \"zn_job\" SET \"state\" = 'dead', \"finished_at\" = now(), \
     \"lease_until\" = NULL, \"lease_token\" = NULL, \
     \"last_error\" = 'ZN-J704: the lease ran out on the last attempt' \
     WHERE \"tenant_id\" = $1::int8 AND \"state\" = 'running' AND \"lease_until\" < now() \
     AND \"attempts\" >= \"max_attempts\"";
const LEASE: &str = "UPDATE \"zn_job\" AS j SET \"state\" = 'running', \"attempts\" = j.\"attempts\" + 1, \
     \"lease_until\" = now() + make_interval(secs => $3::float8), \
     \"lease_token\" = gen_random_uuid()::text \
     WHERE j.\"tenant_id\" = $1::int8 AND j.\"id\" IN (SELECT c.\"id\" FROM \"zn_job\" AS c \
     WHERE c.\"tenant_id\" = $1::int8 AND ((c.\"state\" = 'ready' AND c.\"run_at\" <= now()) \
     OR (c.\"state\" = 'running' AND c.\"lease_until\" < now() AND c.\"attempts\" < c.\"max_attempts\")) \
     AND c.\"kind\" IN (SELECT jsonb_array_elements_text($4::jsonb)) \
     ORDER BY c.\"run_at\", c.\"id\" LIMIT $2::int8 FOR UPDATE SKIP LOCKED) \
     RETURNING j.\"id\", j.\"kind\", j.\"payload\", j.\"run_as_user\", j.\"run_as_role\", \
     j.\"attempts\", j.\"max_attempts\", j.\"lease_token\"";
/// Matches only while the lease is the caller's: same token, still running.
const HELD: &str = "WHERE \"tenant_id\" = $1::int8 AND \"id\" = $2::int8 AND \"state\" = 'running' \
     AND \"lease_token\" = $3::text";
const COMPLETE: &str = "UPDATE \"zn_job\" SET \"state\" = 'done', \"finished_at\" = now(), \
     \"lease_until\" = NULL, \"lease_token\" = NULL, \"last_error\" = NULL ";
const RETRY: &str = "UPDATE \"zn_job\" SET \"state\" = 'ready', \
     \"run_at\" = now() + make_interval(secs => $4::float8), \"lease_until\" = NULL, \
     \"lease_token\" = NULL, \"last_error\" = $5::text ";
const BURY: &str = "UPDATE \"zn_job\" SET \"state\" = 'dead', \"finished_at\" = now(), \
     \"lease_until\" = NULL, \"lease_token\" = NULL, \"last_error\" = $4::text ";
const TICK: &str = "SELECT pg_try_advisory_xact_lock($1::int4, $2::int4), \
     floor(extract(epoch FROM now()))::int8";
const SCHEDULES: &str = "SELECT \"name\", \"cron\", floor(extract(epoch FROM \"next_at\"))::int8 \
     FROM \"zn_job_schedule\" WHERE \"tenant_id\" = $1::int8";
const SET_SCHEDULE: &str = "INSERT INTO \"zn_job_schedule\" (\"tenant_id\", \"name\", \"cron\", \
     \"next_at\") VALUES ($1::int8, $2::text, $3::text, to_timestamp($4::float8)) \
     ON CONFLICT (\"tenant_id\", \"name\") DO UPDATE SET \"cron\" = EXCLUDED.\"cron\", \
     \"next_at\" = EXCLUDED.\"next_at\"";
/// The kinds with a job waiting or running: a schedule of such a kind skips its firing.
const BUSY_KINDS: &str = "SELECT DISTINCT \"kind\" FROM \"zn_job\" WHERE \"tenant_id\" = $1::int8 \
     AND \"state\" IN ('ready', 'running')";
/// Ends any statement of the transaction still running after `$1` milliseconds.
const STATEMENT_TIMEOUT: &str = "SELECT set_config('statement_timeout', $1::text, true)";
const PURGE: &str = "DELETE FROM \"zn_job\" WHERE \"tenant_id\" = $1::int8 AND \"id\" IN \
     (SELECT \"id\" FROM \"zn_job\" WHERE \"tenant_id\" = $1::int8 AND ((\"state\" = 'done' \
     AND \"finished_at\" < now() - make_interval(secs => $2::float8)) OR (\"state\" = 'dead' \
     AND \"finished_at\" < now() - make_interval(secs => $3::float8))) LIMIT $4::int8)";

/// A job to add to the queue of the transaction's tenant.
#[derive(Debug, Clone, PartialEq)]
pub struct Enqueue {
    /// Which handler runs it.
    pub kind: String,
    pub payload: Json,
    /// The user it runs as, or the role (a schedule's), or neither (a framework job).
    pub run_as_user: Option<i64>,
    pub run_as_role: Option<String>,
    /// Leases at most this many times, at least once.
    pub max_attempts: u32,
    /// Seconds from now until it may run.
    pub delay_secs: u32,
    /// Enqueueing a key the tenant already holds adds nothing.
    pub idempotency_key: Option<String>,
}

/// A job a worker leased: run it, then [`complete`], [`retry`] or [`bury`] it with `token`.
#[derive(Debug, Clone, PartialEq)]
pub struct Leased {
    pub id: i64,
    pub kind: String,
    pub payload: Json,
    pub run_as_user: Option<i64>,
    pub run_as_role: Option<String>,
    /// Leases so far, this one included.
    pub attempts: i64,
    pub max_attempts: i64,
    /// Proves the lease; a new lease of the same job gets a new one.
    pub token: String,
}

/// A schedule's state: its name, the cron `next_at` was computed from, and `next_at` in epoch seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleState {
    pub name: String,
    pub cron: String,
    pub next_at: i64,
}

fn statement(sql: String, params: Vec<Option<Value>>) -> Statement {
    Statement { sql, params }
}

fn int(v: i64) -> Value {
    Value::Int(v)
}

fn text(v: &str) -> Value {
    Value::Text(v.to_owned())
}

/// Parameters none of which is NULL.
fn bound(values: Vec<Value>) -> Vec<Option<Value>> {
    values.into_iter().map(Some).collect()
}

fn decode<T>(what: &str, v: Option<T>) -> Result<T, DbError> {
    v.ok_or_else(|| DbError::Decode(format!("the queue returned a malformed {what}")))
}

fn cell_int(row: &Row, i: usize) -> Option<i64> {
    match row.get(i) {
        Some(Some(Value::Int(v))) => Some(*v),
        _ => None,
    }
}

fn cell_text(row: &Row, i: usize) -> Option<String> {
    match row.get(i) {
        Some(Some(Value::Text(v))) => Some(v.clone()),
        _ => None,
    }
}

/// Adds `job` to the queue; its id, or `None` when its idempotency key is already taken.
///
/// # Errors
/// `ZN-S321` and the other statement errors of [`Tx`].
pub async fn enqueue(tx: &Tx, job: &Enqueue) -> Result<Option<i64>, DbError> {
    let tenant = tx.tenant();
    let params = vec![
        Some(int(tenant.0)),
        Some(text(&job.kind)),
        Some(Value::Json(job.payload.clone())),
        job.run_as_user.map(Value::Int),
        job.run_as_role.as_deref().map(text),
        Some(int(i64::from(job.max_attempts.max(1)))),
        Some(int(i64::from(job.delay_secs))),
        job.idempotency_key.as_deref().map(text),
    ];
    let rows = tx
        .rows(tenant, Ok(statement(ENQUEUE.to_owned(), params)))
        .await?;
    Ok(rows.first().and_then(|r| cell_int(r, 0)))
}

/// Makes `dead` every running job whose lease ran out on its last attempt; how many.
///
/// # Errors
/// As [`enqueue`].
pub async fn bury_expired(tx: &Tx) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    tx.count(
        tenant,
        Ok(statement(
            BURY_EXPIRED.to_owned(),
            bound(vec![int(tenant.0)]),
        )),
    )
    .await
}

/// Leases up to `limit` due jobs of `kinds` for `lease`: ready ones whose time came, and running ones
/// whose lease ran out with attempts left. Rows another transaction holds are skipped, never waited
/// for; jobs of other kinds are left to the workers that handle them. The lease ends `lease` after
/// the transaction's start (`now()`).
///
/// # Errors
/// As [`enqueue`]; `ZN-S322` for a row the queue cannot have written.
pub async fn lease(
    tx: &Tx,
    limit: u32,
    lease: std::time::Duration,
    kinds: &[String],
) -> Result<Vec<Leased>, DbError> {
    let tenant = tx.tenant();
    let params = bound(vec![
        int(tenant.0),
        int(i64::from(limit)),
        Value::Float(lease.as_secs_f64()),
        Value::Json(Json::from(kinds.to_vec())),
    ]);
    let rows = tx
        .rows(tenant, Ok(statement(LEASE.to_owned(), params)))
        .await?;
    rows.iter()
        .map(|r| {
            Ok(Leased {
                id: decode("id", cell_int(r, 0))?,
                kind: decode("kind", cell_text(r, 1))?,
                payload: match r.get(2) {
                    Some(Some(Value::Json(j))) => j.clone(),
                    _ => return Err(DbError::Decode("the queue returned no payload".into())),
                },
                run_as_user: cell_int(r, 3),
                run_as_role: cell_text(r, 4),
                attempts: decode("attempt count", cell_int(r, 5))?,
                max_attempts: decode("attempt limit", cell_int(r, 6))?,
                token: decode("lease token", cell_text(r, 7))?,
            })
        })
        .collect()
}

async fn release(tx: &Tx, set: &str, params: Vec<Option<Value>>) -> Result<bool, DbError> {
    let tenant = tx.tenant();
    let n = tx
        .count(tenant, Ok(statement(format!("{set}{HELD}"), params)))
        .await?;
    Ok(n == 1)
}

/// Marks the job `done`; `false` when the lease is no longer `token`'s (it ran out and the job was
/// leased again, or was buried): the caller must then roll its work back.
///
/// # Errors
/// As [`enqueue`].
pub async fn complete(tx: &Tx, id: i64, token: &str) -> Result<bool, DbError> {
    let params = bound(vec![int(tx.tenant().0), int(id), text(token)]);
    release(tx, COMPLETE, params).await
}

/// Puts the job back, due in `delay_secs`, with `error`; `false` as for [`complete`].
///
/// # Errors
/// As [`enqueue`].
pub async fn retry(
    tx: &Tx,
    id: i64,
    token: &str,
    delay_secs: u32,
    error: &str,
) -> Result<bool, DbError> {
    let params = bound(vec![
        int(tx.tenant().0),
        int(id),
        text(token),
        int(i64::from(delay_secs)),
        text(error),
    ]);
    release(tx, RETRY, params).await
}

/// Gives the job up (`dead`) with `error`; `false` as for [`complete`].
///
/// # Errors
/// As [`enqueue`].
pub async fn bury(tx: &Tx, id: i64, token: &str, error: &str) -> Result<bool, DbError> {
    let params = bound(vec![int(tx.tenant().0), int(id), text(token), text(error)]);
    release(tx, BURY, params).await
}

/// Takes the tenant's tick lock for the rest of the transaction without waiting: the database's now in
/// epoch seconds when it is taken, `None` when another transaction holds it.
///
/// # Errors
/// As [`enqueue`].
pub async fn try_tick(tx: &Tx) -> Result<Option<i64>, DbError> {
    let tenant = tx.tenant();
    // The low 32 bits of the tenant id; ids that differ by a multiple of 2^32 share a lock.
    let key = i64::from(i32::from_ne_bytes(
        u32::try_from(tenant.0 & 0xffff_ffff)
            .unwrap_or(0)
            .to_ne_bytes(),
    ));
    let params = bound(vec![int(i64::from(TICK_LOCK)), int(key)]);
    let rows = tx
        .rows(tenant, Ok(statement(TICK.to_owned(), params)))
        .await?;
    let row = decode("tick", rows.first())?;
    match row.first() {
        Some(Some(Value::Bool(true))) => Ok(Some(decode("time", cell_int(row, 1))?)),
        Some(Some(Value::Bool(false))) => Ok(None),
        _ => Err(DbError::Decode("the tick lock returned no answer".into())),
    }
}

/// Every schedule state of the tenant.
///
/// # Errors
/// As [`enqueue`].
pub async fn schedules(tx: &Tx) -> Result<Vec<ScheduleState>, DbError> {
    let tenant = tx.tenant();
    let rows = tx
        .rows(
            tenant,
            Ok(statement(SCHEDULES.to_owned(), bound(vec![int(tenant.0)]))),
        )
        .await?;
    rows.iter()
        .map(|r| {
            Ok(ScheduleState {
                name: decode("schedule name", cell_text(r, 0))?,
                cron: decode("schedule cron", cell_text(r, 1))?,
                next_at: decode("schedule time", cell_int(r, 2))?,
            })
        })
        .collect()
}

/// Writes when schedule `name` fires next (`next_at`, epoch seconds) and the cron that says so.
///
/// # Errors
/// As [`enqueue`].
pub async fn set_schedule(tx: &Tx, name: &str, cron: &str, next_at: i64) -> Result<(), DbError> {
    let tenant = tx.tenant();
    let params = bound(vec![int(tenant.0), text(name), text(cron), int(next_at)]);
    tx.count(tenant, Ok(statement(SET_SCHEDULE.to_owned(), params)))
        .await?;
    Ok(())
}

/// Deletes up to `limit` jobs finished `done` more than `done_secs` ago or `dead` more than
/// `dead_secs` ago; how many.
///
/// # Errors
/// As [`enqueue`].
pub async fn purge(tx: &Tx, done_secs: u32, dead_secs: u32, limit: u32) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    let params = bound(vec![
        int(tenant.0),
        int(i64::from(done_secs)),
        int(i64::from(dead_secs)),
        int(i64::from(limit)),
    ]);
    tx.count(tenant, Ok(statement(PURGE.to_owned(), params)))
        .await
}

/// Ends any statement of `tx` still running `limit` from now, for the rest of the transaction
/// (`SET LOCAL statement_timeout`), so a job cut off at its lease end frees its connection.
///
/// # Errors
/// As [`enqueue`].
pub async fn limit_statements(tx: &Tx, limit: std::time::Duration) -> Result<(), DbError> {
    let tenant = tx.tenant();
    // Zero would switch the timeout off.
    let ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX).max(1);
    let params = bound(vec![text(&ms.to_string())]);
    tx.rows(tenant, Ok(statement(STATEMENT_TIMEOUT.to_owned(), params)))
        .await?;
    Ok(())
}

/// Every kind of the tenant with a job `ready` or `running`.
///
/// # Errors
/// As [`enqueue`].
pub async fn busy_kinds(tx: &Tx) -> Result<Vec<String>, DbError> {
    let tenant = tx.tenant();
    let rows = tx
        .rows(
            tenant,
            Ok(statement(BUSY_KINDS.to_owned(), bound(vec![int(tenant.0)]))),
        )
        .await?;
    rows.iter()
        .map(|r| decode("kind", cell_text(r, 0)))
        .collect()
}
