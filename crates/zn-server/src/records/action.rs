//! `POST /models/{model}/actions/{name}` with `{"ids"?: [...], "args"?: {...}}`: runs a model action
//! (docs/decisions.md 2.2) as the caller.
//!
//! - The caller needs read on the model and, when the action lists roles, one of them (implied roles
//!   count); every model a `reads` path passes through must be readable too. Otherwise the action
//!   answers like one that does not exist (`404 ZN-H424`).
//! - `ids` follow `records`: exactly one, 1 to 1,000, or none. Every id must be readable by the
//!   caller, else the whole call is `404 ZN-H406` and nothing runs. An action with a `when` condition
//!   runs only on records that meet it: one readable record that does not is `409 ZN-H427`, naming the
//!   record and the action but no field value (the condition is the module's, so it may read fields
//!   the caller cannot; unreadable records are still only "not found"). One statement checks both;
//!   a second runs only on a refusal, to tell the two answers apart. Inside the transaction the batch
//!   load reads the records with `when` and locks them (`FOR NO KEY UPDATE`, in the statement that
//!   reads their own fields: no statement more when `reads` names an own field of the model, one when
//!   it names none, as there is no such read to carry the lock): a record another request is changing
//!   is waited
//!   for and then checked again, and one that no longer meets `when` (or is gone) is refused with
//!   `ZN-H427` before the function runs. The locked records cannot change until commit, whether the
//!   action writes them, writes other records only, or writes nothing, so it never applies to a
//!   record that left `when`, and two concurrent runs never both apply. A `when` through a relation
//!   (`customer.blocked`) reads the related record as the statement sees it; only the action's own
//!   records are locked. The first update or delete of each record also carries `when` in its own
//!   filter (`Writer::guard`, no statement more), answering `ZN-H427` if it ever finds the record
//!   changed.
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
use zn_engine::compile::{Compiler, Scope};
use zn_engine::manifest::{Ai, Records};
use zn_engine::registry::{Action, Model, Operation};
use zn_logic::load::{Loader, Locked, Tree};
use zn_runtime::{Call, Expect, Output};
use zn_sql::query::{Cond, RowLock, Select};
use zn_sql::request_key::Stored;

use super::apply::{Refused, Writer, fault, int};
use super::args::args;
use super::callers::{Judged, Written};
use super::changes;
use super::key::{self, Keyed, Opened, Route};
use super::open::Screen;
use super::ops::{self, Origin};
use super::values::ids;
use super::write::rollback;
use super::{MAX_IDS, Sees, body, id_in, related_scope, root, sys};
use crate::caller::Caller;
use crate::error::{ApiError, code, json as respond};
use crate::harden::json_body;
use crate::state::AppState;
use crate::writes::MeterRef;

fn no_action(model: &str, name: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        code::NO_ACTION,
        format!("model {model:?} has no action {name:?}"),
    )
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

/// What an action call needs, read and checked before its transaction.
struct Acting<'a> {
    model: &'a Model,
    action: &'a Action,
    ids: Vec<i64>,
    args: Json,
    when: Option<Cond>,
}

async fn acting<'a>(
    state: &'a AppState,
    caller: &Caller,
    (model_id, name): (&str, &str),
    headers: &HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Acting<'a>, ApiError> {
    let Some(model) = state.registry().model(model_id) else {
        return Err(no_action(model_id, name));
    };
    let (action, read) = runnable(state, caller, model, name)?;
    let json = json_body(headers, bytes)?;
    let b = body::object(&json, &["ids", "args"])?;
    let ids = record_ids(action.records, b.get("ids"))?;
    let args = args(state, caller, action, b.get("args")).await?;
    let when = if ids.is_empty() {
        None
    } else {
        when(state, caller, model, action)?
    };
    if !ids.is_empty() {
        let found = readable(state, caller, model, &read, &ids, when.clone()).await?;
        if ids.iter().any(|id| !found.contains(id)) {
            // Only on a refusal: unreadable records are not found; readable ones the action does not
            // apply to are named as such.
            let seen = match when {
                Some(_) => readable(state, caller, model, &read, &ids, None).await?,
                None => found.clone(),
            };
            if let Some(missing) = ids.iter().find(|id| !seen.contains(id)) {
                return Err(ApiError::no_record(*missing));
            }
            if let Some(refused) = ids.iter().find(|id| !found.contains(id)) {
                return Err(not_applicable(&action.name, *refused));
            }
        }
    }
    Ok(Acting {
        model,
        action,
        ids,
        args,
        when,
    })
}

