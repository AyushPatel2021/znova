//! A delete job's start (docs/decisions.md 2.2 "The delete job, part 1", #833 step 5b), inside the
//! caller's transaction: the edge guard (`Tx::edge_guard`, never a wait), then the gated insert
//! (`Tx::cascade_start`: the job `walking`, its roots at round 0 and its queue job, behind the
//! release's expected foreign keys and the tenant's live job cap). Two statements pipelined in
//! one round trip, inside the caller's transaction: +2 statements, +1 round trip.
//!
//! - The install changing the foreign keys (the guard's verdict) or Postgres holding other keys
//!   than this release expects (the gate) answers `503 ZN-H445` with `Retry-After: 1`: nothing is
//!   written, and after the guard's verdict the transaction is failed, so the caller rolls back.
//! - The tenant holding `ZN_CASCADE_LIVE_JOBS` live jobs answers `503 ZN-H528` with
//!   `Retry-After: 1`: nothing is written.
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

/// Starts a delete job of `root` over `ids` in `tx`, `starter` the user who asked: the job's id.
///
/// # Errors
/// `503 ZN-H445` or `503 ZN-H528` with `Retry-After: 1` (above); `500` when `root` is no model of
/// the registry or the planner's schema was never read; a database failure as [`ApiError::db`]
/// (`ZN-S334` past the lock cap, before anything is sent).
pub async fn start(
    state: &AppState,
    tx: &Tx,
    root: ModelRef,
    ids: &[i64],
    starter: Option<i64>,
) -> Result<i64, ApiError> {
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
    match inserted.map_err(|e| ApiError::db(&e))? {
        Started::Job(id) => Ok(id),
        Started::Gate => Err(changing()),
        Started::Full => Err(full()),
    }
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
