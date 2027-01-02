//! Writes: create, update and delete, each in one transaction for the caller's tenant, through the
//! shared write path ([`super::apply::Writer`]) with module logic around it.
//!
//! - Every referenced record must be readable by the caller (`ZN-H411`), checked first.
//! - Update compares the record's version (`ZN-H415`) and bumps it; `updated_at` and `updated_by`
//!   are set by the server, `created_by` on create.
//! - A create may list new child records under a `children` field (docs/decisions.md 2.2): they are
//!   created after the parent in the same transaction, their inverse reference filled by the server,
//!   each checked against the caller's create access on the child model. Whatever their number, the
//!   records they and the parent name are checked in one statement per target model, the children
//!   inserted in one statement, their links in one per field, and the scopes in one per model.
//! - After the write the rows must still lie inside the caller's create or update scope, or the
//!   transaction is rolled back with `403 ZN-H403`: a caller cannot write a record out of its own
//!   reach. A broken logic constraint rolls back with `422 ZN-H422`.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as Json, json};
use zn_engine::compile::Scope;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, Model, Operation, Storage};
use zn_engine::rights::FieldRights;
use zn_sql::Tx;
use zn_sql::request_key::Stored;

use super::apply::{Draft, Writer, account_gate};
use super::attach::{self, Attaching, Keep};
use super::body::escape;
use super::callers::{self, Spot, Written};
use super::changes::{self, Changes, Given, Place};
use super::key::{self, Keyed, Opened, Route};
use super::read::one;
use super::{body, links, model, path_id, scope};
use crate::caller::Caller;
use crate::error::{ApiError, json as respond};
use crate::harden::json_body;
use crate::state::AppState;
use crate::writes::MeterRef;

/// Fails when a record left its scope (one statement per model and scope) or fails a caller check
/// (one statement more when one runs), so the handler rolls back.
async fn finish(w: &Writer<'_>, written: &[Written<'_>]) -> Result<(), ApiError> {
    w.check_scopes(written).await
}

/// The record as the caller now reads it, or just its id when it may write but not read it, with
/// the `more` of its related lists (a list longer than `ZN_RELATED_PAGE_MAX` continues there).
async fn answer(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    id: i64,
    status: StatusCode,
) -> Result<Response, ApiError> {
    let (record, more, deferred) = one(state, caller, model, id, None)
        .await?
        .unwrap_or_else(|| (json!({ "id": id }), json!({}), Json::Null));
    Ok(respond(status, &answered(record, more, deferred)))
}

/// Rolls back and returns `e`.
pub(crate) async fn rollback(tx: Tx, e: ApiError) -> ApiError {
    // Dropping the transaction would roll back too; telling the server keeps the connection.
    let _ = tx.rollback().await;
    e
}

/// New child records of one `children` field, read and checked before the transaction.
struct Nested<'a> {
    /// The `children` field of the parent.
    field: &'a Field,
    model: &'a Model,
    scope: Scope,
    inverse: &'a Field,
    rows: Vec<Changes<'a>>,
}

/// Reads the new child records `changes` lists, with the caller's create access on each child model:
/// the children read, up to the first error, and that error. The records they name are checked by
/// the caller, together with the parent's ([`creating`]), before that error is answered, so the
/// first error in request order answers as when each child was checked as it was read.
fn nested<'a>(
    state: &'a AppState,
    caller: &Caller,
    children: &[(&'a Field, Vec<Json>)],
) -> (Vec<Nested<'a>>, Option<ApiError>) {
    let mut out = Vec::with_capacity(children.len());
    for (field, items) in children {
        let at = format!("/values/{}", escape(&field.name));
        let (FieldKind::Children { inverse, .. }, Some(target)) = (&field.kind, field.target)
        else {
            let e = ApiError::internal(&format!("{} is not children", field.name));
            return (out, Some(e));
        };
        let (Some(child), Some(inv)) = (
            state.registry().get(target),
            state.registry().get(target).and_then(|m| m.field(inverse)),
        ) else {
            let e = ApiError::internal(&format!("{} has no inverse", field.name));
            return (out, Some(e));
        };
        let scope = match scope(state, caller, child, Operation::Create, None) {
            Ok(scope) => scope,
            Err(e) => return (out, Some(e.at(&at))),
        };
        let mut n = Nested {
            field,
            model: child,
            scope,
            inverse: inv,
            rows: Vec::with_capacity(items.len()),
        };
        for (i, item) in items.iter().enumerate() {
            let place = Place {
                at: &format!("{at}/{i}"),
                creating: true,
                nested: false,
                filled: Some(inverse),
            };
            match changes::read_at(child, Some(item), &place) {
                Ok(c) => n.rows.push(c),
                Err(e) => {
                    out.push(n);
                    return (out, Some(e));
                }
            }
        }
        out.push(n);
    }
    (out, None)
}

/// What a create needs, read and checked before its transaction.
struct Creating<'a> {
    model: &'a Model,
    scope: Scope,
    changes: Changes<'a>,
    children: Vec<Nested<'a>>,
    /// The attach guard of the file ids the parent and its children set.
    attaching: Option<Attaching>,
}

