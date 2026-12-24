//! One page of a module schedule (docs/decisions.md 2.3, "batch reads in schedules"), run in the job's
//! transaction as the schedule's role caller.
//!
//! - With a model: the ids the caller may read that match the schedule's `filter` (compiled under the
//!   caller's read scope, so filtering needs read permission), after `after`, a page of up to
//!   [`PAGE`] by ascending id; `id` plus `reads` loaded through the caller's read scope. An empty page
//!   runs nothing.
//! - Without a model: the function runs once with an empty batch.
//! - The function runs in the declaring module's bundle with the caller's params; its write set goes
//!   through the write path with the op rules of an action of that module, then the logic it sets
//!   off, then every written record is checked against the caller's scope. The caller commits.
//! - The first update or delete of each page record lands only on a row that still matches the
//!   page's condition (a record changed since the page read it is refused, `ZN-H406` or `ZN-H415`,
//!   and the job retried); that write locks the row, so later writes of it need no check. Records the
//!   page did not read go through the caller's scope only.
//! - A schedule whose model is not installed fails `ZN-H405`, which no retry mends.
//! - The models its write set wrote go back with the page ([`Ran::written`]): once the job commits,
//!   a write to the principal or the role model drops the tenant's cached principals, as a request's
//!   write does, so a user a schedule deactivated is refused at the next request.

use axum::http::StatusCode;
use serde_json::Value as Json;
use zn_engine::compile::{Access, Compiler, Scope};
use zn_engine::registry::{Model, Operation, Schedule};
use zn_logic::LogicFault;
use zn_logic::load::{Loader, Tree};
use zn_runtime::{Batch, Call, Expect, LogicCode, LogicError, Output};
use zn_sql::Tx;
use zn_sql::query::{CmpOp, Cond, Dir, OrderBy, Select, Value};

use super::apply::{Writer, fault, int};
use super::ops::{self, Origin};
use super::{Sees, root, sys};
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::state::AppState;

/// Most records one page of a schedule reads.
pub const PAGE: u32 = 1000;

/// What one page did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ran {
    /// The records the page read.
    pub read: usize,
    /// The last id read when the page was full: the next page starts after it.
    pub next_after: Option<i64>,
    /// The function's messages.
    pub messages: Vec<String>,
    /// The models the page's write set created, updated or deleted records of, each once: the job
    /// tells the principal cache after its commit ([`AppState::principals_changed`]).
    pub written: Vec<String>,
}

