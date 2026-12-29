//! `GET /api/v1/jobs/{id}` (docs/decisions.md 2.2 "The delete job, part 1" and 3 "The jobs
//! route", #833 step 5b): a delete job as its starter sees it, in one statement outside a
//! transaction (`zn_sql::Db::cascade_status`, the tenant set in the statement), class `read`.
//!
//! - Only the user who started the job reads it. A missing id, another user's job, another
//!   tenant's id, a malformed id and a caller with no user (a role run, a tool's operator) all
//!   answer the same `404 ZN-H518` with the same body and no `Location`; the first three send the
//!   same one statement, the last two none (they reveal no job either way).
//! - The answer: `{"kind": "delete", "state", "done", "code"?, "waiting"?}`. `done` counts the
//!   rows deleted so far. `waiting` is set while the job waits behind another delete job of the
//!   tenant: `{"job", "state", "code"?}` when the caller started that one too, else only a
//!   `detail` naming no job; a mark the job's next move retries (the job ahead no longer holds it
//!   back) reads `{"retrying": true}`.
//! - No record value is ever in the answer: ids, states and codes only.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use serde_json::{Map, Value as Json, json};
use zn_sql::cascade::{Ahead, JobStatus};

use crate::caller::Caller;
use crate::error::{ApiError, json as respond};
use crate::state::AppState;

/// `404`: no such job, for every caller that may not read it.
pub const NO_JOB: &str = "ZN-H518";

/// The answer's kind for a delete job (restores and many-id actions add theirs later).
pub const KIND: &str = "delete";

/// What a caller reads about a job another user started ahead of theirs.
pub const BEHIND_ANOTHER: &str = "behind another delete job of this tenant";

/// The jobs route, under `/api/v1`.
pub fn routes() -> Router<AppState> {
    Router::new().route("/jobs/{id}", get(read))
}

/// `GET /jobs/{id}`.
///
/// # Errors
/// `404 ZN-H518` (above); a database failure as [`ApiError::db`].
pub async fn read(
    State(state): State<AppState>,
    caller: Caller,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (Some(job), Some(user)) = (job_id(&id), caller.user) else {
        return Err(no_job());
    };
    let status = state
        .db()
        .cascade_status(caller.tenant(), job, user)
        .await
        .map_err(|e| ApiError::db(&e))?;
    match status {
        Some(status) => Ok(respond(StatusCode::OK, &answer(&status))),
        None => Err(no_job()),
    }
}

/// A job id of the path: a positive integer, else `None`.
fn job_id(id: &str) -> Option<i64> {
    id.parse::<i64>().ok().filter(|n| *n > 0)
}

/// `404 ZN-H518`.
fn no_job() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, NO_JOB, "no such job")
}

/// The answer for `status`.
fn answer(status: &JobStatus) -> Json {
    let mut m = Map::new();
    m.insert("kind".to_owned(), Json::from(KIND));
    m.insert("state".to_owned(), Json::from(status.state.as_str()));
    m.insert("done".to_owned(), Json::from(status.deleted));
    if let Some(code) = &status.code {
        m.insert("code".to_owned(), Json::from(code.as_str()));
    }
    if let Some(ahead) = &status.ahead {
        m.insert("waiting".to_owned(), waiting(ahead));
    }
    Json::Object(m)
}

/// What the caller reads about the job theirs waits behind.
fn waiting(ahead: &Ahead) -> Json {
    if !ahead.live {
        return json!({ "retrying": true });
    }
    match (ahead.mine, ahead.id, ahead.state) {
        (true, Some(id), Some(state)) => {
            let mut m = Map::new();
            m.insert("job".to_owned(), Json::from(id));
            m.insert("state".to_owned(), Json::from(state.as_str()));
            if let Some(code) = &ahead.code {
                m.insert("code".to_owned(), Json::from(code.as_str()));
            }
            Json::Object(m)
        }
        _ => json!({ "detail": BEHIND_ANOTHER }),
    }
}

#[cfg(test)]
mod tests;
