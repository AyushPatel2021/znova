//! The check that every record a write points to is readable. Reads join referenced and related
//! records in their own statement (`graph`).

use std::collections::HashSet;

use axum::http::StatusCode;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, ModelRef, Operation};
use zn_sql::Ident;
use zn_sql::query::{Cond, Listed, ListedTable, Select, Value};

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

// ── Action arguments: every `ref` argument in one statement (rule 17, #955) ──

/// One `ref` value [`listed`] checks: its target model, the id it names, and whether the row's
/// currency decimals are read with it (an action's currency argument, docs/decisions.md 7.20
/// part 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Named {
    pub target: ModelRef,
    pub id: i64,
    pub decimals: bool,
}

/// For each of `named`, in order: `None` when its record is missing or the caller cannot read it,
/// so the caller answers both alike and no decimals are seen; else `Some` of the row's decimals
/// when asked for (`None` when not asked for, or for a readable row whose decimals are empty). It
/// reads the declared decimals column, equal to the effective decimals until the decimals change
/// (#432), which must read them through `zn_sql::money::decimals`.
///
/// One statement for every value ([`zn_sql::Db::listed`]): a branch per target model under the
/// caller's read scope, its ids bound as one array, the currency model's branch reading the decimals
/// column too; none when no target is readable. The statement grows with the distinct target
/// models, never with the values: an action's arguments are its declared params (the request
/// names no other, `ZN-H407`), so its size is fixed by the manifest.
///
/// # Errors
/// Database errors; internal when decimals are asked of a model that is not the registry's
/// currency model (`zn check` refuses that, `ZN-E473`) or the registry declares no currency.
pub async fn listed(
    state: &AppState,
    caller: &Caller,
    named: &[Named],
) -> Result<Vec<Option<Option<i64>>>, ApiError> {
    let reg = state.registry();
    // Per target model, in first-seen order: its ids and whether its decimals are read; and the
    // group of each value.
    let mut groups: Vec<(ModelRef, Vec<i64>, bool)> = Vec::new();
    let mut group_of = Vec::with_capacity(named.len());
    for n in named {
        if let Some(g) = groups.iter().position(|(m, _, _)| *m == n.target) {
            groups[g].1.push(n.id);
            groups[g].2 |= n.decimals;
            group_of.push(g);
        } else {
            group_of.push(groups.len());
            groups.push((n.target, vec![n.id], n.decimals));
        }
    }
    let mut tables = Vec::with_capacity(groups.len());
    // The table each group reads, `None` for a model the caller has no right on.
    let mut table_of: Vec<Option<usize>> = Vec::with_capacity(groups.len());
    for (target, mut ids, decimals) in groups {
        let Some(scope) = related_scope(state, caller, target, Operation::Read)? else {
            table_of.push(None);
            continue;
        };
        let Some(m) = reg.get(target) else {
            return Err(ApiError::internal("model handle from another registry"));
        };
        let number = if decimals {
            Some(super::col(decimals_column(state, target)?)?)
        } else {
            None
        };
        ids.sort_unstable();
        ids.dedup();
        table_of.push(Some(tables.len()));
        tables.push(ListedTable {
            from: root(m)?,
            filter: scope.rows,
            ids,
            number,
        });
    }
    let rows = if tables.is_empty() {
        Vec::new()
    } else {
        state
            .db()
            .listed(&Listed {
                tenant: caller.tenant(),
                tables,
            })
            .await?
    };
    Ok(named
        .iter()
        .zip(group_of)
        .map(|(n, g)| {
            let table = table_of.get(g).copied().flatten()?;
            rows.iter()
                .find(|r| r.table == table && r.id == n.id)
                .map(|r| if n.decimals { r.number } else { None })
        })
        .collect())
}

/// The decimals column of `target`, which must be the registry's currency model.
fn decimals_column(state: &AppState, target: ModelRef) -> Result<&Ident, ApiError> {
    let reg = state.registry();
    let Some(currency) = reg.currency() else {
        return Err(ApiError::internal(
            "a money argument without the currency capability",
        ));
    };
    if currency.model != target {
        return Err(ApiError::internal(
            "a money argument's currency argument names another model than the currency model",
        ));
    }
    reg.get(currency.model)
        .and_then(|m| m.field(&currency.decimals))
        .and_then(Field::column)
        .ok_or_else(|| ApiError::internal("the currency's decimals field has no column"))
}
