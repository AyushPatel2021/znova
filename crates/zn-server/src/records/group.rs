//! `POST /models/{model}/group`: grouped measures under the caller's read scope.
//!
//! ```text
//! {"filter"?, "group_by": ["state"], "measures"?: [{"agg": "sum", "field": "weight"}], "limit"?,
//!  "after"?}
//! -> {"groups": [{"key": ["draft"], "values": ["12"]}, ...], "next": <cursor> | null}
//! ```
//!
//! `key` follows `group_by` and `values` follows `measures` (default: one `count`). Groups come back
//! ordered by their keys, nulls last. Grouping on, or counting, a `ref` needs read access to every
//! record it can point at (`ZN-H421`, `Compiler::sees_every_target_of`), so no group or count reveals
//! ids out of reach.
//!
//! Groups are pages like every read (`docs/decisions.md` section 3 "No data caps"): a page holds at
//! most `limit` groups (a larger `limit` than `ZN_PAGE_MAX` gets that many) of `group_by` keys and
//! measure values ([`cells`]), cut to the answer budget (`ZN_ANSWER_CELLS`); a full page carries
//! `next`, the keyset cursor after its last group's keys, which `after` continues (one statement,
//! the keys' order is the groups' own). The groups arrive within the answer's byte budget
//! (`ZN_ANSWER_BYTES`, `zn_sql::Db::groups`): a page whose groups pass it ends early and carries
//! `next` too. Nothing is cut without `next`. The answer is written once, into the body
//! (`records/json.rs`).

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::Value as Json;
use zn_engine::compile::Compiler;
use zn_engine::compile::group::{self, Ungroupable};
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, Operation};
use zn_engine::rights::{FieldRights, Right};
use zn_sql::keyset;
use zn_sql::query::{Agg, Aggregate, Col, Cond, Dir, OrderBy};

use super::cursor::Keys;
use super::grouped::Grouping;
use super::json::{Body, First, Out, response};
use super::read::opt_after;
use super::{DEFAULT_LIMIT, body, col, model, root, scope};
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::harden::json_body;
use crate::state::AppState;

fn unusable(pointer: String, message: String) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, code::UNKNOWN_FIELD, message).at(pointer)
}

