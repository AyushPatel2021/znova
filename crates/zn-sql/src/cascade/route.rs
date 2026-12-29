//! The jobs route's read (docs/decisions.md 2.2 "The delete job's statements"): one statement,
//! the job only when the caller started it (anything else reads as no job), with the job it waits
//! behind, whether the caller started that one too, and whether that one still holds it back (as
//! the phase move counts it: in the phase with its queue job live or past its point of no return,
//! or older and waiting in `fencing` with its queue job live). Another user's job ahead is named
//! by nothing: its id, state and code are left out in the statement itself (#833 step 5b).

use super::cursor::Cursor;
use super::job::{JobState, int, quoted, shape, statement};
use super::{BEFORE_NO_RETURN, LIVE_QUEUE, PHASE};
use crate::db::{Row, Tx};
use crate::error::DbError;
use crate::query::Value;

/// A delete job as its starter sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct JobStatus {
    pub state: JobState,
    /// Rows deleted so far.
    pub deleted: i64,
    /// The code of a refusal.
    pub code: Option<String>,
    /// Where it is (a refused job's detail, step 6).
    pub cursor: Option<Cursor>,
    /// The job it waits behind, when one is set.
    pub ahead: Option<Ahead>,
}

/// The job another one waits behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ahead {
    /// Its id, state and code: `None` unless the caller started it too (the statement leaves them
    /// out, so another user's job never reaches the server's memory).
    pub id: Option<i64>,
    pub state: Option<JobState>,
    pub code: Option<String>,
    /// Whether the caller started it too.
    pub mine: bool,
    /// Whether it still holds the job back; `false` is a stale mark the next move retries.
    pub live: bool,
}

impl Tx {
    /// Job `job` of the transaction's tenant when `user` started it, else `None`: one statement.
    ///
    /// # Errors
    /// `ZN-S321`; `ZN-S322` for a row of another shape, an unknown state or a malformed cursor.
    pub async fn cascade_status(&self, job: i64, user: i64) -> Result<Option<JobStatus>, DbError> {
        let st = statement(
            &status_sql(),
            vec![int(self.tenant().0), int(job), int(user)],
        );
        let rows = self.rows(self.tenant(), Ok(st)).await?;
        rows.first().map(status).transpose()
    }
}

/// The read of [`Tx::cascade_status`]: `$1` the tenant, `$2` the job, `$3` the caller.
fn status_sql() -> String {
    let past: Vec<&str> = PHASE
        .iter()
        .copied()
        .filter(|s| !BEFORE_NO_RETURN.contains(s))
        .collect();
    format!(
        "SELECT j.state, j.deleted, j.code, j.cursor, a.id IS NOT NULL, \
         CASE WHEN a.starter = $3::int8 THEN a.id END, \
         CASE WHEN a.starter = $3::int8 THEN a.state END, \
         CASE WHEN a.starter = $3::int8 THEN a.code END, \
         coalesce(a.starter = $3::int8, false), \
         coalesce(a.state IN ({past}) OR (a.state IN ({phase}) AND q.state IN ({live})) \
         OR (a.state = 'fencing' \
         AND (a.created_at, a.id) < (j.created_at, j.id) AND q.state IN ({live})), false) \
         FROM zn_cascade AS j \
         LEFT JOIN zn_cascade AS a ON a.tenant_id = j.tenant_id AND a.id = j.ahead \
         LEFT JOIN zn_job AS q ON q.tenant_id = a.tenant_id AND q.id = a.queue_job \
         WHERE j.tenant_id = $1::int8 AND j.id = $2::int8 AND j.starter = $3::int8",
        past = quoted(&past),
        phase = quoted(&PHASE),
        live = quoted(&LIVE_QUEUE)
    )
}

fn status(row: &Row) -> Result<JobStatus, DbError> {
    let bad = || shape("the jobs route's read");
    if row.len() != 10 {
        return Err(bad());
    }
    let text = |at: usize| match row.get(at) {
        Some(Some(Value::Text(s))) => Ok(Some(s.clone())),
        Some(None) => Ok(None),
        _ => Err(bad()),
    };
    let flag = |at: usize| match row.get(at) {
        Some(Some(Value::Bool(b))) => Ok(*b),
        _ => Err(bad()),
    };
    let state = JobState::parse(&text(0)?.ok_or_else(bad)?)?;
    let deleted = match row.get(1) {
        Some(Some(Value::Int(n))) => *n,
        _ => return Err(bad()),
    };
    let cursor = match row.get(3) {
        Some(Some(Value::Json(j))) => {
            Some(Cursor::decode(j).map_err(|e| DbError::Decode(e.to_string()))?)
        }
        Some(None) => None,
        _ => return Err(bad()),
    };
    let id = match row.get(5) {
        Some(Some(Value::Int(id))) => Some(*id),
        Some(None) => None,
        _ => return Err(bad()),
    };
    let ahead = if flag(4)? {
        Some(Ahead {
            id,
            state: text(6)?.as_deref().map(JobState::parse).transpose()?,
            code: text(7)?,
            mine: flag(8)?,
            live: flag(9)?,
        })
    } else {
        None
    };
    Ok(JobStatus {
        state,
        deleted,
        code: text(2)?,
        cursor,
        ahead,
    })
}

// ── The jobs route's read outside a transaction (#833 step 5b) ──

/// The tenant set for the statement (`zt.t`), named first so the read runs after it.
const TENANT: &str = "(SELECT set_config('zn.tenant_id', ($1::int8)::text, true) AS t) AS zt";

impl crate::db::Db {
    /// [`Tx::cascade_status`] as one statement outside a transaction, the tenant set in the
    /// statement itself (the jobs route's read: no `BEGIN`, no writer, one round trip), on the
    /// range lane under the tenant's share.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`; `ZN-S322` as [`Tx::cascade_status`]; `ZN-S327` when no scanner comes
    /// within the wait.
    pub async fn cascade_status(
        &self,
        tenant: crate::query::TenantId,
        job: i64,
        user: i64,
    ) -> Result<Option<JobStatus>, DbError> {
        // `OFFSET 0` fences the read: it runs after the tenant is set, never pulled up beside it.
        let sql = format!(
            "SELECT s.* FROM {TENANT} CROSS JOIN LATERAL ({} OFFSET 0) AS s",
            status_sql()
        );
        let st = statement(&sql, vec![int(tenant.0), int(job), int(user)]);
        let rows = self.range_rows(&st, tenant).await?;
        rows.first().map(status).transpose()
    }
}