async fn creating<'a>(
    state: &'a AppState,
    caller: &Caller,
    model_id: &str,
    headers: &HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Creating<'a>, ApiError> {
    let model = model(state, model_id)?;
    let json = json_body(headers, bytes)?;
    let b = body::object(&json, &["values"])?;
    let scope = scope(state, caller, model, Operation::Create, None)?;
    let changes = changes::read(model, b.get("values"), true)?;
    account_gate(state, caller, model, None)?;
    // A user record created as a child meets the same gate, also before any record is checked.
    for (field, items) in &changes.children {
        if let (false, Some(child)) = (
            items.is_empty(),
            field.target.and_then(|t| state.registry().get(t)),
        ) {
            account_gate(state, caller, child, None)?;
        }
    }
    let (children, stopped) = nested(state, caller, &changes.children);
    // Every record the parent and its children name, in one statement per target model (rule 17);
    // the first unreadable one in request order answers, then an error reading a later child, as
    // when each was checked as it was read.
    let mut refs: Vec<&links::Refs<'_>> = changes.refs.iter().collect();
    for n in &children {
        refs.extend(n.rows.iter().flat_map(|c| &c.refs));
    }
    links::check(state, caller, &refs).await?;
    if let Some(e) = stopped {
        return Err(e);
    }
    let mut writes = vec![(model, changes.files.as_slice())];
    for n in &children {
        writes.extend(n.rows.iter().map(|c| (n.model, c.files.as_slice())));
    }
    let attaching = Attaching::new(
        caller.tenant(),
        caller.user,
        (attach::grace(state.files()), std::time::SystemTime::now()),
        &writes,
        None,
    )?;
    Ok(Creating {
        model,
        scope,
        changes,
        children,
        attaching,
    })
}

