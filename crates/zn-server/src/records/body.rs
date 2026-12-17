//! Reading request bodies with exact pointers: unknown keys are refused, so a typo is an error and
//! never a silently ignored option.

use axum::http::StatusCode;
use serde_json::{Map, Value as Json};
use zn_engine::manifest::OrderTerm;

use crate::error::{ApiError, code};

pub type Object = Map<String, Json>;

/// The body as an object holding only `allowed` keys.
///
/// # Errors
/// `400 ZN-H402` for another JSON type or an unknown key.
pub fn object<'a>(json: &'a Json, allowed: &[&str]) -> Result<&'a Object, ApiError> {
    let Some(map) = json.as_object() else {
        return Err(ApiError::shape("", "the body must be a JSON object"));
    };
    if let Some(key) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(
            ApiError::shape(format!("/{}", escape(key)), format!("unknown key {key:?}"))
                .fix(format!("use only: {}", allowed.join(", "))),
        );
    }
    Ok(map)
}

/// A key as one JSON pointer segment (RFC 6901: `~` is `~0`, `/` is `~1`).
#[must_use]
pub fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// An optional whole number in `0..=u32::MAX`.
///
/// # Errors
/// `400 ZN-H402` for anything else.
pub fn opt_u32(map: &Object, key: &str) -> Result<Option<u32>, ApiError> {
    match map.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| {
                ApiError::shape(format!("/{key}"), "expected a whole number of at least 0")
            }),
    }
}

/// An optional boolean, `false` when absent.
///
/// # Errors
/// `400 ZN-H402` for anything else.
pub fn opt_bool(map: &Object, key: &str) -> Result<bool, ApiError> {
    match map.get(key) {
        None | Some(Json::Null) => Ok(false),
        Some(Json::Bool(b)) => Ok(*b),
        Some(_) => Err(ApiError::shape(format!("/{key}"), "expected true or false")),
    }
}

/// An optional list of strings.
///
/// # Errors
/// `400 ZN-H402` for anything else.
pub fn opt_names<'a>(map: &'a Object, key: &str) -> Result<Option<Vec<&'a str>>, ApiError> {
    let Some(v) = map.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(items) = v.as_array() else {
        return Err(ApiError::shape(
            format!("/{key}"),
            "expected a list of field names",
        ));
    };
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            item.as_str()
                .ok_or_else(|| ApiError::shape(format!("/{key}/{i}"), "expected a field name"))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

/// `order`: a list of at most `max` (`ZN_ORDER_TERMS`) `{"field": name, "desc"?: bool}` terms.
///
/// # Errors
/// `400 ZN-H402` with the pointer of the first malformed term; `400 ZN-H412` at `/order` for more
/// than `max` terms, refused before any is read, never cut.
pub fn order(map: &Object, max: usize) -> Result<Vec<OrderTerm>, ApiError> {
    let Some(v) = map.get("order").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let Some(items) = v.as_array() else {
        return Err(ApiError::shape(
            "/order",
            "expected a list of {\"field\", \"desc\"} terms",
        ));
    };
    if items.len() > max {
        return Err(too_many("/order", max, "order terms").fix(
            "a field's later terms and every term after id cannot change the order: drop them",
        ));
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let at = format!("/order/{i}");
            let term = item.as_object().ok_or_else(|| {
                ApiError::shape(&at, "expected {\"field\": name, \"desc\": bool}")
            })?;
            if let Some(key) = term
                .keys()
                .find(|k| !matches!(k.as_str(), "field" | "desc"))
            {
                return Err(ApiError::shape(
                    format!("{at}/{}", escape(key)),
                    format!("unknown key {key:?}"),
                ));
            }
            let field = term
                .get("field")
                .and_then(Json::as_str)
                .ok_or_else(|| ApiError::shape(format!("{at}/field"), "expected a field name"))?;
            let desc = match term.get("desc") {
                None => false,
                Some(Json::Bool(b)) => *b,
                Some(_) => {
                    return Err(ApiError::shape(
                        format!("{at}/desc"),
                        "expected true or false",
                    ));
                }
            };
            Ok(OrderTerm {
                field: field.to_owned(),
                desc,
            })
        })
        .collect()
}

/// An optional whole number in `lo..=hi`: a bounded setting such as `limit` or `related_limit`,
/// refused outside its range, never cut to it (CLAUDE.md rule 18).
///
/// # Errors
/// `400 ZN-H402` at `/<key>` for anything else, the message naming the range.
pub fn opt_in(map: &Object, key: &str, lo: u32, hi: u32) -> Result<Option<u32>, ApiError> {
    match map.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| (lo..=hi).contains(n))
            .map(Some)
            .ok_or_else(|| {
                ApiError::shape(
                    format!("/{key}"),
                    format!("expected a whole number from {lo} to {hi}"),
                )
            }),
    }
}

