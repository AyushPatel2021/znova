//! Related records: `ref_many` links and `children`, read per record and cut to the related rows the
//! caller may read; `ref` columns cleared where they name a record the caller cannot read; and the
//! check that every record a write points to is readable.

use std::collections::{HashMap, HashSet};

use axum::http::StatusCode;
use zn_engine::manifest::FieldKind;
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{Field, ModelRef, Operation, Storage};
use zn_sql::query::{Cond, Dir, OrderBy, Select, TableRef, Value};
use zn_sql::{Ident, Row};

use super::{col, id_in, ident, related_scope, root, sys};
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::state::AppState;

fn int(v: Option<&Option<Value>>) -> Option<i64> {
    match v {
        Some(Some(Value::Int(i))) => Some(*i),
        _ => None,
    }
}

fn target_of(field: &Field) -> Result<ModelRef, ApiError> {
    field
        .target
        .ok_or_else(|| ApiError::internal(&format!("{} has no target", field.name)))
}

/// The ids among `ids` of `model` rows the caller may read; empty when it may read none.
///
/// # Errors
/// Database errors.
pub async fn readable(
    state: &AppState,
    caller: &Caller,
    model: ModelRef,
    ids: &[i64],
) -> Result<HashSet<i64>, ApiError> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let Some(scope) = related_scope(state, caller, model, Operation::Read)? else {
        return Ok(HashSet::new());
    };
    let Some(m) = state.registry().get(model) else {
        return Err(ApiError::internal("model handle from another registry"));
    };
    let rows = state
        .db()
        .select(&Select {
            tenant: caller.tenant(),
            from: root(m)?,
            columns: vec![sys("id")?],
            filter: Cond::And(vec![scope.rows, id_in(sys("id")?, ids)]),
            order: vec![],
            limit: None,
            offset: None,
        })
        .await?;
    Ok(rows.iter().filter_map(|r| int(r.first())).collect())
}

/// Ascending order on `column` of the root table.
fn asc(column: &Ident) -> Result<OrderBy, ApiError> {
    Ok(OrderBy {
        col: col(column)?,
        dir: Dir::Asc,
        nulls_first: false,
    })
}

/// `(source, target)` pairs of a `ref_many` field for `ids`, in target order.
async fn links(
    state: &AppState,
    caller: &Caller,
    table: &Ident,
    ids: &[i64],
) -> Result<Vec<(i64, i64)>, ApiError> {
    let (source, target) = (ident(LINK_SOURCE)?, ident(LINK_TARGET)?);
    let rows = state
        .db()
        .select(&Select {
            tenant: caller.tenant(),
            from: TableRef {
                table: table.clone(),
                alias: ident(zn_engine::compile::ROOT_ALIAS)?,
            },
            columns: vec![col(&source)?, col(&target)?],
            filter: id_in(col(&source)?, ids),
            order: vec![asc(&source)?, asc(&target)?],
            limit: None,
            offset: None,
        })
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((int(r.first())?, int(r.get(1))?)))
        .collect())
}

/// The related ids of each record in `ids` for a `ref_many` or `children` field, only those the
/// caller may read.
///
/// # Errors
/// Database errors.
pub async fn load(
    state: &AppState,
    caller: &Caller,
    field: &Field,
    ids: &[i64],
) -> Result<HashMap<i64, Vec<i64>>, ApiError> {
    let mut out: HashMap<i64, Vec<i64>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let target = target_of(field)?;
    match (&field.storage, &field.kind) {
        (Storage::Link(table), _) => {
            let pairs = links(state, caller, table, ids).await?;
            let targets: Vec<i64> = pairs
                .iter()
                .map(|p| p.1)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            let visible = readable(state, caller, target, &targets).await?;
            for (source, t) in pairs {
                if visible.contains(&t) {
                    out.entry(source).or_default().push(t);
                }
            }
        }
        (_, FieldKind::Children { inverse, .. }) => {
            let Some(scope) = related_scope(state, caller, target, Operation::Read)? else {
                return Ok(out);
            };
            let Some(m) = state.registry().get(target) else {
                return Err(ApiError::internal("model handle from another registry"));
            };
            let Some(column) = m.field(inverse).and_then(|f| f.column()) else {
                return Err(ApiError::internal(&format!(
                    "{} has no inverse column",
                    field.name
                )));
            };
            let rows: Vec<Row> = state
                .db()
                .select(&Select {
                    tenant: caller.tenant(),
                    from: root(m)?,
                    columns: vec![sys("id")?, col(column)?],
                    filter: Cond::And(vec![scope.rows, id_in(col(column)?, ids)]),
                    order: vec![asc(&ident("id")?)?],
                    limit: None,
                    offset: None,
                })
                .await?;
            for r in &rows {
                if let (Some(child), Some(parent)) = (int(r.first()), int(r.get(1))) {
                    out.entry(parent).or_default().push(child);
                }
            }
        }
        _ => {
            return Err(ApiError::internal(&format!(
                "{} is not related",
                field.name
            )));
        }
    }
    Ok(out)
}

/// Every id a write points to, with the pointer of the value that names it.
pub struct Refs<'a> {
    pub field: &'a Field,
    pub pointer: String,
    pub ids: Vec<i64>,
    /// For a `ref_many` list: where each of `ids` stands in the list as sent, which may repeat ids
    /// (`ids` holds each once), so an error points at the entry the caller wrote.
    pub positions: Vec<usize>,
}

/// Fails with `422 ZN-H411` at the first value naming a record the caller cannot read, so a write
/// can neither point at nor probe for records out of reach.
///
/// # Errors
/// `ZN-H411`, database errors.
pub async fn check(state: &AppState, caller: &Caller, refs: &[Refs<'_>]) -> Result<(), ApiError> {
    for r in refs {
        let visible = readable(state, caller, target_of(r.field)?, &r.ids).await?;
        if let Some(missing) = r.ids.iter().position(|id| !visible.contains(id)) {
            let pointer = if matches!(r.field.kind, FieldKind::RefMany { .. }) {
                let at = r.positions.get(missing).copied().unwrap_or(missing);
                format!("{}/{at}", r.pointer)
            } else {
                r.pointer.clone()
            };
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code::NO_REFERENCE,
                format!(
                    "record {} referenced by {:?} is not found",
                    r.ids[missing], r.field.name
                ),
            )
            .at(pointer));
        }
    }
    Ok(())
}

/// Clears, in column `index` of every row, the ids of `target` records the caller cannot read: a
/// `ref` names a record only to callers who may read it, so ids out of reach are never disclosed.
///
/// # Errors
/// Database errors.
pub async fn hide(
    state: &AppState,
    caller: &Caller,
    target: ModelRef,
    index: usize,
    rows: &mut [Row],
) -> Result<(), ApiError> {
    let ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| int(r.get(index)))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let visible = readable(state, caller, target, &ids).await?;
    for row in rows {
        if let Some(cell) = row.get_mut(index)
            && int(Some(cell)).is_some_and(|id| !visible.contains(&id))
        {
            *cell = None;
        }
    }
    Ok(())
}
