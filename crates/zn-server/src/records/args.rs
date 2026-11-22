//! An action's arguments (docs/decisions.md 2.2): the `args` object of the request, checked against
//! the declared params with the record write validators (values in the record API's JSON form), an
//! omitted one given its default or `null`, and passed to the logic as `params.args` in logic's JSON
//! form (2.1), every declared name present. A `ref` argument the caller cannot read answers not found.

use axum::http::StatusCode;
use serde_json::{Map, Value as Json};
use zn_engine::manifest::FieldKind;
use zn_engine::registry::Action;
use zn_sql::query::Value;

use super::body::escape;
use super::links;
use super::values::kind_from_json;
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::state::AppState;

/// `params.args` for `action` from the request's `args` (absent: none given).
///
/// # Errors
/// `ZN-H402` not an object, `ZN-H407` unknown argument, `ZN-H409` bad value, `ZN-H410` missing
/// required argument, `ZN-H406` a `ref` argument the caller cannot read.
pub async fn args(
    state: &AppState,
    caller: &Caller,
    action: &Action,
    given: Option<&Json>,
) -> Result<Json, ApiError> {
    let empty = Map::new();
    let given = match given {
        None | Some(Json::Null) => &empty,
        Some(Json::Object(map)) => map,
        Some(_) => {
            return Err(ApiError::shape(
                "/args",
                "args must be an object of argument names to values",
            ));
        }
    };
    if let Some(unknown) = given
        .keys()
        .find(|k| !action.params.iter().any(|p| &p.name == *k))
    {
        let names: Vec<&str> = action.params.iter().map(|p| p.name.as_str()).collect();
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            code::UNKNOWN_FIELD,
            format!("action {:?} has no argument {unknown:?}", action.name),
        )
        .at(format!("/args/{}", escape(unknown)))
        .fix(if names.is_empty() {
            "send no args".to_owned()
        } else {
            format!("use one of: {}", names.join(", "))
        }));
    }
    let mut out = Map::new();
    for p in &action.params {
        let at = format!("/args/{}", escape(&p.name));
        let json = given
            .get(&p.name)
            .or(p.default.as_ref())
            .unwrap_or(&Json::Null);
        let value = kind_from_json(&p.kind, &p.name, json, &at)?;
        if value.is_none() && p.required {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code::REQUIRED,
                format!("{:?} is required", p.name),
            )
            .at(at));
        }
        if let (FieldKind::Ref { .. }, Some(Value::Int(id)), Some(target)) =
            (&p.kind, &value, p.target)
            && !links::readable(state, caller, target, &[*id])
                .await?
                .contains(id)
        {
            return Err(ApiError::no_record(*id).at(at));
        }
        out.insert(
            p.name.clone(),
            zn_logic::json::to_json(&p.kind, value.as_ref()),
        );
    }
    Ok(Json::Object(out))
}
