//! `POST /models/{model}/actions/{name}` with `{"ids"?: [...], "args"?: {...}}`: runs a model action
//! (docs/decisions.md 2.2) as the caller.
//!
//! - The caller needs read on the model and, when the action lists roles, one of them (implied roles
//!   count); every model a `reads` path passes through must be readable too. Otherwise the action
//!   answers like one that does not exist (`404 ZN-H424`).
//! - `ids` follow `records`: exactly one, 1 to 1,000, or none. Every id must be readable by the
//!   caller, else the whole call is `404 ZN-H406` and nothing runs.
//! - `args` are checked against the declared params ([`super::args`]).
//! - The batch (`id` plus the `reads` paths) is loaded through the caller's read scope, the function
//!   runs in the bundle of the model's owner, and the returned write set is applied in one
//!   transaction through the write path ([`super::ops`]), then the logic it sets off, then every
//!   written record is checked against the caller's scope before commit.
//! - `ai` is declarative for now: the answer carries it; the AI channel acts on it later.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Value as Json, json};
use zn_engine::compile::Scope;
use zn_engine::manifest::{Ai, Records};
use zn_engine::registry::{Action, Model, Operation};
use zn_logic::load::{Tree, Visible, load};
use zn_runtime::{Call, Expect, Output};
use zn_sql::query::{Cond, Select};

use super::apply::{Writer, fault, int, out_of_scope};
use super::args::args;
use super::ops::{self, Origin};
use super::values::ids;
use super::write::rollback;
use super::{MAX_IDS, body, id_in, related_scope, root, sys};
use crate::caller::Caller;
use crate::error::{ApiError, code, json as respond};
use crate::harden::json_body;
use crate::state::AppState;

fn no_action(model: &str, name: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        code::NO_ACTION,
        format!("model {model:?} has no action {name:?}"),
    )
}

/// What the caller may read, for the action's batch.
struct Sees<'a> {
    state: &'a AppState,
    caller: &'a Caller,
}

impl Visible for Sees<'_> {
    fn rows(&self, model: &Model) -> Option<Cond> {
        related_scope(self.state, self.caller, model.handle(), Operation::Read)
            .ok()
            .flatten()
            .map(|s| s.rows)
    }
}

/// The action when the caller may run it.
fn runnable<'a>(
    state: &'a AppState,
    caller: &Caller,
    model: &'a Model,
    name: &str,
) -> Result<(&'a Action, Scope), ApiError> {
    let none = || no_action(&model.id, name);
    let action = model.action(name).ok_or_else(none)?;
    let Some(read) = related_scope(state, caller, model.handle(), Operation::Read)? else {
        return Err(none());
    };
    if !action.roles.is_empty() && !action.roles.iter().any(|r| caller.roles.contains(*r)) {
        return Err(none());
    }
    for path in &action.reads {
        let mut at = model;
        for part in path.split('.') {
            let Some(next) = at
                .field(part)
                .and_then(|f| f.target)
                .and_then(|t| state.registry().get(t))
            else {
                break;
            };
            if related_scope(state, caller, next.handle(), Operation::Read)?.is_none() {
                return Err(none());
            }
            at = next;
        }
    }
    Ok((action, read))
}

/// The ids the body gives, as `records` asks.
fn record_ids(records: Records, json: Option<&Json>) -> Result<Vec<i64>, ApiError> {
    let given = match json {
        None | Some(Json::Null) => Vec::new(),
        Some(j) => ids(j, "/ids", MAX_IDS)?,
    };
    let ok = match records {
        Records::One => given.len() == 1,
        Records::Many => !given.is_empty(),
        Records::NoRecords => given.is_empty(),
    };
    if ok {
        Ok(given)
    } else {
        let want = match records {
            Records::One => "exactly one record id",
            Records::Many => "1 to 1000 record ids",
            Records::NoRecords => "no record ids: the action runs on the model",
        };
        Err(ApiError::shape("/ids", format!("the action takes {want}")))
    }
}

fn ai_name(ai: Ai) -> &'static str {
    match ai {
        Ai::Auto => "auto",
        Ai::Confirm => "confirm",
        Ai::Never => "never",
    }
}

/// `POST /models/{model}/actions/{name}`: `200` with what the action wrote and its messages.
pub async fn run(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, name)): Path<(String, String)>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let Some(model) = state.registry().model(&model_id) else {
        return Err(no_action(&model_id, &name));
    };
    let (action, read) = runnable(&state, &caller, model, &name)?;
    let json = json_body(&headers, bytes)?;
    let b = body::object(&json, &["ids", "args"])?;
    let ids = record_ids(action.records, b.get("ids"))?;
    let args = args(&state, &caller, action, b.get("args")).await?;
    if !ids.is_empty() {
        let rows = state
            .db()
            .select(&Select {
                tenant: caller.tenant(),
                from: root(model)?,
                columns: vec![sys("id")?],
                filter: Cond::And(vec![read.rows.clone(), id_in(sys("id")?, &ids)]),
                order: vec![],
                limit: None,
                offset: None,
            })
            .await?;
        let found: Vec<i64> = rows.iter().filter_map(|r| int(r.first())).collect();
        if let Some(missing) = ids.iter().find(|id| !found.contains(id)) {
            return Err(ApiError::no_record(*missing));
        }
    }
    let tx = state.db().begin(caller.tenant()).await?;
    let mut w = Writer::new(&state, &tx, &caller);
    let done = execute(&mut w, model, action, &ids, args).await;
    drop(w);
    match done {
        Ok(answer) => {
            tx.commit().await?;
            Ok(respond(StatusCode::OK, &answer))
        }
        Err(e) => Err(rollback(tx, e).await),
    }
}

async fn execute(
    w: &mut Writer<'_>,
    model: &Model,
    action: &Action,
    ids: &[i64],
    args: Json,
) -> Result<Json, ApiError> {
    let state = w.state;
    let sees = Sees {
        state,
        caller: w.caller,
    };
    let tree = Tree::of(action.reads.iter().map(String::as_str));
    let batch = load(w.tx, state.registry(), model, ids, &tree, true, &sees)
        .await
        .map_err(fault)?;
    let mut params = w.params().clone();
    params["args"] = args;
    let module = model.origin.module.as_str();
    let call = Call::new(&action.function, batch, Expect::WriteSet).params(params);
    let Output::WriteSet(set) = state
        .runtime()
        .call(w.caller.tenant().0, module, call)
        .await
        .map_err(fault)?
    else {
        return Err(ApiError::internal("an action returned no write set"));
    };
    let mut checks = Vec::new();
    let origin = Origin {
        module,
        function: &action.function,
    };
    let applied = ops::apply(w, &origin, &set, &mut checks).await?;
    w.settle(None).await?;
    for (m, scope, id) in &checks {
        if !w.in_scope(m, scope, *id).await? {
            return Err(out_of_scope());
        }
    }
    let mut answer = applied.json();
    answer["action"] = json!(action.name);
    answer["ai"] = json!(ai_name(action.ai));
    answer["messages"] = json!(set.messages);
    Ok(answer)
}