/// `POST /models/{model}/records` with `{"values": {...}}`: `201` and the new record, with the ids of
/// the child records it created under each `children` field it gave.
pub async fn create(
    State(state): State<AppState>,
    caller: Caller,
    Path(model_id): Path<String>,
    headers: HeaderMap,
    meter: MeterRef,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let keyed = Keyed::read(
        &state,
        &caller,
        &headers,
        Route::Create,
        &[&model_id],
        key::raw(&bytes),
    )?;
    let mut c = match creating(&state, &caller, &model_id, &headers, bytes).await {
        Ok(c) => c,
        Err(e) => {
            let stored = key::refused(&state, keyed.as_ref(), e).await?;
            let model = model(&state, &model_id)?;
            return created_again(&state, &caller, model, &stored).await;
        }
    };
    let (tx, claim) = match key::begin(&state, &caller, keyed.as_ref()).await? {
        Opened::Fresh(tx, claim) => (tx, claim),
        Opened::Replay(tx, stored) => {
            return key::replay(tx, created_again(&state, &caller, c.model, &stored)).await;
        }
    };
    let mut w = Writer::new(&state, &tx, &caller, &meter);
    w.attach(c.attaching.take());
    w.given = Given::values(c.model, &c.changes);
    let done = create_in(&mut w, c.model, &c.scope, &c.changes, &c.children).await;
    let created = w.collided();
    let given = std::mem::take(&mut w.given);
    let numbering = w.numbering();
    let audits = w.audits("api");
    let touched = w.touched();
    drop(w);
    let (id, made) = match done {
        Ok(done) => done,
        Err(e) => {
            let e = rollback(tx, e).await;
            return Err(changes::conflicts(&state, caller.tenant(), created, &given, e).await);
        }
    };
    // ponytail: the outbox row for this change is written here once the outbox table lands.
    let made: serde_json::Map<String, Json> = made
        .into_iter()
        .map(|(field, ids)| (field, json!(ids)))
        .collect();
    // A pointer bounded by the model, never by the data: the record's id and the names of the
    // `children` fields the request gave; a replay reads them again.
    let names: Vec<&str> = made.keys().map(String::as_str).collect();
    let mut stored = json!({ "model": c.model.id, "id": id, "made": names });
    let changed = state.touches_principals(touched.iter().map(String::as_str));
    key::flag_principals(&mut stored, changed);
    let committed = key::commit(
        &state,
        tx,
        claim.as_ref(),
        (StatusCode::CREATED, &stored),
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
    created_answer(&state, &caller, c.model, id, &made).await
}

/// `201` with the record as the caller now reads it and the child ids it created.
async fn created_answer(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    id: i64,
    made: &serde_json::Map<String, Json>,
) -> Result<Response, ApiError> {
    let (mut record, more, deferred) = one(state, caller, model, id, None)
        .await?
        .unwrap_or_else(|| (json!({ "id": id }), json!({}), Json::Null));
    for (field, ids) in made {
        record[field] = ids.clone();
    }
    Ok(respond(
        StatusCode::CREATED,
        &answered(record, more, deferred),
    ))
}

/// A create repeated with its key: the record as the caller reads it now, with the `children`
/// fields the create gave read again (a list longer than `ZN_RELATED_PAGE_MAX` continues in
/// `more`), so the stored answer never grows with the write.
async fn created_again(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    stored: &Stored,
) -> Result<Response, ApiError> {
    let id = key::stored_id(stored)?;
    if key::principals_flagged(&stored.answer) {
        state.forget_principals(caller.tenant());
    }
    let made: Vec<&str> = stored.answer["made"]
        .as_array()
        .map_or_else(Vec::new, |names| {
            names.iter().filter_map(Json::as_str).collect()
        });
    let fields = (!made.is_empty())
        .then(|| replay_fields(&state.registry().rights(model, &caller.roles), &made));
    let (record, more, deferred) = one(state, caller, model, id, fields)
        .await?
        .unwrap_or_else(|| (json!({ "id": id }), json!({}), Json::Null));
    Ok(key::replayed(respond(
        StatusCode::CREATED,
        &answered(record, more, deferred),
    )))
}

async fn create_in(
    w: &mut Writer<'_>,
    model: &Model,
    scope: &Scope,
    changes: &Changes<'_>,
    children: &[Nested<'_>],
) -> Result<(i64, Vec<(String, Vec<i64>)>), ApiError> {
    let ids = w.create(model, vec![Draft::of(changes, "/values")]).await?;
    let Some(&id) = ids.first() else {
        return Err(ApiError::internal("insert returned no id"));
    };
    let root_fires = callers::on_create(model);
    let mut created = Vec::new();
    for n in children {
        let drafts = n
            .rows
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut d = Draft::of(c, format!("/values/{}/{i}", escape(&n.field.name)));
                d.values
                    .insert(n.inverse.name.clone(), Some(zn_sql::query::Value::Int(id)));
                d.filled = Some(n.inverse.name.clone());
                d
            })
            .collect();
        let ids = w.create(n.model, drafts).await?;
        created.push((n, ids));
    }
    let child_fires: Vec<Vec<usize>> = created
        .iter()
        .map(|(n, _)| callers::on_create(n.model))
        .collect();
    let mut written = vec![Written {
        model,
        scope,
        id,
        at: 0,
        spot: Spot::Values,
        fires: &root_fires,
    }];
    for ((n, ids), fires) in created.iter().zip(&child_fires) {
        for (index, &i) in ids.iter().enumerate() {
            let at = u32::try_from(written.len()).unwrap_or(u32::MAX);
            written.push(Written {
                model: n.model,
                scope: &n.scope,
                id: i,
                at,
                spot: Spot::Child {
                    field: &n.field.name,
                    index,
                },
                fires,
            });
        }
    }
    w.settle(Some((model.handle(), id))).await?;
    finish(w, &written).await?;
    let made = created
        .into_iter()
        .map(|(n, ids)| (n.field.name.clone(), ids))
        .collect();
    Ok((id, made))
}

