//! `POST /models/{model}/group`: grouped measures under the caller's read scope.
//!
//! ```text
//! {"filter"?, "group_by": ["state"], "measures"?: [{"agg": "sum", "field": "weight"}], "limit"?}
//! -> {"groups": [{"key": ["draft"], "values": ["12"]}, ...]}
//! ```
//!
//! `key` follows `group_by` and `values` follows `measures` (default: one `count`). Groups come back
//! ordered by their keys, nulls last. Grouping on, or counting, a `ref` needs read access to every
//! record it can point at (`ZN-H421`, `Compiler::sees_every_target_of`), so no group or count reveals
//! ids out of reach.
//!
//! The answer budget: a group answer holds at most `limit` groups of `group_by` keys and measure
//! values ([`cells`]), so at most [`MAX_CELLS`] (10,000 x 16 = 160,000), within
//! [`MAX_ANSWER_CELLS`] (a constant assertion fails the build if `MAX_LIMIT` or `MAX_TERMS` grows
//! past it); it has no nested fields. A `limit` above 10,000 is refused (`400 ZN-H402` at `/limit`),
//! never cut.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Value as Json, json};
use zn_engine::compile::Compiler;
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, Model, Operation};
use zn_sql::query::{Agg, Aggregate, Col, MAX_ANSWER_CELLS};
use zn_sql::render::MAX_LIMIT;

use super::values::to_json;
use super::{DEFAULT_LIMIT, body, col, model, root, scope};
use crate::caller::Caller;
use crate::error::{ApiError, code, json as respond};
use crate::harden::json_body;
use crate::state::AppState;

/// Most group-by fields and most measures one request may ask for.
const MAX_TERMS: usize = 8;
/// Most values one group answer can hold: [`MAX_LIMIT`] groups of [`MAX_TERMS`] keys and
/// [`MAX_TERMS`] values.
pub const MAX_CELLS: u64 = cells(MAX_LIMIT, MAX_TERMS, MAX_TERMS);
const _: () = assert!(
    MAX_CELLS <= MAX_ANSWER_CELLS,
    "a group answer must fit the budget"
);

fn unusable(pointer: String, message: String) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, code::UNKNOWN_FIELD, message).at(pointer)
}

/// A readable stored column field of `model` named at `pointer`.
fn column_field<'a>(model: &'a Model, json: &Json, pointer: &str) -> Result<&'a Field, ApiError> {
    let Some(name) = json.as_str() else {
        return Err(ApiError::shape(pointer, "expected a field name"));
    };
    match model.field(name) {
        Some(f) if !f.secret && f.column().is_some() => Ok(f),
        _ => Err(unusable(
            pointer.to_owned(),
            format!("{:?} has no readable stored field {name:?}", model.id),
        )),
    }
}

/// Whether `agg` applies to the field's kind.
fn applies(agg: Agg, kind: &FieldKind) -> bool {
    let numeric = matches!(
        kind,
        FieldKind::Int | FieldKind::Decimal { .. } | FieldKind::Money { .. }
    );
    match agg {
        Agg::Count => true,
        Agg::Sum | Agg::Avg => numeric,
        Agg::Min | Agg::Max => numeric || matches!(kind, FieldKind::Date | FieldKind::Datetime),
    }
}

/// A measure, with the field it reads when it names one.
type Measure<'a> = (Agg, Option<Col>, Option<&'a Field>);

fn measure<'a>(model: &'a Model, json: &Json, at: &str) -> Result<Measure<'a>, ApiError> {
    let Some(m) = json.as_object() else {
        return Err(ApiError::shape(
            at,
            "expected {\"agg\": ..., \"field\": ...}",
        ));
    };
    if let Some(key) = m.keys().find(|k| !matches!(k.as_str(), "agg" | "field")) {
        return Err(ApiError::shape(
            format!("{at}/{}", body::escape(key)),
            format!("unknown key {key:?}"),
        ));
    }
    let agg = match m.get("agg").and_then(Json::as_str) {
        Some("count") => Agg::Count,
        Some("sum") => Agg::Sum,
        Some("avg") => Agg::Avg,
        Some("min") => Agg::Min,
        Some("max") => Agg::Max,
        _ => {
            return Err(ApiError::shape(
                format!("{at}/agg"),
                "expected count, sum, avg, min or max",
            ));
        }
    };
    let Some(field) = m.get("field").filter(|f| !f.is_null()) else {
        return match agg {
            Agg::Count => Ok((Agg::Count, None, None)),
            _ => Err(ApiError::shape(
                format!("{at}/field"),
                "this measure needs a field",
            )),
        };
    };
    let pointer = format!("{at}/field");
    let f = column_field(model, field, &pointer)?;
    if !applies(agg, &f.kind) {
        return Err(
            unusable(pointer, format!("{:?} cannot be measured that way", f.name))
                .fix("sum and avg take numbers; min and max also dates"),
        );
    }
    let Some(c) = f.column() else {
        return Err(ApiError::internal("checked column vanished"));
    };
    Ok((agg, Some(col(c)?), Some(f)))
}