/// `400 ZN-H412` at `pointer`: a list longer than its operator setting allows (`max` `what`).
pub fn too_many(pointer: &str, max: usize, what: &str) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        code::LIST_TOO_LONG,
        format!("at most {max} {what}"),
    )
    .at(pointer)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn pointer(r: Result<impl std::fmt::Debug, ApiError>) -> Option<String> {
        r.err().and_then(|e| e.pointer)
    }

    #[test]
    fn objects_refuse_unknown_keys() {
        let body = json!({"limit": 2, "fliter": {}});
        assert_eq!(
            pointer(object(&body, &["limit", "filter"])),
            Some("/fliter".into())
        );
        assert_eq!(
            pointer(object(&json!({"a/b~": 1}), &[])),
            Some("/a~1b~0".into())
        );
        assert_eq!(pointer(object(&json!([]), &[])), Some(String::new()));
        assert!(object(&json!({"limit": 2}), &["limit"]).is_ok());
    }

    #[test]
    fn scalars_and_lists_are_checked() {
        let m = json!({"n": 5, "neg": -1, "big": 5_000_000_000_u64, "b": true, "s": "x",
                       "names": ["a", "b"], "mixed": ["a", 1], "nul": null});
        let m = m.as_object().cloned().unwrap_or_default();
        assert_eq!(opt_u32(&m, "n").ok(), Some(Some(5)));
        assert_eq!(opt_u32(&m, "nul").ok(), Some(None));
        assert_eq!(opt_u32(&m, "none").ok(), Some(None));
        assert_eq!(pointer(opt_u32(&m, "neg")), Some("/neg".into()));
        assert_eq!(pointer(opt_u32(&m, "big")), Some("/big".into()));
        assert_eq!(opt_in(&m, "n", 1, 5).ok(), Some(Some(5)));
        assert_eq!(opt_in(&m, "n", 5, 9).ok(), Some(Some(5)));
        assert_eq!(opt_in(&m, "none", 1, 5).ok(), Some(None));
        assert_eq!(opt_in(&m, "nul", 1, 5).ok(), Some(None));
        for (key, lo, hi) in [
            ("n", 1, 4),
            ("n", 6, 9),
            ("neg", 0, 9),
            ("big", 0, u32::MAX),
            ("s", 0, 9),
        ] {
            let e = opt_in(&m, key, lo, hi).err();
            assert_eq!(
                e.map(|e| (e.code, e.pointer, e.message)),
                Some((
                    "ZN-H402",
                    Some(format!("/{key}")),
                    format!("expected a whole number from {lo} to {hi}")
                )),
                "{key}"
            );
        }
        assert_eq!(opt_bool(&m, "b").ok(), Some(true));
        assert_eq!(opt_bool(&m, "none").ok(), Some(false));
        assert_eq!(pointer(opt_bool(&m, "s")), Some("/s".into()));
        assert_eq!(opt_names(&m, "names").ok(), Some(Some(vec!["a", "b"])));
        assert_eq!(opt_names(&m, "nul").ok(), Some(None));
        assert_eq!(pointer(opt_names(&m, "mixed")), Some("/mixed/1".into()));
        assert_eq!(pointer(opt_names(&m, "s")), Some("/s".into()));
    }

    #[test]
    fn order_terms_parse_with_pointers() {
        let m = |v: Json| json!({"order": v}).as_object().cloned().unwrap_or_default();
        let terms = order(
            &m(json!([{"field": "name"}, {"field": "id", "desc": true}])),
            2,
        );
        assert_eq!(
            terms.ok(),
            Some(vec![
                OrderTerm {
                    field: "name".into(),
                    desc: false
                },
                OrderTerm {
                    field: "id".into(),
                    desc: true
                }
            ])
        );
        assert_eq!(order(&Object::new(), 4).ok(), Some(vec![]));
        assert_eq!(pointer(order(&m(json!("name")), 4)), Some("/order".into()));
        assert_eq!(
            pointer(order(&m(json!(["name"])), 4)),
            Some("/order/0".into())
        );
        assert_eq!(
            pointer(order(&m(json!([{"field": 1}])), 4)),
            Some("/order/0/field".into())
        );
        assert_eq!(
            pointer(order(&m(json!([{"field": "a", "desc": 1}])), 4)),
            Some("/order/0/desc".into())
        );
        assert_eq!(
            pointer(order(&m(json!([{"field": "a", "dir": "up"}])), 4)),
            Some("/order/0/dir".into())
        );
    }

    #[test]
    fn order_terms_stop_at_the_setting() {
        let m = |n: usize| {
            let terms: Vec<Json> = (0..n).map(|_| json!({"field": "name"})).collect();
            json!({"order": terms})
                .as_object()
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(order(&m(32), 32).map(|t| t.len()).ok(), Some(32));
        let e = order(&m(33), 32).err();
        assert_eq!(
            e.as_ref()
                .map(|e| (e.code, e.pointer.as_deref(), e.message.as_str())),
            Some((
                code::LIST_TOO_LONG,
                Some("/order"),
                "at most 32 order terms"
            ))
        );
        assert_eq!(e.map(|e| e.status), Some(StatusCode::BAD_REQUEST));
        // Refused on the count alone, before a malformed term is read.
        let mut long = m(2);
        if let Some(Json::Array(items)) = long.get_mut("order") {
            items.push(json!("name"));
        }
        assert_eq!(
            order(&long, 2).err().map(|e| e.code),
            Some(code::LIST_TOO_LONG)
        );
    }
}