/// What an update needs, read and checked before its transaction.
struct Updating<'a> {
    model: &'a Model,
    id: i64,
    version: i64,
    scope: Scope,
    changes: Changes<'a>,
    /// The attach guard of the file ids the update sets; the record's own files stay.
    attaching: Option<Attaching>,
}

async fn updating<'a>(
    state: &'a AppState,
    caller: &Caller,
    (model_id, id): (&str, &str),
    headers: &HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Updating<'a>, ApiError> {
    let model = model(state, model_id)?;
    let id = path_id(id)?;
    let json = json_body(headers, bytes)?;
    let b = body::object(&json, &["version", "values"])?;
    let Some(version) = b.get("version").and_then(Json::as_i64) else {
        return Err(ApiError::shape(
            "/version",
            "version is required: the version you read",
        ));
    };
    let scope = scope(state, caller, model, Operation::Update, None)?;
    // A numbered field written is refused here (`ZN-H811`), counted by its reason (#557).
    let changes = changes::read(model, b.get("values"), false)
        .inspect_err(|e| state.sequence_meter().refused(e))?;
    if changes.is_empty() {
        return Err(ApiError::shape("/values", "nothing to change"));
    }
    account_gate(state, caller, model, Some(&changes))?;
    let refs: Vec<&links::Refs<'_>> = changes.refs.iter().collect();
    links::check(state, caller, &refs).await?;
    let keep = Keep {
        model,
        rows: scope.rows.clone(),
        id,
    };
    let attaching = Attaching::new(
        caller.tenant(),
        caller.user,
        (attach::grace(state.files()), std::time::SystemTime::now()),
        &[(model, changes.files.as_slice())],
        Some(&keep),
    )?;
    Ok(Updating {
        model,
        id,
        version,
        scope,
        changes,
        attaching,
    })
}

/// `PATCH /models/{model}/records/{id}` with `{"version": n, "values": {...}}`.
pub async fn update(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, id)): Path<(String, String)>,
    headers: HeaderMap,
    meter: MeterRef,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let keyed = Keyed::read(
        &state,
        &caller,
        &headers,
        Route::Update,
        &[&model_id, &id],
        key::raw(&bytes),
    )?;
    let u = match updating(&state, &caller, (&model_id, &id), &headers, bytes).await {
        Ok(u) => u,
        Err(e) => {
            let stored = key::refused(&state, keyed.as_ref(), e).await?;
            let model = model(&state, &model_id)?;
            return updated_again(&state, &caller, model, &stored).await;
        }
    };
    let (model, id) = (u.model, u.id);
    let (tx, claim) = match key::begin(&state, &caller, keyed.as_ref()).await? {
        Opened::Fresh(tx, claim) => (tx, claim),
        Opened::Replay(tx, stored) => {
            return key::replay(tx, updated_again(&state, &caller, model, &stored)).await;
        }
    };
    let mut w = Writer::new(&state, &tx, &caller, &meter);
    w.attach(u.attaching);
    w.given = Given::values(model, &u.changes);
    let mut fires = callers::on_update(model, &u.changes);
    let done = async {
        let filled = w
            .update(model, &u.scope, id, Some(u.version), u.changes)
            .await?;
        callers::on_filled(model, &mut fires, &filled);
        w.settle(Some((model.handle(), id))).await?;
        let written = Written {
            model,
            scope: &u.scope,
            id,
            at: 0,
            spot: Spot::Values,
            fires: &fires,
        };
        finish(&w, &[written]).await
    }
    .await;
    let numbering = w.numbering();
    let audits = w.audits("api");
    let touched = w.touched();
    drop(w);
    if let Err(e) = done {
        return Err(rollback(tx, e).await);
    }
    let mut stored = json!({ "model": model.id, "id": id });
    let changed = state.touches_principals(touched.iter().map(String::as_str));
    key::flag_principals(&mut stored, changed);
    let committed = key::commit(
        &state,
        tx,
        claim.as_ref(),
        (StatusCode::OK, &stored),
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
    answer(&state, &caller, model, id, StatusCode::OK).await
}

/// An update repeated with its key: the record as the caller reads it now. The principal cache is
/// told again, as after the first attempt (whose answer may have been lost before it was).
async fn updated_again(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    stored: &Stored,
) -> Result<Response, ApiError> {
    let id = key::stored_id(stored)?;
    replayed_principals(state, caller, &stored.answer, &model.id);
    answer(state, caller, model, id, StatusCode::OK)
        .await
        .map(key::replayed)
}

