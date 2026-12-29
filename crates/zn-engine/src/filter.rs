//! The filter AST: the single condition language for views, record rules, the API, UI conditions and
//! AI queries. JSON grammar (`spec/filter-ast.schema.json`):
//!
//! ```text
//! filter    = {"and": [filter, ...]} | {"or": [filter, ...]} | {"not": filter} | window | condition
//! window    = {"window": {"start": path, "end"?: path, "from": string, "to": string}}
//! condition = [path, op, value]
//! path      = "field" | "ref_field.field" ...      (dotted through references)
//! op        = "=" "!=" "<" "<=" ">" ">=" "in" "not_in" "contains" "icontains" "starts_with"
//! value     = null | bool | number | string | [value, ...] | {"$ctx": key} | {"$date": expr}
//! ```
//!
//! `{"and": []}` is true and `{"or": []}` is false. `["f", "=", null]` tests for no value and
//! `["f", "!=", null]` for a value. Placeholders are data, never code. A window holds the records
//! whose span (`start` to `end`, or `start` alone) meets the half-open range `[from, to)`
//! (docs/decisions.md 4.2 part 3, #603).

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value as Json};

#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    And(Vec<Filter>),
    Or(Vec<Filter>),
    Not(Box<Filter>),
    Cond(Condition),
    /// A record's span meets a range (boxed, so `Filter` keeps its size).
    Window(Box<Window>),
}

/// `{"window": {"start", "end"?, "from", "to"}}`: the records whose span, from `start` to `end`
/// (or `start` alone when `end` is absent), meets the half-open range `[from, to)`. The parts are
/// plain strings here; the compiler checks the fields and the bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub start: String,
    pub end: Option<String>,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub path: String,
    pub op: Op,
    pub value: FilterValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    NotIn,
    /// Substring, case-sensitive. The engine escapes wildcards in the value.
    Contains,
    /// Substring, case-insensitive.
    IContains,
    StartsWith,
}

impl Op {
    pub const ALL: [Op; 11] = [
        Op::Eq,
        Op::Ne,
        Op::Lt,
        Op::Le,
        Op::Gt,
        Op::Ge,
        Op::In,
        Op::NotIn,
        Op::Contains,
        Op::IContains,
        Op::StartsWith,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Eq => "=",
            Op::Ne => "!=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::In => "in",
            Op::NotIn => "not_in",
            Op::Contains => "contains",
            Op::IContains => "icontains",
            Op::StartsWith => "starts_with",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Op> {
        Op::ALL.into_iter().find(|op| op.as_str() == s)
    }
}

/// Context values resolved per request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtxKey {
    User,
    Company,
    Companies,
    Tenant,
}

impl CtxKey {
    const ALL: [CtxKey; 4] = [
        CtxKey::User,
        CtxKey::Company,
        CtxKey::Companies,
        CtxKey::Tenant,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            CtxKey::User => "user",
            CtxKey::Company => "company",
            CtxKey::Companies => "companies",
            CtxKey::Tenant => "tenant",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum FilterValue {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    List(Vec<FilterValue>),
    Ctx(CtxKey),
    /// Relative date such as `today`, `today-30d`, `today+1m`; validated by the engine.
    Date(String),
}

/// Where in a filter parsing failed, as a JSON pointer (`/and/1/2`), and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterError {
    pub pointer: String,
    pub message: String,
}

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let at = if self.pointer.is_empty() {
            "/"
        } else {
            &self.pointer
        };
        write!(f, "filter at {at}: {}", self.message)
    }
}

impl std::error::Error for FilterError {}

fn err(pointer: &str, message: impl Into<String>) -> FilterError {
    FilterError {
        pointer: pointer.to_owned(),
        message: message.into(),
    }
}

impl Filter {
    /// Parse the JSON form. Errors carry a JSON pointer to the offending node.
    ///
    /// # Errors
    /// Any node that does not match the grammar in the module docs.
    pub fn from_json(json: &Json) -> Result<Filter, FilterError> {
        parse_filter(json, "")
    }