/// A stored column field of `rights`' model the caller reads, named at `pointer`.
fn column_field<'a>(
    rights: &FieldRights<'a, '_>,
    json: &Json,
    pointer: &str,
) -> Result<&'a Field, ApiError> {
    let Some(name) = json.as_str() else {
        return Err(ApiError::shape(pointer, "expected a field name"));
    };
    match rights.field(name) {
        Some(f) if f.column().is_some() => Ok(f),
        _ => Err(unusable(
            pointer.to_owned(),
            format!(
                "{:?} has no readable stored field {name:?}",
                rights.model().id
            ),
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

fn measure<'a>(
    rights: &FieldRights<'a, '_>,
    json: &Json,
    at: &str,
) -> Result<Measure<'a>, ApiError> {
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
    let f = column_field(rights, field, &pointer)?;
    sensitive(f, "measure", &pointer)?;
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

/// The list at `key` of at most `max` entries (`ZN_GROUP_TERMS`), refused above it, never cut.
fn list<'a>(
    b: &'a body::Object,
    key: &str,
    required: bool,
    max: usize,
) -> Result<&'a [Json], ApiError> {
    match b.get(key) {
        None | Some(Json::Null) if !required => Ok(&[]),
        Some(Json::Array(items)) if items.len() <= max => Ok(items),
        Some(Json::Array(_)) => {
            Err(
                body::too_many(&format!("/{key}"), max, &format!("{key} entries"))
                    .fix("ask for fewer; the operator sets the most with ZN_GROUP_TERMS"),
            )
        }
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
    let b = body::object(&json, BODY_KEYS)?;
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
    let max = state.reads().group_terms;
    let rights = state.registry().rights(model, &caller.roles);
    let mut group_by = Vec::new();
    for (i, g) in list(b, "group_by", true, max)?.iter().enumerate() {
        let at = format!("/group_by/{i}");
        let f = group_field(&rights, g, &at)?;
        sees_all(f, &at, "group by")?;
        if let Some(c) = f.column() {
            group_by.push(col(c)?);
        }
    }
    let mut measures = Vec::new();
    for (i, m) in list(b, "measures", false, max)?.iter().enumerate() {
        let at = format!("/measures/{i}");
        let (agg, column, field) = measure(&rights, m, &at)?;
        if let Some(f) = field {
            sees_all(f, &format!("{at}/field"), "count")?;
        }
        measures.push((agg, column));
    }
    // Each group with its first records (#602): measures exactly as asked, the count apart.
    if let Some(records) = b.get("records").filter(|r| !r.is_null()) {
        let grouping = Grouping::new(scope, group_by, measures);
        return super::grouped::records(&state, &caller, model, b, grouping, records).await;
    }
    if measures.is_empty() {
        measures.push((Agg::Count, None));
    }
    let width = group_by.len();
    let order = key_order(&group_by);
    let keys = Keys::of(model, None, &mut group_by.clone(), &order)?;
    let mut filter = scope.rows;
    if let Some(after) = opt_after(b)?
        && let Some(values) = keys.spec.decode(after, state.reads().cursor_max_bytes)?
    {
        filter = Cond::And(vec![filter, keyset(&order, &values, &keys.nullable)]);
        crate::relaxed::count_continued(&state, &keys);
    }
    let asked = body::opt_u32(b, "limit")?
        .unwrap_or(DEFAULT_LIMIT)
        .min(state.reads().page_max);
    let limit = page_of(asked, width + measures.len(), state.db().answer_cells());
    let found = state
        .db()
        .groups(&Aggregate {
            tenant: caller.tenant(),
            from: root(model)?,
            group_by,
            measures,
            filter,
            limit: Some(limit),
            masks: Vec::new(),
        })
        .await
        .map_err(|e| ApiError::read(&e))?;
    let full = limit > 0 && usize::try_from(limit).ok() == Some(found.rows.len());
    let next = match found
        .rows
        .last()
        .filter(|_| width > 0 && (full || found.cut))
    {
        Some(row) => Some(keys.after(row)?),
        None => None,
    };
    Ok(response(
        StatusCode::OK,
        written(
            &found.rows,
            width,
            next.as_deref(),
            found.bytes,
            found.memory,
        ),
    ))
}

/// `{"groups": [{"key": [...], "values": [...]}, ...], "next": <cursor> | null}` in one pass, each
/// row's first `width` values its key.
fn written(
    rows: &[zn_sql::Row],
    width: usize,
    next: Option<&str>,
    size: u64,
    memory: zn_sql::db::Memory,
) -> Body {
    let mut out = Out::for_size(size);
    out.raw("{\"groups\":[");
    let mut groups = First::new();
    for row in rows {
        out.next(&mut groups);
        let (key, values) = row.split_at(width.min(row.len()));
        for (name, part) in [("{\"key\":[", key), ("],\"values\":[", values)] {
            out.raw(name);
            let mut first = First::new();
            for v in part {
                out.next(&mut first);
                out.value(v.as_ref());
            }
        }
        out.raw("]}");
    }
    out.raw("],\"next\":");
    match next {
        Some(cursor) => out.string(cursor),
        None => out.raw("null"),
    }
    out.raw("}");
    out.body(size, memory)
}

/// Values a group answer can hold: `limit` groups, each its `group_by` keys and `measures` values.
fn cells(limit: u32, terms: usize) -> u64 {
    u64::from(limit).saturating_mul(u64::try_from(terms).unwrap_or(u64::MAX))
}

/// The groups of one page: `asked`, cut so `terms` values a group fit `max` (at least one group).
fn page_of(asked: u32, terms: usize, max: u64) -> u32 {
    if cells(asked, terms) <= max {
        return asked;
    }
    let per = u64::try_from(terms).unwrap_or(u64::MAX).max(1);
    u32::try_from(max / per)
        .unwrap_or(asked)
        .clamp(1, asked.max(1))
}

/// `400 ZN-H687` for grouping or measuring a sensitive field (decisions 7.11): a sealed value has
/// no groups and no measures, a count of one included.
fn sensitive(f: &Field, verb: &str, pointer: &str) -> Result<(), ApiError> {
    zn_engine::compile::sensitive_unusable(f, verb, pointer)
        .map_err(|e| ApiError::compile(&[e], ""))
}

/// A field of `model` a grouping may use, by the rule `zn check` applies to a view's default
/// grouping too (`zn_engine::compile::group::term`, docs/decisions.md 4.2 part 11.5): unknown,
/// unreadable or without a column is `ZN-H407`, sensitive is `ZN-H687`, `json` and `file` are `ZN-H407`
/// too.
fn group_field<'a>(
    rights: &FieldRights<'a, '_>,
    json: &Json,
    pointer: &str,
) -> Result<&'a Field, ApiError> {
    let Some(name) = json.as_str() else {
        return Err(ApiError::shape(pointer, "expected a field name"));
    };
    match group::term(rights.model(), name, |f| rights.read(f) == Right::Yes) {
        Ok(f) => Ok(f),
        Err(Ungroupable::Unreadable) => Err(unusable(
            pointer.to_owned(),
            format!(
                "{:?} has no readable stored field {name:?}",
                rights.model().id
            ),
        )),
        Err(Ungroupable::Sensitive(f)) => Err(ApiError::compile(
            &[zn_engine::compile::sensitive_refused(
                f, "group by", pointer,
            )],
            "",
        )),
        Err(Ungroupable::Kind(f)) => Err(unusable(
            pointer.to_owned(),
            format!("cannot group by {:?}", f.name),
        )),
    }
}