/// `POST /models/{model}/actions/{name}`: `200` with what the action wrote and its messages.
pub async fn run(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, name)): Path<(String, String)>,
    headers: HeaderMap,
    meter: MeterRef,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let keyed = Keyed::read(
        &state,
        &caller,
        &headers,
        Route::Action,
        &[&model_id, &name],
        key::raw(&bytes),
    )?;
    let a = match acting(&state, &caller, (&model_id, &name), &headers, bytes).await {
        Ok(a) => a,
        Err(e) => {
            let stored = key::refused(&state, keyed.as_ref(), e).await?;
            return Ok(acted_again(&state, &caller, &stored));
        }
    };
    let (tx, claim) = match key::begin(&state, &caller, keyed.as_ref()).await? {
        Opened::Fresh(tx, claim) => (tx, claim),
        Opened::Replay(tx, stored) => {
            let again = acted_again(&state, &caller, &stored);
            return Ok(key::replay(tx, async { again }).await);
        }
    };
    let (model, action) = (a.model, a.action);
    let mut w = Writer::new(&state, &tx, &caller, &meter);
    if let Some(when) = &a.when {
        // Carried by the first write of each record too, inside this transaction.
        let name = action.name.clone();
        let refused: Refused = Box::new(move |id| not_applicable(&name, id));
        w.guard(model.handle(), &a.ids, when.clone(), Some(refused));
    }
    let done = execute(&mut w, model, action, &a.ids, a.args, a.when.as_ref()).await;
    let created = w.collided();
    let numbering = w.numbering();
    let audits = w.audits("action");
    let touched = w.touched();
    drop(w);
    match done {
        Ok(mut answer) => {
            let changed = state.touches_principals(touched.iter().map(String::as_str));
            key::flag_principals(&mut answer, changed);
            let committed = key::commit(
                &state,
                tx,
                claim.as_ref(),
                (StatusCode::OK, &answer),
                &numbering,
                &audits,
            )
            .await;
            // Forgotten whatever the commit answered: an unknown outcome (`503 ZN-H455`) may have
            // committed, and a needless forget costs one re-read.
            if changed {
                state.forget_principals(caller.tenant());
            }
            committed?;
            key::unflag_principals(&mut answer);
            Ok(respond(StatusCode::OK, &answer))
        }
        Err(e) => {
            let e = rollback(tx, e).await;
            Err(changes::conflicts(&state, caller.tenant(), created, e).await)
        }
    }
}

/// An action repeated with its key: the answer it gave (ids and messages, never field values),
/// and the principal cache told again when the first attempt told it (an answer stored by an
/// earlier release: about the models it updated or deleted).
fn acted_again(state: &AppState, caller: &Caller, stored: &Stored) -> Response {
    if !key::principals_flagged(&stored.answer) {
        state.principals_changed(caller.tenant(), written(&stored.answer));
        return key::replayed(respond(StatusCode::OK, &stored.answer));
    }
    state.forget_principals(caller.tenant());
    let mut answer = stored.answer.clone();
    key::unflag_principals(&mut answer);
    key::replayed(respond(StatusCode::OK, &answer))
}

async fn execute(
    w: &mut Writer<'_>,
    model: &Model,
    action: &Action,
    ids: &[i64],
    args: Json,
    when: Option<&Cond>,
) -> Result<Json, ApiError> {
    let state = w.state;
    let sees = Sees {
        state,
        caller: w.caller,
    };
    let tree = Tree::of(action.reads.iter().map(String::as_str));
    let loader = Loader {
        tx: w.tx,
        registry: state.registry(),
        visible: &sees,
        input_bytes: state.runtime().input_bytes(),
        // An action's batch reads what its caller reads; its writes still meet the jobs.
        hidden: false,
    };
    let batch = match when {
        // The records are read with `when` and locked until commit, as the action's writes of them will
        // want them: one changed meanwhile by another request is waited for and checked again.
        Some(when) => match loader
            .locked(
                model,
                ids,
                &tree,
                (
                    if zn_logic::zz("weak-action") {
                        RowLock::NoKeyUpdate
                    } else {
                        held_as(state, model, action)
                    },
                    when,
                ),
            )
            .await
            .map_err(fault)?
        {
            Locked::Loaded(batch) => batch,
            Locked::Left(left) => {
                return Err(left.first().map_or_else(
                    || ApiError::internal("a locked load left out no record"),
                    |&id| not_applicable(&action.name, id),
                ));
            }
        },
        None => loader.load(model, ids, &tree, true).await.map_err(fault)?,
    };
    let mut params = w.params().clone();
    params["args"] = args;
    // The declaring module's bundle runs it and its writes are judged as that module sees them: the
    // model's owner, or the module whose extension adds the action (decisions 2.2 "Actions").
    let module = action.origin.module.as_str();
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
        writes: (&model.id, action.writes.as_deref()),
        screen: Some(Screen {
            action: &action.name,
            targets: &action.targets,
        }),
    };
    let applied = ops::apply(w, &origin, &set, &mut checks).await?;
    w.settle(None).await?;
    // Every written record's scope, one statement per model and scope (rule 17).
    let checks: Vec<Written<'_>> = checks.iter().map(Judged::written).collect();
    w.check_scopes(&checks).await?;
    let mut answer = applied.json();
    answer["action"] = json!(action.name);
    answer["ai"] = json!(ai_name(action.ai));
    answer["messages"] = json!(set.messages);
    if let Some(open) = applied.open {
        answer["open"] = open;
    }
    Ok(answer)
}