    #[must_use]
    pub fn to_json(&self) -> Json {
        match self {
            Filter::And(items) => obj(
                "and",
                Json::Array(items.iter().map(Filter::to_json).collect()),
            ),
            Filter::Or(items) => obj(
                "or",
                Json::Array(items.iter().map(Filter::to_json).collect()),
            ),
            Filter::Not(inner) => obj("not", inner.to_json()),
            Filter::Cond(c) => Json::Array(vec![
                Json::String(c.path.clone()),
                Json::String(c.op.as_str().to_owned()),
                c.value.to_json(),
            ]),
            Filter::Window(w) => obj("window", w.to_json()),
        }
    }
}

fn obj(key: &str, value: Json) -> Json {
    let mut map = Map::new();
    map.insert(key.to_owned(), value);
    Json::Object(map)
}

fn parse_filter(json: &Json, at: &str) -> Result<Filter, FilterError> {
    match json {
        Json::Object(map) => {
            let mut keys = map.keys();
            let (Some(key), None) = (keys.next(), keys.next()) else {
                return Err(err(
                    at,
                    "a group must have exactly one key: \"and\", \"or\", \"not\" or \"window\"",
                ));
            };
            let inner = &map[key];
            let here = format!("{at}/{key}");
            match key.as_str() {
                "and" | "or" => {
                    let Json::Array(items) = inner else {
                        return Err(err(&here, format!("\"{key}\" takes a list of filters")));
                    };
                    let parsed = items
                        .iter()
                        .enumerate()
                        .map(|(i, item)| parse_filter(item, &format!("{here}/{i}")))
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(if key == "and" {
                        Filter::And(parsed)
                    } else {
                        Filter::Or(parsed)
                    })
                }
                "not" => Ok(Filter::Not(Box::new(parse_filter(inner, &here)?))),
                "window" => Ok(Filter::Window(Box::new(parse_window(inner, &here)?))),
                other => Err(err(
                    at,
                    format!("unknown group {other:?}; use \"and\", \"or\", \"not\" or \"window\""),
                )),
            }
        }
        Json::Array(parts) => parse_condition(parts, at).map(Filter::Cond),
        _ => Err(err(
            at,
            "expected a group object or a [path, op, value] condition",
        )),
    }
}

fn parse_condition(parts: &[Json], at: &str) -> Result<Condition, FilterError> {
    let [path, op, value] = parts else {
        return Err(err(
            at,
            format!(
                "a condition is [path, op, value]; got {} items",
                parts.len()
            ),
        ));
    };
    let Json::String(path) = path else {
        return Err(err(
            &format!("{at}/0"),
            "path must be a string like \"stage.name\"",
        ));
    };
    if path.is_empty() || path.split('.').any(str::is_empty) {
        return Err(err(&format!("{at}/0"), format!("malformed path {path:?}")));
    }
    let op_at = format!("{at}/1");
    let Json::String(op_str) = op else {
        return Err(err(&op_at, "operator must be a string"));
    };
    let op = Op::parse(op_str).ok_or_else(|| {
        let valid: Vec<&str> = Op::ALL.iter().map(|o| o.as_str()).collect();
        err(
            &op_at,
            format!("unknown operator {op_str:?}; valid: {}", valid.join(" ")),
        )
    })?;
    let value = parse_value(value, &format!("{at}/2"), true)?;
    match (op, &value) {
        (Op::In | Op::NotIn, FilterValue::List(_) | FilterValue::Ctx(CtxKey::Companies)) => {}
        (Op::In | Op::NotIn, _) => {
            return Err(err(
                &format!("{at}/2"),
                format!("\"{op_str}\" needs a list"),
            ));
        }
        (_, FilterValue::List(_)) => {
            return Err(err(
                &format!("{at}/2"),
                format!("a list is only valid with \"in\" or \"not_in\", not \"{op_str}\""),
            ));
        }
        (Op::Eq | Op::Ne, _)
        | (
            _,
            FilterValue::Number(_)
            | FilterValue::String(_)
            | FilterValue::Date(_)
            | FilterValue::Ctx(_),
        ) => {}
        (_, FilterValue::Null | FilterValue::Bool(_)) => {
            return Err(err(
                &format!("{at}/2"),
                format!("\"{op_str}\" cannot compare with null or a boolean"),
            ));
        }
    }
    Ok(Condition {
        path: path.clone(),
        op,
        value,
    })
}

