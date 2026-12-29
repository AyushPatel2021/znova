//! A delete job's start (docs/decisions.md 2.2 "The delete job, part 1", #833 step 5b), inside the
//! caller's transaction: the edge guard (`Tx::edge_guard`, never a wait), then the gated insert
//! (`Tx::cascade_start`: the job `walking`, its roots at round 0 and its queue job, behind the
//! release's expected foreign keys and the tenant's live job cap). Two statements pipelined in
//! one round trip, inside the caller's transaction: +2 statements, +1 round trip.
//!
//! - The install changing the foreign keys (the guard's verdict) answers `Err(503 ZN-H445)` with
//!   `Retry-After: 1`: the transaction is failed, so the caller rolls back.
//! - Postgres holding other keys than this release expects (the gate) answers
//!   [`Answer::Refused`] with `503 ZN-H445`, and the tenant holding `ZN_CASCADE_LIVE_JOBS` live jobs
//!   with `503 ZN-H528`, both with `Retry-After: 1`: no job is written, but the start's statement
//!   may have refused the tenant's dead jobs (`zn_sql::cascade::Started`), so the caller COMMITS
//!   and then answers the error. Rolled back, those refusals would be lost, and a cap filled with
//!   dead jobs would answer full for good.
//! - More distinct roots than the lock cap is `ZN-S334` before anything is sent: a caller cuts its
//!   runs at the cap.
//!
//! The job runs as the framework (D5): the start is where every access decision is taken, by the
//! caller, before this is called.

use std::time::Duration;

use axum::http::StatusCode;
use zn_engine::registry::ModelRef;
use zn_sql::cascade::{Start, Started};
use zn_sql::{DbError, Tx};

use super::edges::relied;
use crate::error::ApiError;
use crate::state::AppState;

/// `503` with `Retry-After: 1`: the foreign keys a delete job relies on are changing, or differ
/// from this release's.
pub const EDGES_CHANGING: &str = "ZN-H445";

/// `503` with `Retry-After: 1`: the tenant holds `ZN_CASCADE_LIVE_JOBS` live delete jobs.
pub const LIVE_JOBS_FULL: &str = "ZN-H528";

/// The wait both refusals ask for.
pub const RETRY: Duration = Duration::from_secs(1);

/// The guard's operation number in its verdict (a start is one operation).
const OP: u32 = 0;

/// What a start answers when its transaction is to be committed ([`start`]).
#[derive(Debug)]
#[must_use = "commit the transaction, then answer"]
pub enum Answer {
    /// The job's id.
    Started(i64),
    /// `503 ZN-H445` (the gate) or `503 ZN-H528` (the live job cap) with `Retry-After: 1`: no job
    /// was written. Commit the transaction first (the dead jobs the statement refused), then
    /// answer this error.
    Refused(ApiError),
}

/// Starts a delete job of `root` over `ids` in `tx`, `starter` the user who asked. On `Ok` the
/// caller commits `tx`, whichever [`Answer`] it holds; on `Err` it rolls back.
///
/// # Errors
/// `503 ZN-H445` with `Retry-After: 1` on the guard's verdict (above); `500` when `root` is no
/// model of the registry or the planner's schema was never read; a database failure as
/// [`ApiError::db`] (`ZN-S334` past the lock cap, before anything is sent).
pub async fn start(
    state: &AppState,
    tx: &Tx,
    root: ModelRef,
    ids: &[i64],
    starter: Option<i64>,
) -> Result<Answer, ApiError> {
    let Some(relied) = relied(state.registry(), state.plan(), root) else {
        return Err(ApiError::internal("a delete job's root is no model"));
    };
    let Some(schema) = state.cascade_schema() else {
        return Err(ApiError::internal("the planner's schema was never read"));
    };
    let insert = Start {
        model: &relied.root,
        roots: ids,
        starter,
        edges: &relied.digest,
        reach: relied.reach(schema),
        max_attempts: zn_jobs::MAX_ATTEMPTS,
        live: state.cascade_live_jobs(),
    };
    // Pipelined in one round trip, the guard first: after its verdict the insert only fails with
    // the transaction, so the guard's answer is the one given.
    let (guarded, inserted) = tokio::join!(tx.edge_guard(OP), tx.cascade_start(&insert));
    match guarded {
        Ok(()) => {}
        Err(DbError::Verdict { .. }) => return Err(changing()),
        Err(e) => return Err(ApiError::db(&e)),
    }
    Ok(match inserted.map_err(|e| ApiError::db(&e))? {
        Started::Job(id) => Answer::Started(id),
        Started::Gate => Answer::Refused(changing()),
        Started::Full => Answer::Refused(full()),
    })
}

/// `503 ZN-H445`.
fn changing() -> ApiError {
    let mut e = ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        EDGES_CHANGING,
        "the tables this delete reaches are changing; nothing was deleted",
    )
    .fix("retry in a second: an upgrade or a rollout ends soon");
    e.retry_after = Some(RETRY);
    e
}

/// `503 ZN-H528`.
fn full() -> ApiError {
    let mut e = ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        LIVE_JOBS_FULL,
        "too many large deletes are running for this tenant; nothing was deleted",
    )
    .fix("retry once one of them ends");
    e.retry_after = Some(RETRY);
    e
}
