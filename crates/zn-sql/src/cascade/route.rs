//! The jobs route's read (docs/decisions.md 2.2 "The delete job's statements"): one statement,
//! the job only when the caller started it (anything else reads as no job), with the job it waits
//! behind, whether the caller started that one too, and whether that one still holds it back (in
//! the phase, or older and waiting in `fencing` with its queue job live).

use super::cursor::Cursor;
use super::job::{JobState, int, quoted, shape, statement};
use super::{LIVE_QUEUE, PHASE};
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
    pub id: i64,
    pub state: JobState,
    pub code: Option<String>,
    /// Whether the caller started it too (only then may its id be shown).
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
        let sql = format!(
            "SELECT j.state, j.deleted, j.code, j.cursor, a.id, a.state, a.code, \
             coalesce(a.starter = $3::int8, false), \
             coalesce(a.state IN ({}) OR (a.state = 'fencing' \
             AND (a.created_at, a.id) < (j.created_at, j.id) AND q.state IN ({})), false) \
             FROM zn_cascade AS j \
             LEFT JOIN zn_cascade AS a ON a.tenant_id = j.tenant_id AND a.id = j.ahead \
             LEFT JOIN zn_job AS q ON q.tenant_id = a.tenant_id AND q.id = a.queue_job \
             WHERE j.tenant_id = $1::int8 AND j.id = $2::int8 AND j.starter = $3::int8",
            quoted(&PHASE),
            quoted(&LIVE_QUEUE)
        );
        let st = statement(&sql, vec![int(self.tenant().0), int(job), int(user)]);
        let rows = self.rows(self.tenant(), Ok(st)).await?;
        rows.first().map(status).transpose()
    }
}

fn status(row: &Row) -> Result<JobStatus, DbError> {
    let bad = || shape("the jobs route's read");
    if row.len() != 9 {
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
    let ahead = match row.get(4) {
        Some(Some(Value::Int(id))) => Some(Ahead {
            id: *id,
            state: JobState::parse(&text(5)?.ok_or_else(bad)?)?,
            code: text(6)?,
            mine: flag(7)?,
            live: flag(8)?,
        }),
        Some(None) => None,
        _ => return Err(bad()),
    };
    Ok(JobStatus {
        state,
        deleted,
        code: text(2)?,
        cursor,
        ahead,
    })
}