fn parse_value(json: &Json, at: &str, allow_list: bool) -> Result<FilterValue, FilterError> {
    Ok(match json {
        Json::Null => FilterValue::Null,
        Json::Bool(b) => FilterValue::Bool(*b),
        Json::Number(n) => FilterValue::Number(n.clone()),
        Json::String(s) => FilterValue::String(s.clone()),
        Json::Array(items) if allow_list => FilterValue::List(
            items
                .iter()
                .enumerate()
                .map(|(i, v)| parse_value(v, &format!("{at}/{i}"), false))
                .collect::<Result<_, _>>()?,
        ),
        Json::Array(_) => return Err(err(at, "lists cannot be nested")),
        Json::Object(map) => parse_placeholder(map, at)?,
    })
}

fn parse_placeholder(map: &Map<String, Json>, at: &str) -> Result<FilterValue, FilterError> {
    match (map.len(), map.get("$ctx"), map.get("$date")) {
        (1, Some(Json::String(key)), None) => CtxKey::ALL
            .into_iter()
            .find(|k| k.as_str() == key)
            .map(FilterValue::Ctx)
            .ok_or_else(|| {
                err(
                    at,
                    format!("unknown $ctx {key:?}; valid: user company companies tenant"),
                )
            }),
        (1, None, Some(Json::String(expr))) => Ok(FilterValue::Date(expr.clone())),
        _ => Err(err(
            at,
            "a placeholder is {\"$ctx\": \"user\"} or {\"$date\": \"today-30d\"}",
        )),
    }
}

impl FilterValue {
    #[must_use]
    pub fn to_json(&self) -> Json {
        match self {
            FilterValue::Null => Json::Null,
            FilterValue::Bool(b) => Json::Bool(*b),
            FilterValue::Number(n) => Json::Number(n.clone()),
            FilterValue::String(s) => Json::String(s.clone()),
            FilterValue::List(items) => {
                Json::Array(items.iter().map(FilterValue::to_json).collect())
            }
            FilterValue::Ctx(k) => obj("$ctx", Json::String(k.as_str().to_owned())),
            FilterValue::Date(expr) => obj("$date", Json::String(expr.clone())),
        }
    }
}

// ── the window node | docs/decisions.md 4.2 part 3, #603 ──

/// The keys a window takes, in their JSON order.
const WINDOW_KEYS: [&str; 4] = ["start", "end", "from", "to"];

