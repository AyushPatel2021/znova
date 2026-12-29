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
/// required argument, `ZN-H406` a `ref` argument the caller cannot read, `ZN-H870` a money argument
/// with a digit past its currency argument's decimals, `ZN-H411` its currency without decimals.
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
    let mut values: Vec<Option<Value>> = Vec::with_capacity(action.params.len());
    let mut decimals: Vec<(&str, Option<i64>)> = Vec::new();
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
        {
            if names_currency(action, &p.name) {
                let Some(d) = links::readable_decimals(state, caller, *id).await? else {
                    return Err(ApiError::no_record(*id).at(at));
                };
                decimals.push((&p.name, d));
            } else if !links::readable(state, caller, target, &[*id])
                .await?
                .contains(id)
            {
                return Err(ApiError::no_record(*id).at(at));
            }
        }
        values.push(value);
    }
    let mut out = Map::new();
    for (p, value) in action.params.iter().zip(values) {
        let value = match (&p.kind, value) {
            (FieldKind::Money { currency }, Some(Value::Decimal(v))) => {
                let d = decimals
                    .iter()
                    .find(|(n, _)| n == currency)
                    .and_then(|(_, d)| *d);
                Some(Value::Decimal(fitted(&p.name, &v, d)?))
            }
            (_, value) => value,
        };
        out.insert(
            p.name.clone(),
            zn_logic::json::to_json(&p.kind, value.as_ref()),
        );
    }
    Ok(Json::Object(out))
}

// ── Money arguments | Refs #430 ──

/// Whether a money argument of `action` names `param` as its currency, so its readable statement
/// also reads the currency's decimals.
fn names_currency(action: &Action, param: &str) -> bool {
    action
        .params
        .iter()
        .any(|q| matches!(&q.kind, FieldKind::Money { currency } if currency == param))
}

/// The money argument `name`'s value `v` fitted to `decimals`, those its currency argument's
/// readable statement returned (`None`: no currency argument, or a currency without decimals), with
/// [`zn_logic::money::fit`], the check `zn_money_fit` makes on a write.
///
/// # Errors
/// `422 ZN-H870` a non-zero digit past the decimals, `422 ZN-H411` no decimals to fit to, internal
/// for decimals outside 0 to 18 (the write check refuses them, `ZN-H872`).
fn fitted(name: &str, v: &str, decimals: Option<i64>) -> Result<String, ApiError> {
    let at = format!("/args/{}", escape(name));
    let Some(d) = decimals else {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            code::NO_REFERENCE,
            format!("{name:?} has no currency with decimals to keep"),
        )
        .at(at));
    };
    let value: zn_logic::decimal::Dec = v
        .parse()
        .map_err(|_| ApiError::internal(&format!("argument {name:?} is not a decimal")))?;
    match zn_logic::money::fit(&value, d) {
        Ok(fit) => Ok(fit.to_string()),
        Err(zn_logic::money::Unfit::Digits) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            code::MONEY_FIT,
            format!("{name:?} has more decimals than its currency keeps"),
        )
        .at(at)),
        Err(zn_logic::money::Unfit::Decimals) => Err(ApiError::internal(&format!(
            "the currency of argument {name:?} keeps decimals outside 0 to 18"
        ))),
    }
}
