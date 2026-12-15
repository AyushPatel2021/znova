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

pub use tables::{lease_indexes, tables};

/// The queue: one row per job.
pub const JOB_TABLE: &str = "zn_job";
/// When each schedule of the tenant fires next.
pub const SCHEDULE_TABLE: &str = "zn_job_schedule";
/// Job states: waiting for `run_at`, leased by a worker, finished, given up.
pub const STATES: [&str; 4] = ["ready", "running", "done", "dead"];
/// The cron of a schedule state written where the schedule is born (an install, an upgrade, a new
/// tenant): matching no cron, it makes the next tick compute the first firing (never one in the
/// past), and its `next_at` of now makes the tenant due for that tick.
pub const PENDING_CRON: &str = "";
/// The advisory-lock namespace of the tick (`znjb`): the seed of the 64-bit hash of the tenant id
/// that keys the tenant's tick lock.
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
/// The lease reads two index-ordered branches, never one `OR` that sorts the tenant's whole due set
/// (audit 3 T6): per kind the oldest ready jobs (`(tenant_id, kind, run_at, id) WHERE state =
/// 'ready'`), and the running jobs whose lease ran out (`(tenant_id, lease_until) WHERE state =
/// 'running'`), each at most `$2` rows; the oldest `$2` of them by `run_at` are leased. The candidates
/// are a `MATERIALIZED` CTE, evaluated exactly once: as `UPDATE ... WHERE id IN (SELECT ... LIMIT n FOR
/// UPDATE SKIP LOCKED)` the planner may run the subquery again for each row, and a rerun skips the
/// rows the statement itself just updated, so one lease could take more than `$2` jobs. Rows come
/// back in lease order (`run_at`, then `id`).
/// Public so the plan gate (`tests/queue_plans.rs`) explains exactly this text.
pub const LEASE: &str = "WITH c AS MATERIALIZED (SELECT d.\"id\", d.\"run_at\" FROM (\
     SELECT r.\"id\", r.\"run_at\" FROM unnest(ARRAY(SELECT jsonb_array_elements_text($4::jsonb))) \
     AS k(\"kind\") CROSS JOIN LATERAL (SELECT q.\"id\", q.\"run_at\" FROM \"zn_job\" AS q \
     WHERE q.\"tenant_id\" = $1::int8 AND q.\"state\" = 'ready' AND q.\"kind\" = k.\"kind\" \
     AND q.\"run_at\" <= now() ORDER BY q.\"run_at\", q.\"id\" LIMIT $2::int8 \
     FOR UPDATE SKIP LOCKED) AS r \
     UNION ALL SELECT e.\"id\", e.\"run_at\" FROM (SELECT x.\"id\", x.\"run_at\" \
     FROM \"zn_job\" AS x WHERE x.\"tenant_id\" = $1::int8 AND x.\"state\" = 'running' \
     AND x.\"lease_until\" < now() AND x.\"attempts\" < x.\"max_attempts\" \
     AND x.\"kind\" IN (SELECT jsonb_array_elements_text($4::jsonb)) \
     ORDER BY x.\"lease_until\" LIMIT $2::int8 FOR UPDATE SKIP LOCKED) AS e\
     ) AS d ORDER BY d.\"run_at\", d.\"id\" LIMIT $2::int8) \
     , u AS (UPDATE \"zn_job\" AS j SET \"state\" = 'running', \"attempts\" = j.\"attempts\" + 1, \
     \"lease_until\" = now() + make_interval(secs => $3::float8), \
     \"lease_token\" = gen_random_uuid()::text \
     FROM c WHERE j.\"tenant_id\" = $1::int8 AND j.\"id\" = c.\"id\" \
     RETURNING j.\"id\", j.\"kind\", j.\"payload\", j.\"run_as_user\", j.\"run_as_role\", \
     j.\"attempts\", j.\"max_attempts\", j.\"lease_token\") \
     SELECT u.\"id\", u.\"kind\", u.\"payload\", u.\"run_as_user\", u.\"run_as_role\", \
     u.\"attempts\", u.\"max_attempts\", u.\"lease_token\" FROM u JOIN c ON c.\"id\" = u.\"id\" \
     ORDER BY c.\"run_at\", c.\"id\"";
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
/// The tenant's lock keyed on 64 bits (`hashtextextended` of its id, seeded with [`TICK_LOCK`]): two
/// tenants share one practically never (a 64-bit hash collision; they would only take turns), never
/// because their ids agree in the low 32 bits as with the old `int4` key.
const TICK: &str = "SELECT pg_try_advisory_xact_lock(hashtextextended($2::int8::text, $1::int8)), \
     floor(extract(epoch FROM now()))::int8";