/// `{"start", "end"?, "from", "to"}` at `at` (the `/window` pointer): an object of strings only,
/// `start` and `end` paths, no other key.
fn parse_window(json: &Json, at: &str) -> Result<Window, FilterError> {
    let Json::Object(map) = json else {
        return Err(err(
            at,
            "a window is {\"start\", \"end\"?, \"from\", \"to\"}",
        ));
    };
    if let Some(other) = map.keys().find(|k| !WINDOW_KEYS.contains(&k.as_str())) {
        return Err(err(
            at,
            format!("unknown window key {other:?}; a window takes start, end, from and to"),
        ));
    }
    let part = |key: &str| -> Result<Option<String>, FilterError> {
        match map.get(key) {
            None => Ok(None),
            Some(Json::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(err(
                &format!("{at}/{key}"),
                format!("{key:?} must be a string"),
            )),
        }
    };
    let required = |key: &str| -> Result<String, FilterError> {
        part(key)?.ok_or_else(|| err(at, format!("a window needs {key:?}")))
    };
    let path = |key: &str, p: String| -> Result<String, FilterError> {
        if p.is_empty() || p.split('.').any(str::is_empty) {
            return Err(err(&format!("{at}/{key}"), format!("malformed path {p:?}")));
        }
        Ok(p)
    };
    let start = path("start", required("start")?)?;
    let end = part("end")?.map(|e| path("end", e)).transpose()?;
    let from = required("from")?;
    let to = required("to")?;
    Ok(Window {
        start,
        end,
        from,
        to,
    })
}

impl Window {
    /// The JSON form inside `{"window": ...}`, `end` left out when absent.
    #[must_use]
    pub fn to_json(&self) -> Json {
        let mut map = Map::new();
        map.insert("start".to_owned(), Json::String(self.start.clone()));
        if let Some(end) = &self.end {
            map.insert("end".to_owned(), Json::String(end.clone()));
        }
        map.insert("from".to_owned(), Json::String(self.from.clone()));
        map.insert("to".to_owned(), Json::String(self.to.clone()));
        Json::Object(map)
    }
}

impl Serialize for Filter {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Filter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let json = Json::deserialize(deserializer)?;
        Filter::from_json(&json).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips() {
        let src = json!({"and": [
            ["state", "in", ["new", "won"]],
            {"or": [["stage.name", "icontains", "proposal"], ["fee", ">=", 1000]]},
            {"not": ["owner", "=", {"$ctx": "user"}]},
            ["closed_on", ">=", {"$date": "today-30d"}],
            ["customer", "=", null]
        ]});
        let parsed = Filter::from_json(&src).expect("valid filter");
        assert_eq!(parsed.to_json(), src);
    }

    #[test]
    fn errors_point_at_the_node() {
        let cases = [
            (json!({"and": [["a", "=", 1], ["b", "~", 2]]}), "/and/1/1"),
            (json!({"and": [], "or": []}), "/"),
            (json!(["a", "in", 3]), "/2"),
            (json!(["a", "<", null]), "/2"),
            (json!(["a", "=", [1]]), "/2"),
            (json!({"not": ["a..b", "=", 1]}), "/not/0"),
            (json!(["a", "=", {"$ctx": "root"}]), "/2"),
            (json!("a = 1"), "/"),
            (
                json!({"window": {"start": "s", "from": "2026-01-01"}}),
                "/window",
            ),
            (
                json!({"window": {"start": "s", "from": "a", "to": "b", "at": "c"}}),
                "/window",
            ),
            (
                json!({"and": [{"window": {"start": "a..b", "from": "a", "to": "b"}}]}),
                "/and/0/window/start",
            ),
            (
                json!({"window": {"start": "s", "end": "", "from": "a", "to": "b"}}),
                "/window/end",
            ),
            (
                json!({"window": {"start": "s", "from": 1, "to": "b"}}),
                "/window/from",
            ),
            (json!({"window": ["s", "a", "b"]}), "/window"),
            (
                json!({"window": {"start": "s", "from": "a", "to": "b"}, "and": []}),
                "/",
            ),
        ];
        for (src, pointer) in cases {
            let e = Filter::from_json(&src).expect_err("must fail");
            assert_eq!(
                if e.pointer.is_empty() {
                    "/"
                } else {
                    &e.pointer
                },
                pointer,
                "{src}: {e}"
            );
        }
    }

    #[test]
    fn a_window_round_trips_with_and_without_its_end() {
        for src in [
            json!({"window": {"start": "starts_on", "from": "2026-01-01", "to": "2026-02-01"}}),
            json!({"not": {"window": {
                "start": "starts_at", "end": "ends_at",
                "from": "2026-01-01T00:00:00Z", "to": "2026-01-08T00:00:00Z"
            }}}),
        ] {
            let parsed = Filter::from_json(&src).expect("valid window");
            assert_eq!(parsed.to_json(), src);
        }
        let parsed = Filter::from_json(&json!({"window": {
            "to": "b", "end": "e", "from": "a", "start": "s"
        }}))
        .expect("any key order");
        assert_eq!(
            parsed,
            Filter::Window(Box::new(Window {
                start: "s".into(),
                end: Some("e".into()),
                from: "a".into(),
                to: "b".into(),
            }))
        );
    }

    #[test]
    fn a_boxed_window_keeps_the_filter_its_size() {
        // The filter as it was before the window: a boxed window adds no width to every node.
        #[allow(dead_code, reason = "only its size is read")]
        enum Before {
            And(Vec<Filter>),
            Or(Vec<Filter>),
            Not(Box<Filter>),
            Cond(Condition),
        }
        assert_eq!(std::mem::size_of::<Filter>(), std::mem::size_of::<Before>());
    }
}