// ── Action `when` (decisions 4 "Module authoring") ──

/// The action's `when`, compiled as its declaring module wrote it; `None` when it has none. A
/// condition that does not compile (which `zn check` refuses, `ZN-E233` and the filter codes) refuses
/// the call: an action never runs on records it was not checked against.
fn when(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    action: &Action,
) -> Result<Option<Cond>, ApiError> {
    let Some(filter) = &action.when else {
        return Ok(None);
    };
    Compiler::new(state.registry(), &caller.ctx)
        .filter(model.handle(), filter, &action.origin.module)
        .map(Some)
        .map_err(|errors| {
            ApiError::internal(&format!(
                "the when condition of action {}.{} does not compile: {errors:?}",
                model.id, action.name
            ))
        })
}

/// Which of `ids` the caller reads (and, with `when`, which of those meet it): one statement.
async fn readable(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    read: &Scope,
    ids: &[i64],
    when: Option<Cond>,
) -> Result<Vec<i64>, ApiError> {
    let mut filter = vec![read.rows.clone(), id_in(sys("id")?, ids)];
    filter.extend(when);
    let rows = state
        .db()
        .select(&Select {
            tenant: caller.tenant(),
            from: root(model)?,
            columns: vec![sys("id")?],
            filter: Cond::And(filter),
            order: vec![],
            limit: None,
            offset: None,
        })
        .await?;
    Ok(rows.iter().filter_map(|r| int(r.first())).collect())
}

/// `409 ZN-H427`: a readable record the action does not apply to. No field value: the condition may
/// read fields the caller cannot.
fn not_applicable(action: &str, id: i64) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        code::NOT_APPLICABLE,
        format!("action {action:?} does not apply to record {id}"),
    )
    .fix("run the action only on the records it applies to; reload them, their state may have changed")
}

/// The models an action's answer says it updated or deleted.
fn written(answer: &Json) -> impl Iterator<Item = &str> {
    ["updated", "deleted"]
        .into_iter()
        .filter_map(|k| answer[k].as_array())
        .flatten()
        .filter_map(|op| op["model"].as_str())
}

// ── How an action holds its records | docs/decisions.md 2.2 "Values read through references", #998 ──

/// The lock an action with a `when` takes of its records as it loads them: `FOR UPDATE` when it may write
/// a field of them that is read through a reference ([`zn_logic::Plan::read_through`]; any field when it
/// declares no `writes`), so that no later write raises the lock. A create naming one of them in between
/// would hold it by key and wait for it at its settle, and the two would wait for each other.
fn held_as(state: &AppState, model: &Model, action: &Action) -> RowLock {
    let plan = state.plan();
    let m = model.handle();
    zn_logic::written_lock(match action.writes.as_deref() {
        None => plan.read_by_name(m),
        // Every update bumps these too, and one that numbers a record may fill its series date.
        Some(fields) => {
            let bumped = ["version", "updated_at", "updated_by"];
            let writes = |name: &str| fields.iter().any(|f| f == name);
            let dates: Vec<&str> = model
                .date_fills_of(writes)
                .map(|f| f.date.name.as_str())
                .collect();
            let written = fields.iter().map(String::as_str).chain(bumped);
            plan.read_through(
                m,
                written.chain(dates.iter().copied().take(
                    if zn_logic::zz("no-filled-date-action") {
                        0
                    } else {
                        99
                    },
                )),
            )
        }
    })
}