const SCHEDULES: &str = "SELECT \"name\", \"cron\", floor(extract(epoch FROM \"next_at\"))::int8, \
     \"missed\" FROM \"zn_job_schedule\" WHERE \"tenant_id\" = $1::int8";
/// Every state of `$2` (`[{name, cron, next_at, missed}]`, names distinct) in one statement.
const SET_SCHEDULES: &str = "INSERT INTO \"zn_job_schedule\" (\"tenant_id\", \"name\", \"cron\", \
     \"next_at\", \"missed\") SELECT $1::int8, x.\"name\", x.\"cron\", to_timestamp(x.\"next_at\"), \
     x.\"missed\" FROM jsonb_to_recordset($2::jsonb) AS x(\"name\" text, \"cron\" text, \
     \"next_at\" float8, \"missed\" bool) ON CONFLICT (\"tenant_id\", \"name\") DO UPDATE SET \"cron\" = EXCLUDED.\"cron\", \
     \"next_at\" = EXCLUDED.\"next_at\", \"missed\" = EXCLUDED.\"missed\"";
/// Of the kinds `$2`, those with a job waiting or running: a schedule of such a kind skips its firing.
/// Per kind one `LATERAL` probe with `LIMIT 1` on the ready index (`(tenant_id, kind, run_at, id)
/// WHERE state = 'ready'`) and on the few running rows; never a scan of the tenant's backlog. Not
/// `EXISTS ... OR EXISTS`: the planner may turn that into a hashed subplan that reads every ready row
/// of the tenant (13,336 buffers with 1,000,000 ready jobs of another kind, `tests/queue_plans.rs`),
/// while a `LATERAL ... LIMIT` stays a parameterized probe. The ready probe is ordered as its index:
/// with one kind in the table the planner takes `kind = k.kind` to match every row and would read
/// the table until the first match (a sequential scan of the whole backlog when the kind has none).
/// Public so the plan gate (`tests/queue_plans.rs`) explains exactly this text.
pub const BUSY_KINDS: &str = "SELECT k.\"kind\" FROM \
     unnest(ARRAY(SELECT jsonb_array_elements_text($2::jsonb))) AS k(\"kind\") \
     CROSS JOIN LATERAL (SELECT 1 FROM ((SELECT 1 FROM \"zn_job\" AS q \
     WHERE q.\"tenant_id\" = $1::int8 AND q.\"state\" = 'ready' AND q.\"kind\" = k.\"kind\" \
     ORDER BY q.\"kind\", q.\"run_at\", q.\"id\" LIMIT 1) \
     UNION ALL (SELECT 1 FROM \"zn_job\" AS x WHERE x.\"tenant_id\" = $1::int8 \
     AND x.\"state\" = 'running' AND x.\"kind\" = k.\"kind\" LIMIT 1)) AS b LIMIT 1) AS busy";