/// The ids of the page (readable by `caller`, matching the schedule's filter, after `after`) and the
/// condition they matched, which their updates must still match.
async fn page(
    state: &AppState,
    tx: &Tx,
    caller: &Caller,
    schedule: &Schedule,
    model: &Model,
    after: Option<i64>,
) -> Result<(Vec<i64>, Cond), ApiError> {
    let mut compiler = Compiler::new(state.registry(), &caller.ctx);
    let scope = match compiler.scope(
        model.handle(),
        &caller.roles,
        Operation::Read,
        schedule.filter.as_ref(),
    ) {
        Ok(Access::Allow(scope)) => scope,
        Ok(Access::Deny) => return Err(ApiError::no_model(&model.id)),
        Err(errors) => return Err(ApiError::compile(&errors, "/filter")),
    };
    let mut filter = vec![scope.rows.clone()];
    if let Some(after) = after {
        filter.push(Cond::Cmp {
            col: sys("id")?,
            op: CmpOp::Gt,
            value: Value::Int(after),
        });
    }
    let rows = tx
        .select(&Select {
            tenant: caller.tenant(),
            from: root(model)?,
            columns: vec![sys("id")?],
            filter: Cond::And(filter),
            order: vec![OrderBy {
                col: sys("id")?,
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(PAGE),
            offset: None,
        })
        .await?;
    Ok((
        rows.iter().filter_map(|r| int(r.first())).collect(),
        scope.rows,
    ))
}

/// Runs the page of `schedule` after `after` in `tx` as `caller`; the caller commits or rolls back.
///
/// # Errors
/// `ZN-H405` when the caller may not read the model or it is not installed, the filter's compile errors, the logic's own
/// error, `logic.contract` for an op breaking the rules, `ZN-H403` for a record written out of the
/// caller's scope, and write or database errors.
pub async fn run(
    state: &AppState,
    tx: &Tx,
    caller: &Caller,
    schedule: &Schedule,
    after: Option<i64>,
) -> Result<Ran, ApiError> {
    let registry = state.registry();
    let mut w = Writer::new(state, tx, caller);
    let (batch, ids) = match schedule.model.and_then(|m| registry.get(m)) {
        Some(model) => {
            let (ids, matched) = page(state, tx, caller, schedule, model, after).await?;
            if ids.is_empty() {
                return Ok(Ran::default());
            }
            w.guard(model.handle(), &ids, matched, None);
            let sees = Sees { state, caller };
            let tree = Tree::of(schedule.reads.iter().map(String::as_str));
            let loader = Loader {
                tx,
                registry,
                visible: &sees,
                input_bytes: state.runtime().input_bytes(),
            };
            let batch = loader.load(model, &ids, &tree, true).await.map_err(fault)?;
            (batch, ids)
        }
        None if schedule.model.is_some() => {
            return Err(not_installed(&schedule.id));
        }
        None => (Batch::new(0), Vec::new()),
    };
    let module = schedule.origin.module.as_str();
    let call = Call::new(&schedule.function, batch, Expect::WriteSet).params(w.params().clone());
    let Output::WriteSet(set) = state
        .runtime()
        .call(caller.tenant().0, module, call)
        .await
        .map_err(fault)?
    else {
        return Err(fault(LogicFault::Logic {
            module: module.to_owned(),
            function: schedule.function.clone(),
            error: LogicError::new(LogicCode::Contract, "a schedule returns a write set"),
        }));
    };
    // A schedule declares no `writes`: its op rules are those of an action that lists none.
    let origin = Origin {
        module,
        function: &schedule.function,
        writes: ("", None),
    };
    let mut checks = Vec::new();
    ops::apply(&mut w, &origin, &set, &mut checks).await?;
    w.settle(None).await?;
    // Every written record's scope, one statement per model and scope (rule 17).
    let checks: Vec<(&Model, &Scope, i64)> = checks.iter().map(|(m, s, id)| (*m, s, *id)).collect();
    w.check_scopes(&checks).await?;
    // The job commits the page: the draw goes now, after every lock the page took.
    w.draw_now().await?;
    let full = u32::try_from(ids.len()).is_ok_and(|n| n == PAGE);
    let written = written(&set.ops);
    Ok(Ran {
        read: ids.len(),
        next_after: if full { ids.last().copied() } else { None },
        messages: set.messages,
        written,
    })
}

/// The `after` of a page job's payload: `{"after": <id>}`, or none for the first page.
///
/// # Errors
/// A payload of another shape.
pub fn after(payload: &Json) -> Result<Option<i64>, String> {
    match payload.get("after") {
        None | Some(Json::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| format!("the page payload's after is not a record id: {v}")),
    }
}

/// `ZN-H405` for schedule `id` whose model the registry does not hold: a broken registry, which no
/// retry mends, so the job fails for good.
fn not_installed(id: &str) -> ApiError {
    tracing::error!(schedule = id, "a schedule's model is not installed");
    ApiError::new(
        StatusCode::NOT_FOUND,
        code::NO_MODEL,
        format!("schedule {id:?}: its model is not installed"),
    )
}

/// The models `ops` create, update or delete records of, each once, in the order first written.
fn written(ops: &[zn_runtime::WriteOp]) -> Vec<String> {
    let mut models: Vec<String> = Vec::new();
    for op in ops {
        // A mail to send writes no record.
        let (zn_runtime::WriteOp::Create { model, .. }
        | zn_runtime::WriteOp::Update { model, .. }
        | zn_runtime::WriteOp::Delete { model, .. }) = op
        else {
            continue;
        };
        if !models.iter().any(|m| m == model) {
            models.push(model.clone());
        }
    }
    models
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_page_payload_names_where_it_starts() {
        assert_eq!(after(&json!({})), Ok(None));
        assert_eq!(after(&json!({ "after": null })), Ok(None));
        assert_eq!(after(&json!({ "after": 1000 })), Ok(Some(1000)));
        for bad in [
            json!({ "after": "7" }),
            json!({ "after": 0 }),
            json!({ "after": -2 }),
        ] {
            assert!(after(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_schedule_without_its_model_is_not_found() {
        let e = not_installed("sales:expire_quotations");
        assert_eq!((e.status, e.code), (StatusCode::NOT_FOUND, code::NO_MODEL));
        assert!(
            e.message.contains("sales:expire_quotations"),
            "{}",
            e.message
        );
    }

    #[test]
    fn a_pages_written_models_are_each_named_once_in_the_order_first_written() {
        use zn_runtime::{IdRef, WriteOp};
        let update = |model: &str| WriteOp::Update {
            model: model.to_owned(),
            id: IdRef::Id(2),
            values: serde_json::Map::new(),
        };
        let ops = [
            update("sales:order"),
            WriteOp::Create {
                model: "base:user".to_owned(),
                tmp: None,
                values: serde_json::Map::new(),
            },
            update("sales:order"),
            WriteOp::Delete {
                model: "base:role".to_owned(),
                id: IdRef::Id(1),
            },
        ];
        assert_eq!(written(&ops), ["sales:order", "base:user", "base:role"]);
        assert_eq!(written(&[]), Vec::<String>::new());
    }
}