/// What a delete needs, checked before its transaction.
fn deleting<'a>(
    state: &'a AppState,
    caller: &Caller,
    model_id: &str,
    id: &str,
) -> Result<(&'a Model, i64, Scope), ApiError> {
    let model = model(state, model_id)?;
    let id = path_id(id)?;
    let scope = scope(state, caller, model, Operation::Delete, None)?;
    account_gate(state, caller, model, None)?;
    Ok((model, id, scope))
}

/// `DELETE /models/{model}/records/{id}`: `204`.
pub async fn delete(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, id)): Path<(String, String)>,
    headers: HeaderMap,
    meter: MeterRef,
) -> Result<Response, ApiError> {
    let keyed = Keyed::read(
        &state,
        &caller,
        &headers,
        Route::Delete,
        &[&model_id, &id],
        &[],
    )?;
    let (model, id, scope) = match deleting(&state, &caller, &model_id, &id) {
        Ok(d) => d,
        Err(e) => {
            let stored = key::refused(&state, keyed.as_ref(), e).await?;
            return Ok(deleted_again(
                &state,
                &caller,
                &model_id,
                Some(&stored.answer),
            ));
        }
    };
    let (tx, claim) = match key::begin(&state, &caller, keyed.as_ref()).await? {
        Opened::Fresh(tx, claim) => (tx, claim),
        Opened::Replay(tx, stored) => {
            let again = deleted_again(&state, &caller, &model.id, Some(&stored.answer));
            return Ok(key::replay(tx, async { again }).await);
        }
    };
    let mut w = Writer::new(&state, &tx, &caller, &meter);
    let done = async {
        if !w.delete(model, &scope, id).await? {
            return Err(ApiError::no_record(id));
        }
        w.settle(None).await
    }
    .await;
    let numbering = w.numbering();
    let audits = w.audits("api");
    let touched = w.touched();
    drop(w);
    if let Err(e) = done {
        return Err(rollback(tx, e).await);
    }
    // ponytail: the outbox row for this delete is written here once the outbox table lands.
    let mut stored = json!({});
    let changed = state.touches_principals(touched.iter().map(String::as_str));
    key::flag_principals(&mut stored, changed);
    let committed = key::commit(
        &state,
        tx,
        claim.as_ref(),
        (StatusCode::NO_CONTENT, &stored),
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
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// A delete repeated with its key: `204` again, and the principal cache told again.
fn deleted_again(
    state: &AppState,
    caller: &Caller,
    model_id: &str,
    stored: Option<&Json>,
) -> Response {
    replayed_principals(state, caller, stored.unwrap_or(&Json::Null), model_id);
    key::replayed(StatusCode::NO_CONTENT.into_response())
}

/// The fields a create's replay reads: those a plain read of one record gives (stored and linked)
/// and the `children` fields the create gave (`made`), each as far as the model still has it and the
/// caller reads it now.
fn replay_fields<'m>(rights: &FieldRights<'m, '_>, made: &[&str]) -> Vec<&'m str> {
    rights
        .model()
        .fields()
        .iter()
        .filter(|f| {
            matches!(f.storage, Storage::Column(_) | Storage::Link(_))
                || made.contains(&f.name.as_str())
        })
        .map(|f| f.name.as_str())
        .collect()
}

/// A write's answer: `{"record", "more"}`, and `deferred` when a value of the record was left out
/// for its size (it reads `null` in the record; `docs/decisions.md` section 3 "Bytes and memory in
/// flight").
fn answered(record: Json, more: Json, deferred: Json) -> Json {
    let mut answer = serde_json::Map::new();
    answer.insert("record".to_owned(), record);
    answer.insert("more".to_owned(), more);
    if !deferred.is_null() {
        answer.insert("deferred".to_owned(), deferred);
    }
    Json::Object(answer)
}

// ── The principal cache across replays | docs/decisions.md 7.1 "Principal cache" ──

/// A write repeated with its key tells the principal cache again: as its first attempt did when
/// the stored answer carries the flag, else (an answer stored by an earlier release) when the
/// write's own model is one principals are read from.
fn replayed_principals(state: &AppState, caller: &Caller, stored: &Json, model_id: &str) {
    if key::principals_flagged(stored) {
        state.forget_principals(caller.tenant());
    } else {
        state.principals_changed(caller.tenant(), std::iter::once(model_id));
    }
}
