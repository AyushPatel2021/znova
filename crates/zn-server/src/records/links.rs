//! The check that every record a write points to is readable. Reads join referenced and related
//! records in their own statement (`graph`).

use std::collections::HashSet;

use axum::http::StatusCode;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, ModelRef, Operation};
use zn_sql::query::{Cond, Select, Value};

use super::{id_in, related_scope, root, sys};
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

/// Every id a write points to, with the pointer of the value that names it.
pub struct Refs<'a> {
    pub field: &'a Field,
    pub pointer: String,
    pub ids: Vec<i64>,
    /// For a `ref_many` list: where each of `ids` stands in the list as sent, which may repeat ids
    /// (`ids` holds each once), so an error points at the entry the caller wrote.
    pub positions: Vec<usize>,
}

/// Fails with `422 ZN-H411` at the first value of `refs` (in their order) naming a record the caller
/// cannot read, so a write can neither point at nor probe for records out of reach. One statement
/// per target model, over every id the write names of it (a delta's `add` and `remove` together, a
/// parent's and all its new children's values), whatever the number of values or records.
///
/// # Errors
/// `ZN-H411`, database errors.
pub async fn check(state: &AppState, caller: &Caller, refs: &[&Refs<'_>]) -> Result<(), ApiError> {
    let mut by_target: Vec<(ModelRef, Vec<i64>)> = Vec::new();
    for r in refs {
        let target = target_of(r.field)?;
        match by_target.iter_mut().find(|(m, _)| *m == target) {
            Some((_, ids)) => ids.extend(&r.ids),
            None => by_target.push((target, r.ids.clone())),
        }
    }
    let mut seen: Vec<(ModelRef, HashSet<i64>)> = Vec::with_capacity(by_target.len());
    for (target, mut ids) in by_target {
        ids.sort_unstable();
        ids.dedup();
        seen.push((target, readable(state, caller, target, &ids).await?));
    }
    for r in refs {
        let target = target_of(r.field)?;
        let visible = seen
            .iter()
            .find(|(m, _)| *m == target)
            .map(|(_, v)| v)
            .ok_or_else(|| ApiError::internal("a reference's target was not checked"))?;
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

/// The decimals of currency `id` when the caller may read it, through [`readable`]'s one statement
/// with the decimals column as one more column (docs/decisions.md 7.20 part 4, an action's money
/// argument): `None` when the record is missing or unreadable, so the caller answers exactly as for
/// any reference out of reach and no decimals are seen; `Some(None)` for a readable row whose
/// decimals are empty. It reads the declared decimals column, equal to the effective decimals until
/// the decimals change (#432), which must read them through `zn_sql::money::decimals`.
///
/// # Errors
/// Database errors; internal when the registry declares no currency.
pub async fn readable_decimals(
    state: &AppState,
    caller: &Caller,
    id: i64,
) -> Result<Option<Option<i64>>, ApiError> {
    let reg = state.registry();
    let Some(currency) = reg.currency() else {
        return Err(ApiError::internal(
            "a money argument without the currency capability",
        ));
    };
    let Some(m) = reg.get(currency.model) else {
        return Err(ApiError::internal("model handle from another registry"));
    };
    let decimals = m
        .field(&currency.decimals)
        .and_then(Field::column)
        .ok_or_else(|| ApiError::internal("the currency's decimals field has no column"))?;
    let Some(scope) = related_scope(state, caller, currency.model, Operation::Read)? else {
        return Ok(None);
    };
    let rows = state
        .db()
        .select(&Select {
            tenant: caller.tenant(),
            from: root(m)?,
            columns: vec![sys("id")?, super::col(decimals)?],
            filter: Cond::And(vec![scope.rows, id_in(sys("id")?, &[id])]),
            order: vec![],
            limit: None,
            offset: None,
        })
        .await?;
    Ok(rows
        .iter()
        .find(|r| int(r.first()) == Some(id))
        .map(|r| int(r.get(1))))
}
