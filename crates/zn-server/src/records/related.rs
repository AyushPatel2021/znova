//! `POST /models/{model}/records/{id}/related/{field}` with `{"fields"?, "limit"?, "after"?}`: one
//! page of one record's `ref_many` or `children` list, at any depth ("show more", `docs/decisions.md`
//! section 3 "No data caps"). The list reads as it does in the record (`ref_many` and `children`
//! without `fields` as ids with their `refs`, `children` with `fields` naming child fields as rows),
//! in its own order, and the answer is `{"records": [...], "refs": {...}, "next": <cursor> | null}`;
//! `after` takes the cursor `more` named for the record, or `next` of the page before.
//!
//! One statement (CLAUDE.md rule 17): the record by id under the caller's read scope with the one
//! list nested, the keyset condition inside the list's filter and the page as its cap. A record the
//! caller cannot read answers `404` like a missing one; a list into a model the caller cannot read
//! answers like a field that does not exist, as in the record itself. The page is cut to the answer
//! budget like every read (`page::fit`), keeping at least one row, and to the byte budget while it arrives
//! (`zn_sql::Db::read_list`): a page whose rows pass `ZN_ANSWER_BYTES` ends early with `next`, and a
//! first row over it alone is kept with its largest values left out (`null`, listed in the
//! `deferred` side table), so the next page always moves past it.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use zn_engine::compile::Compiler;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::Operation;
use zn_sql::DbError;
use zn_sql::query::{Cond, Select};

use super::fields::{Defaults, select};
use super::json::response;
use super::read::opt_after;
use super::{DEFAULT_LIMIT, body, graph, id_is, model, page, path_id, root, scope};
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::harden::json_body;
use crate::state::AppState;

/// `400 ZN-H407`: `name` is no related list of the model the caller may read.
fn not_a_list(model: &str, name: &str) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        code::UNKNOWN_FIELD,
        format!("{model:?} has no related list {name:?}"),
    )
    .fix("show more of a ref_many or children field; read other fields with the record")
}

/// `POST /models/{model}/records/{id}/related/{field}`.
pub async fn page(
    State(state): State<AppState>,
    caller: Caller,
    Path((model_id, id, field)): Path<(String, String, String)>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    // Access before anything about the field: a model the caller may not read answers like a missing
    // one, whatever field it names.
    let scope = scope(&state, &caller, model, Operation::Read, None)?;
    let id = path_id(&id)?;
    let json = json_body(&headers, bytes)?;
    let b = body::object(&json, &["fields", "limit", "after"])?;
    let reg = state.registry();
    let rights = reg.rights(model, &caller.roles);
    let listed = rights
        .model()
        .field(&field)
        .filter(|f| rights.read(f) == zn_engine::rights::Right::Yes || f.target.is_some())
        .filter(|f| {
            matches!(
                f.kind,
                FieldKind::RefMany { .. } | FieldKind::Children { .. }
            )
        });
    if listed.is_none() {
        return Err(not_a_list(&model.id, &field));
    }
    // The list itself, or its child rows with the fields named (pointers `/fields/<i>` as sent).
    let names: Vec<String> = match body::opt_names(b, "fields")? {
        None => vec![field.clone()],
        Some(subs) => subs.iter().map(|s| format!("{field}.{s}")).collect(),
    };
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let limit = body::opt_in(b, "limit", 1, u32::MAX)?
        .unwrap_or(DEFAULT_LIMIT)
        .min(state.reads().page_max);
    let after = opt_after(b)?;
    let sel = select(&rights, Some(&names), Defaults::Columns)?;
    let mut compiler = Compiler::new(reg, &caller.ctx);
    let parent = Select {
        tenant: caller.tenant(),
        from: root(model)?,
        columns: sel.columns.clone(),
        filter: Cond::And(vec![scope.rows.clone(), id_is(id)?]),
        order: vec![],
        limit: Some(1),
        offset: None,
    };
    let mut plan = graph::plan(reg, &caller, &mut compiler, model, &sel, parent, limit)?;
    if let Some(after) = after
        && plan.after_related(0, after, state.reads().cursor_max_bytes)?
        && let Some(keys) = plan.related_keys(0)
    {
        crate::relaxed::count_continued(&state, keys);
    }
    page::fit(&mut plan.read, state.db().answer_cells(), 1)?;
    let rows = match state.db().read_list(&plan.read).await {
        Ok(rows) => rows,
        Err(DbError::AnswerCells { asked, max }) => return Err(page::too_wide(asked, max)),
        Err(e) => return Err(ApiError::read(&e)),
    };
    let Some(body) = plan.list(rows)? else {
        return Err(ApiError::no_record(id));
    };
    Ok(response(StatusCode::OK, body))
}