/// The keys a group request's body may hold.
const BODY_KEYS: &[&str] = &[
    "filter", "group_by", "measures", "limit", "after", "records",
];

/// The order groups come back in, by their keys ascending with nulls last: the keyset order of
/// the pages.
fn key_order(group_by: &[Col]) -> Vec<OrderBy> {
    group_by
        .iter()
        .map(|c| OrderBy {
            col: c.clone(),
            dir: Dir::Asc,
            nulls_first: false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_page_is_cut_to_the_budget_never_refused() {
        assert_eq!(cells(80, 2), 160);
        assert_eq!(cells(0, 16), 0);
        // 10,000 groups of 16 terms fit the default budget; of a smaller budget, as many as fit.
        assert_eq!(page_of(10_000, 16, 250_000), 10_000);
        assert_eq!(page_of(10_000, 16, 1_000), 62);
        assert_eq!(page_of(10_000, 16, 160_000), 10_000);
        assert_eq!(page_of(10_000, 16, 159_999), 9_999);
        // Always at least one group; an empty page stays empty.
        assert_eq!(page_of(10, 16, 1), 1);
        assert_eq!(page_of(0, 16, 1), 0);
    }

    #[test]
    fn groups_are_written_as_the_tree_wrote_them() {
        use zn_sql::query::Value;
        let rows = vec![
            vec![Some(Value::Text("draft".into())), Some(Value::Int(3))],
            vec![None, Some(Value::Decimal("1.50".into()))],
        ];
        let body = written(&rows, 1, Some("abc"), 4096, zn_sql::db::Memory::default());
        let tree = serde_json::json!({
            "groups": [
                {"key": ["draft"], "values": [3]},
                {"key": [null], "values": ["1.50"]},
            ],
            "next": "abc",
        });
        assert_eq!(body.bytes, tree.to_string().into_bytes());
        let empty = written(&[], 0, None, 4096, zn_sql::db::Memory::default());
        assert_eq!(empty.bytes, br#"{"groups":[],"next":null}"#.to_vec());
        // No group_by: every value is a measure.
        let total = written(
            &[vec![Some(Value::Int(9))]],
            0,
            None,
            4096,
            zn_sql::db::Memory::default(),
        );
        assert_eq!(
            total.bytes,
            br#"{"groups":[{"key":[],"values":[9]}],"next":null}"#.to_vec()
        );
    }

    #[test]
    fn group_lists_stop_at_their_setting() {
        let b = serde_json::json!({"group_by": ["a", "b"], "measures": []});
        let b = b.as_object().cloned().unwrap_or_default();
        assert_eq!(
            list(&b, "group_by", true, 2).map(<[Json]>::len).ok(),
            Some(2)
        );
        let e = list(&b, "group_by", true, 1).err();
        assert_eq!(
            e.map(|e| (e.status, e.code, e.pointer, e.message)),
            Some((
                StatusCode::BAD_REQUEST,
                code::LIST_TOO_LONG,
                Some("/group_by".to_owned()),
                "at most 1 group_by entries".to_owned()
            ))
        );
        assert_eq!(
            list(&b, "measures", false, 1).map(<[Json]>::len).ok(),
            Some(0)
        );
        assert_eq!(list(&b, "none", false, 1).map(<[Json]>::len).ok(), Some(0));
        assert_eq!(
            list(&b, "none", true, 1).err().map(|e| e.code),
            Some(code::BAD_SHAPE)
        );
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