/// The tenant's schedule states for exactly the schedules `$2` (`[{name, cron}]`): a missing one, or
/// one whose cron changed, becomes pending ([`PENDING_CRON`], due now); one already at its cron, or
/// already pending, is left alone (an overdue firing still fires once); one no longer listed is
/// deleted, so no stale state keeps a tenant due.
const SCHEDULE_STATE: &str = "WITH s AS (SELECT x.\"name\", x.\"cron\" \
     FROM jsonb_to_recordset($2::jsonb) AS x(\"name\" text, \"cron\" text)), \
     gone AS (DELETE FROM \"zn_job_schedule\" AS g WHERE g.\"tenant_id\" = $1::int8 \
     AND g.\"name\" NOT IN (SELECT s.\"name\" FROM s)) \
     INSERT INTO \"zn_job_schedule\" (\"tenant_id\", \"name\", \"cron\", \"next_at\") \
     SELECT $1::int8, s.\"name\", '', now() FROM s WHERE NOT EXISTS (SELECT 1 \
     FROM \"zn_job_schedule\" AS j WHERE j.\"tenant_id\" = $1::int8 AND j.\"name\" = s.\"name\" \
     AND (j.\"cron\" = s.\"cron\" OR j.\"cron\" = '')) \
     ON CONFLICT (\"tenant_id\", \"name\") DO UPDATE SET \"cron\" = EXCLUDED.\"cron\", \
     \"next_at\" = EXCLUDED.\"next_at\"";
/// Makes due now every schedule of the tenant that missed a firing while it was not admitted, so the
/// next tick runs it once (one run for every missed firing) and clears the mark.
const WAKE_MISSED: &str = "UPDATE \"zn_job_schedule\" SET \"next_at\" = now() \
     WHERE \"tenant_id\" = $1::int8 AND \"missed\" AND \"next_at\" > now()";
/// Moves every due schedule of the tenant `$2` seconds ahead: after a tick that failed, so no row
/// stays overdue (an overdue row takes a place in the cross-tenant listing's window of the oldest
/// due rows, docs/decisions.md 7.1). Rows another transaction holds are skipped, never waited for
/// (the tick may have failed on exactly that lock); the candidates are read once (a materialized
/// CTE, as the lease).
const DEFER_DUE: &str = "WITH d AS MATERIALIZED (SELECT \"name\" FROM \"zn_job_schedule\" \
     WHERE \"tenant_id\" = $1::int8 AND \"next_at\" <= now() FOR UPDATE SKIP LOCKED) \
     UPDATE \"zn_job_schedule\" AS s SET \"next_at\" = now() + make_interval(secs => $2::float8) \
     FROM d WHERE s.\"tenant_id\" = $1::int8 AND s.\"name\" = d.\"name\"";
/// The same for the due schedules not among `$3` (names): schedules this worker does not run (a
/// newer release's during a rolling deploy). Rows another transaction holds are skipped.
const DEFER_UNKNOWN: &str = "WITH d AS MATERIALIZED (SELECT \"name\" FROM \"zn_job_schedule\" \
     WHERE \"tenant_id\" = $1::int8 AND \"next_at\" <= now() \
     AND \"name\" NOT IN (SELECT jsonb_array_elements_text($3::jsonb)) FOR UPDATE SKIP LOCKED) \
     UPDATE \"zn_job_schedule\" AS s SET \"next_at\" = now() + make_interval(secs => $2::float8) \
     FROM d WHERE s.\"tenant_id\" = $1::int8 AND s.\"name\" = d.\"name\"";
const PURGE: &str = "DELETE FROM \"zn_job\" WHERE \"tenant_id\" = $1::int8 AND \"id\" IN \
     (SELECT \"id\" FROM \"zn_job\" WHERE \"tenant_id\" = $1::int8 AND ((\"state\" = 'done' \
     AND \"finished_at\" < now() - make_interval(secs => $2::float8)) OR (\"state\" = 'dead' \
     AND \"finished_at\" < now() - make_interval(secs => $3::float8))) LIMIT $4::int8)";
