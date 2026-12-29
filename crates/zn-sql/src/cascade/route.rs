//! The jobs route's read (docs/decisions.md 2.2 "The delete job's statements"): one statement,
//! the job only when the caller started it (anything else reads as no job), with the job it waits
//! behind, whether the caller started that one too, and whether that one still holds it back (the
//! phase move's own fragments, `job::in_phase` and `job::fencing_before`: in the phase with its
//! queue job live or past its point of no return, or older and waiting in `fencing` with its queue
//! job live). A holder whose queue job is dead or gone reads as not holding: the waiter's next move
//! refuses it (#936), so the route answers that it retries. Another user's job ahead is named
//! by nothing: its id, state and code are left out in the statement itself (#833 step 5b).

use super::cursor::Cursor;
use super::job::{JobState, fencing_before, in_phase, int, shape, statement};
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
pub(super) fn status_sql() -> String {
    format!(
        "SELECT j.state, j.deleted, j.code, j.cursor, a.id IS NOT NULL, \
         CASE WHEN a.starter = $3::int8 THEN a.id END, \
         CASE WHEN a.starter = $3::int8 THEN a.state END, \
         CASE WHEN a.starter = $3::int8 THEN a.code END, \
         coalesce(a.starter = $3::int8, false), \
         coalesce({holds} OR {older}, false) \
         FROM zn_cascade AS j \
         LEFT JOIN zn_cascade AS a ON a.tenant_id = j.tenant_id AND a.id = j.ahead \
         LEFT JOIN zn_job AS q ON q.tenant_id = a.tenant_id AND q.id = a.queue_job \
         WHERE j.tenant_id = $1::int8 AND j.id = $2::int8 AND j.starter = $3::int8",
        holds = in_phase("a", "q", "true"),
        older = fencing_before("a", "q", "j"),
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