fn list<'a>(b: &'a body::Object, key: &str, required: bool) -> Result<&'a [Json], ApiError> {
    match b.get(key) {
        None | Some(Json::Null) if !required => Ok(&[]),
        Some(Json::Array(items)) if items.len() <= MAX_TERMS => Ok(items),
        Some(Json::Array(_)) => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            code::LIST_TOO_LONG,
            format!("at most {MAX_TERMS} entries"),
        )
        .at(format!("/{key}"))),
        _ => Err(ApiError::shape(format!("/{key}"), "expected a list")),
    }
}

/// `POST /models/{model}/group`.
pub async fn group(
    State(state): State<AppState>,
    caller: Caller,
    Path(model_id): Path<String>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let model = model(&state, &model_id)?;
    let json = json_body(&headers, bytes)?;
    let b = body::object(&json, &["filter", "group_by", "measures", "limit"])?;
    let scope = scope(&state, &caller, model, Operation::Read, b.get("filter"))?;
    let mut compiler = Compiler::new(state.registry(), &caller.ctx);
    let mut sees_all = |f: &Field, at: &str, verb: &str| {
        if !matches!(f.kind, FieldKind::Ref { .. }) || compiler.sees_every_target_of(&scope, f) {
            return Ok(());
        }
        let target = f
            .target
            .and_then(|t| state.registry().get(t))
            .map_or("its target", |m| m.id.as_str());
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            code::HIDDEN_TARGETS,
            format!("{verb} {:?} needs read access to every {target}", f.name),
        )
        .at(at.to_owned())
        .fix("filter on it instead, or use another field"))
    };
    let mut group_by = Vec::new();
    for (i, g) in list(b, "group_by", true)?.iter().enumerate() {
        let at = format!("/group_by/{i}");
        let f = column_field(model, g, &at)?;
        if matches!(f.kind, FieldKind::Json | FieldKind::File { .. }) {
            return Err(unusable(at, format!("cannot group by {:?}", f.name)));
        }
        sees_all(f, &at, "group by")?;
        if let Some(c) = f.column() {
            group_by.push(col(c)?);
        }
    }
    let mut measures = Vec::new();
    for (i, m) in list(b, "measures", false)?.iter().enumerate() {
        let at = format!("/measures/{i}");
        let (agg, column, field) = measure(model, m, &at)?;
        if let Some(f) = field {
            sees_all(f, &format!("{at}/field"), "count")?;
        }
        measures.push((agg, column));
    }
    if measures.is_empty() {
        measures.push((Agg::Count, None));
    }
    let width = group_by.len();
    let rows = state
        .db()
        .aggregate(&Aggregate {
            tenant: caller.tenant(),
            from: root(model)?,
            group_by,
            measures,
            filter: scope.rows,
            limit: Some(body::opt_in(b, "limit", 0, MAX_LIMIT)?.unwrap_or(DEFAULT_LIMIT)),
        })
        .await?;
    let groups: Vec<Json> = rows
        .into_iter()
        .map(|row| {
            let mut values: Vec<Json> = row.into_iter().map(to_json).collect();
            let rest = values.split_off(width.min(values.len()));
            json!({ "key": values, "values": rest })
        })
        .collect();
    Ok(respond(StatusCode::OK, &json!({ "groups": groups })))
}

/// Values a group answer can hold: `limit` groups, each its `group_by` keys and `measures` values.
const fn cells(limit: u32, group_by: usize, measures: usize) -> u64 {
    limit as u64 * (group_by + measures) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_answer_is_groups_times_terms_within_the_budget() {
        assert_eq!(cells(80, 1, 1), 160);
        assert_eq!(cells(0, 8, 8), 0);
        assert_eq!(MAX_CELLS, 160_000);
    }

    #[test]
    fn measures_apply_by_kind() {
        let date = FieldKind::Date;
        let int = FieldKind::Int;
        let text = FieldKind::Text;
        assert!(applies(Agg::Sum, &int) && applies(Agg::Avg, &int));
        assert!(!applies(Agg::Sum, &date) && applies(Agg::Max, &date) && applies(Agg::Min, &date));
        assert!(!applies(Agg::Min, &text) && applies(Agg::Count, &text));
    }
}