/// Every job of `$2` (`[{kind, payload, run_as_user, run_as_role, max_attempts, delay, key}]`) in one
/// statement, as [`ENQUEUE`] row by row: a key the tenant already holds (or one listed twice) adds
/// nothing. A JSON `null` payload stays one (the record reads it as SQL NULL).
const ENQUEUE_ALL: &str = "INSERT INTO \"zn_job\" (\"tenant_id\", \"kind\", \"payload\", \
     \"run_as_user\", \"run_as_role\", \"max_attempts\", \"run_at\", \"idempotency_key\") \
     SELECT $1::int8, x.\"kind\", coalesce(x.\"payload\", 'null'::jsonb), x.\"run_as_user\", \
     x.\"run_as_role\", x.\"max_attempts\", now() + make_interval(secs => x.\"delay\"), x.\"key\" \
     FROM jsonb_to_recordset($2::jsonb) AS x(\"kind\" text, \"payload\" jsonb, \"run_as_user\" int8, \
     \"run_as_role\" text, \"max_attempts\" int8, \"delay\" float8, \"key\" text) \
     ON CONFLICT (\"tenant_id\", \"idempotency_key\") DO NOTHING RETURNING \"id\"";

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

/// A schedule's state: its name, the cron `next_at` was computed from, `next_at` in epoch seconds, and
/// whether a firing was missed while the tenant was not admitted (it runs once on admission).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleState {
    pub name: String,
    pub cron: String,
    pub next_at: i64,
    pub missed: bool,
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
    let params = bound(vec![int(i64::from(TICK_LOCK)), int(tenant.0)]);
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
                missed: matches!(r.get(3), Some(Some(Value::Bool(true)))),
            })
        })
        .collect()
}

/// Writes, in one statement, each state of `states`: when its schedule fires next (`next_at`, epoch
/// seconds), the cron that says so, and whether a firing was missed while the tenant was not
/// admitted. A name listed twice is written once, as its last entry; no statement for no states.
///
/// # Errors
/// As [`enqueue`].
pub async fn set_schedules(tx: &Tx, states: &[ScheduleState]) -> Result<(), DbError> {
    if states.is_empty() {
        return Ok(());
    }
    // An upsert may not touch a row twice: the last entry of a name wins, as row by row.
    let mut at: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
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
    let tenant = tx.tenant();
    let params = bound(vec![int(tenant.0), Value::Json(Json::Array(list))]);
    tx.count(tenant, Ok(statement(SET_SCHEDULES.to_owned(), params)))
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

/// Of `kinds`, those with a job of the tenant `ready` or `running`; no statement for no kinds.
///
/// # Errors
/// As [`enqueue`].
pub async fn busy_kinds(tx: &Tx, kinds: &[String]) -> Result<Vec<String>, DbError> {
    if kinds.is_empty() {
        return Ok(Vec::new());
    }
    let tenant = tx.tenant();
    let params = bound(vec![int(tenant.0), Value::Json(Json::from(kinds.to_vec()))]);
    let rows = tx
        .rows(tenant, Ok(statement(BUSY_KINDS.to_owned(), params)))
        .await?;
    rows.iter()
        .map(|r| decode("kind", cell_text(r, 0)))
        .collect()
}

/// Writes the tenant's schedule states for exactly `schedules` (`(name, cron)` pairs), where a
/// schedule is born: a new or changed one becomes pending (the next tick computes its first firing,
/// and the cross-tenant due listing finds the tenant), an unchanged one keeps its next firing, and the
/// states of schedules no longer listed are deleted. One statement; how many states became pending.
///
/// # Errors
/// As [`enqueue`].
pub async fn schedule_state(tx: &Tx, schedules: &[(String, String)]) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    let list: Vec<Json> = schedules
        .iter()
        .map(|(name, cron)| serde_json::json!({ "name": name, "cron": cron }))
        .collect();
    let params = bound(vec![int(tenant.0), Value::Json(Json::Array(list))]);
    tx.count(tenant, Ok(statement(SCHEDULE_STATE.to_owned(), params)))
        .await
}

/// Where a tenant is admitted again (a hold released): its schedules that missed a firing meanwhile
/// become due now, so the cross-tenant listing finds the tenant and the next tick runs each of them
/// once. How many.
///
/// # Errors
/// As [`enqueue`].
pub async fn wake_missed(tx: &Tx) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    tx.count(
        tenant,
        Ok(statement(
            WAKE_MISSED.to_owned(),
            bound(vec![int(tenant.0)]),
        )),
    )
    .await
}

/// Moves every due schedule state of the tenant `secs` ahead (after a failed tick); how many.
///
/// # Errors
/// As [`enqueue`].
pub async fn defer_due(tx: &Tx, secs: u32) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    let params = bound(vec![int(tenant.0), int(i64::from(secs))]);
    tx.count(tenant, Ok(statement(DEFER_DUE.to_owned(), params)))
        .await
}

/// Moves the tenant's due schedule states whose name is not in `known` `secs` ahead; how many.
///
/// # Errors
/// As [`enqueue`].
pub async fn defer_unknown(tx: &Tx, known: &[String], secs: u32) -> Result<u64, DbError> {
    let tenant = tx.tenant();
    let params = bound(vec![
        int(tenant.0),
        int(i64::from(secs)),
        Value::Json(Json::from(known.to_vec())),
    ]);
    tx.count(tenant, Ok(statement(DEFER_UNKNOWN.to_owned(), params)))
        .await
}

/// Adds every job of `jobs` to the queue in one statement; the ids of those added, ascending (a job
/// whose idempotency key is already taken, or listed earlier, adds nothing). No statement for no jobs.
/// The caller bounds the list (the tick: one job per schedule).
///
/// # Errors
/// As [`enqueue`].
pub async fn enqueue_all(tx: &Tx, jobs: &[Enqueue]) -> Result<Vec<i64>, DbError> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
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
    let tenant = tx.tenant();
    let params = bound(vec![int(tenant.0), Value::Json(Json::Array(list))]);
    let rows = tx
        .rows(tenant, Ok(statement(ENQUEUE_ALL.to_owned(), params)))
        .await?;
    let mut ids = rows
        .iter()
        .map(|r| decode("job id", cell_int(r, 0)))
        .collect::<Result<Vec<_>, _>>()?;
    ids.sort_unstable();
    Ok(ids)
}

/// An effect job that waits without spending an attempt (`Finish::Later`): `ready` again `$4` seconds
/// after the transaction's now, its lease's attempt given back (the lease counted it), guarded like
/// [`complete`]. `last_error` is kept: a wait is not a failure.
const LATER: &str = "UPDATE \"zn_job\" SET \"state\" = 'ready', \
     \"run_at\" = now() + make_interval(secs => $4::float8), \
     \"attempts\" = greatest(\"attempts\" - 1, 0), \"lease_until\" = NULL, \"lease_token\" = NULL ";

/// Puts the job back, due `delay` after the transaction's now, without counting the attempt its lease
/// took (an effect job waiting for a rate limit, an open breaker or deferred units); `false` as for
/// [`complete`]. The caller bounds `delay`.
///
/// # Errors
/// As [`enqueue`].
pub async fn later(
    tx: &Tx,
    id: i64,
    token: &str,
    delay: std::time::Duration,
) -> Result<bool, DbError> {
    let params = bound(vec![
        int(tx.tenant().0),
        int(id),
        text(token),
        Value::Float(delay.as_secs_f64()),
    ]);
    release(tx, LATER, params).await
}

/// The texts of the statements the install executor's data half sends through this module
/// ([`schedule_state`], [`wake_missed`]): part of the key of its tenants already up to date
/// (`docs/decisions.md` section 5 "Tenants already up to date"), so a change to either moves every
/// tenant once more after an upgrade.
#[must_use]
pub fn install_statements() -> [&'static str; 2] {
    [SCHEDULE_STATE, WAKE_MISSED]
}
