//! The `records` part of `POST /models/{model}/group`: each group with its first records, in one
//! statement (docs/decisions.md 4.2 part 3, "The grouped records read").
//!
//! ```text
//! {"filter"?, "group_by": ["state"], "measures"?, "limit"?, "after"?,
//!  "records": {"fields": ["name", "owner"], "order"?: [{"field": "seq"}], "limit": 20}}
//! -> {"groups": [{"count": 57, "key": ["open"], "next": <cursor> | null, "records": [...],
//!                 "values": [...]}, ...],
//!     "next": <cursor> | null, "refs": {...}}
//! ```
//!
//! `records` goes through search's own code (the fields, the order, the joins and the read scope),
//! so every field rule of search holds; a related list (`children`, `ref_many`) is not read with the
//! groups (`400 ZN-H407`). `count` is each group's exact count and `values` follows `measures`
//! exactly (none by default here). A group's `next` is a search cursor: `POST .../search` with the
//! same filter and the group's key condition (`field = key`, or not set for the null group), the
//! same `order` and that cursor as `after` continues its records. The page's `next` continues the
//! groups as the group route does.
//!
//! Limits (CLAUDE.md rule 18): at most `ZN_PAGE_MAX` groups and `ZN_RELATED_PAGE_MAX` records a
//! group (a larger `limit` gets that many), cut to the answer's cells before the statement
//! ([`super::page::fit_grouped`]: fewer records a group first, each cut group carrying `next`, then
//! fewer groups with the page's `next`) and streamed within its bytes (`zn_sql::Db::grouped`): a
//! page ends at a whole group. Nothing is cut without a `next`.

use axum::http::StatusCode;
use axum::response::Response;
use serde_json::Value as Json;
use zn_engine::compile::{Compiler, Scope};
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Model, ModelRef};
use zn_sql::DbError;
use zn_sql::db::Sent;
use zn_sql::keyset;
use zn_sql::query::{
    Agg, Aggregate, Col, Cond, Dir, GroupedRead, KeyPath, OrderBy, Seek, Select, Walk,
};

use super::cursor::Keys;
use super::fields::{Defaults, Selection, select};
use super::json::response;
use super::read::opt_after;
use super::{DEFAULT_LIMIT, body, graph, ident, page, root};
use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::state::AppState;

/// The alias of the records each group reads (the root alias is the group page's).
const RECORDS_ALIAS: &str = "g1";

/// What the group route has read and checked before it hands the `records` part over.
pub struct Grouping {
    /// The rows the groups count: the caller's read scope and filter.
    pub scope: Scope,
    /// The group terms' columns at the root alias, in `group_by` order.
    pub group_by: Vec<Col>,
    /// The measures as asked, without the count every group carries first.
    pub measures: Vec<(Agg, Option<Col>)>,
}

impl Grouping {
    #[must_use]
    pub fn new(scope: Scope, group_by: Vec<Col>, measures: Vec<(Agg, Option<Col>)>) -> Self {
        Self {
            scope,
            group_by,
            measures,
        }
    }
}

/// What `records` asks for.
struct Records<'b> {
    fields: Vec<&'b str>,
    order: Vec<zn_engine::manifest::OrderTerm>,
    /// Records a group, at most `ZN_RELATED_PAGE_MAX`.
    cap: u32,
}

/// `e` with its pointer placed under `/records`.
fn under(mut e: ApiError) -> ApiError {
    e.pointer = Some(format!("/records{}", e.pointer.as_deref().unwrap_or("")));
    e
}

/// The `records` object: `fields` (required), `order` (at most `order_terms`), `limit` (at least
/// 1, more than `related_max` gets that many).
fn parse(json: &Json, order_terms: usize, related_max: u32) -> Result<Records<'_>, ApiError> {
    let r = body::object(json, &["fields", "order", "limit"]).map_err(under)?;
    let fields = body::opt_names(r, "fields")
        .map_err(under)?
        .ok_or_else(|| ApiError::shape("/records/fields", "expected a list of field names"))?;
    let order = body::order(r, order_terms).map_err(under)?;
    let limit = body::opt_u32(r, "limit")
        .map_err(under)?
        .filter(|&n| n >= 1)
        .ok_or_else(|| {
            ApiError::shape("/records/limit", "expected a whole number of at least 1")
                .fix("say how many records each group shows")
        })?;
    Ok(Records {
        fields,
        order,
        cap: limit.min(related_max),
    })
}

/// `400 ZN-H407` at `/records/fields/<i>` for the first related list `sel` holds: a grouped read
/// lists none yet.
fn no_related(sel: &Selection<'_>, fields: &[&str]) -> Result<(), ApiError> {
    let Some(related) = sel.related.first() else {
        return Ok(());
    };
    let name = related.field.name.as_str();
    let i = fields
        .iter()
        .position(|f| f.split_once('.').map_or(*f, |(head, _)| head) == name)
        .unwrap_or(0);
    Err(ApiError::new(
        StatusCode::BAD_REQUEST,
        code::UNKNOWN_FIELD,
        format!("{name:?} is a related list, which a grouped read does not list"),
    )
    .at(format!("/records/fields/{i}"))
    .fix("read the related rows with a search of each record, or leave the field out"))
}

/// `filter` and, after a cursor, the groups past the keys `values` of the page before (each key
/// column nullable as `nullable` says).
fn past(
    filter: &Cond,
    order: &[OrderBy],
    values: Option<&[Option<zn_sql::query::Value>]>,
    nullable: &[bool],
) -> Cond {
    match values {
        Some(v) => Cond::And(vec![filter.clone(), keyset(order, v, nullable)]),
        None => filter.clone(),
    }
}

/// The `ref` terms among `group_by` (columns of `model`): their column and target, in order.
fn key_refs(model: &Model, group_by: &[Col]) -> Vec<(Col, ModelRef)> {
    group_by
        .iter()
        .filter_map(|c| {
            let f = model
                .fields()
                .iter()
                .find(|f| f.column() == Some(&c.column))?;
            match (&f.kind, f.target) {
                (FieldKind::Ref { .. }, Some(target)) => Some((c.clone(), target)),
                _ => None,
            }
        })
        .collect()
}

/// `group_by`, each column nullable as `nullable` says.
fn key_cols(group_by: &[Col], nullable: &[bool]) -> Vec<(Col, bool)> {
    group_by
        .iter()
        .cloned()
        .zip(nullable.iter().copied())
        .collect()
}

/// The group route with `records`: one statement for the groups, their counts and measures, and
/// each group's first records.
///
/// # Errors
/// As the group route and search: `400` for the body (`ZN-H402`, `ZN-H407`, `ZN-H412`, `ZN-H457`,
/// `ZN-H687`), `422 ZN-H450` when one group with one record could hold more values than one answer
/// may, and the database's errors.
pub async fn records(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    b: &body::Object,
    grouping: Grouping,
    json: &Json,
) -> Result<Response, ApiError> {
    let reads = state.reads();
    let asked = parse(json, reads.order_terms, reads.related_max)?;
    let reg = state.registry();
    let rights = reg.rights(model, &caller.roles);
    let sel = select(&rights, Some(&asked.fields), Defaults::Columns).map_err(under)?;
    no_related(&sel, &asked.fields)?;
    let mut compiler = Compiler::new(reg, &caller.ctx);
    let order = compiler
        .order(&grouping.scope, &asked.order)
        .map_err(|e| ApiError::compile(&e, "/records/order"))?;
    let path = key_path(model, &grouping.group_by, &order, reads.group_scan_rows);
    let rows = grouping.scope.rows;
    let root_select = Select {
        tenant: caller.tenant(),
        from: root(model)?,
        columns: sel.columns.clone(),
        filter: rows.clone(),
        order,
        limit: Some(asked.cap),
        offset: None,
    };
    let plan = graph::plan(reg, caller, &mut compiler, model, &sel, root_select, 0)?;
    let refs = key_refs(model, &grouping.group_by);
    let (key_joins, targets): (Vec<_>, Vec<_>) =
        graph::key_refs(reg, caller, &mut compiler, &refs)?
            .into_iter()
            .unzip();
    let groups = Page::of(model, &grouping.group_by, b, reads.cursor_max_bytes)?;
    let mut measures = Vec::with_capacity(grouping.measures.len() + 1);
    measures.push((Agg::Count, None));
    measures.extend(grouping.measures);
    let asked_groups = body::opt_u32(b, "limit")?
        .unwrap_or(DEFAULT_LIMIT)
        .min(reads.page_max);
    let keys = key_cols(&grouping.group_by, &groups.keys.nullable);
    let mut read = GroupedRead {
        groups: Aggregate {
            tenant: caller.tenant(),
            from: root(model)?,
            group_by: grouping.group_by.clone(),
            measures,
            filter: rows.clone(),
            limit: Some(asked_groups),
            // The groups and their records hide the same values: both take the plan's masks.
            masks: plan.read.masks.clone(),
        },
        key_refs: key_joins,
        records: plan.group_records(&ident(RECORDS_ALIAS)?, &keys, &rows, asked.cap, path)?,
    };
    // Before the keysets: the fit reads the limits and widths only, so the trusted copy keeps it.
    page::fit_grouped(&mut read, state.db().answer_cells())?;
    let paged = (!grouping.group_by.is_empty()).then(|| read.groups.limit.unwrap_or(0));
    let found = groups.send(state, read, &rows).await?;
    let body = plan.write_group(found, &targets, &groups.keys, paged)?;
    Ok(response(StatusCode::OK, body))
}

/// The group page: its keys' cursor spec and the keys of the page before.
struct Page {
    /// The group terms, ascending with nulls last: the keyset order of the pages.
    order: Vec<OrderBy>,
    keys: Keys,
    /// The keys `after` names; `None` from the first group.
    after: Option<Vec<Option<zn_sql::query::Value>>>,
}

impl Page {
    /// The page of groups by `group_by` of `model`, after the body's `after`.
    fn of(
        model: &Model,
        group_by: &[Col],
        b: &body::Object,
        max_bytes: usize,
    ) -> Result<Self, ApiError> {
        let order: Vec<OrderBy> = group_by
            .iter()
            .map(|c| OrderBy {
                col: c.clone(),
                dir: Dir::Asc,
                nulls_first: false,
            })
            .collect();
        let keys = Keys::of(model, None, &mut group_by.to_vec(), &order)?;
        let after = match opt_after(b)? {
            Some(cursor) => keys.spec.decode(cursor, max_bytes)?,
            None => None,
        };
        Ok(Self { order, keys, after })
    }

    /// Sends `read` (fit, without the page's keyset) with the keyset after the page before. A key
    /// on a required field fails closed (gated as nullable, in the records' branches and the page's
    /// keyset) unless a fresh relaxed-column view says its column holds no null (docs/decisions.md
    /// section 3 "A field made optional during a rolling deploy"): then the read trusting it goes
    /// out while the view holds.
    async fn send(
        &self,
        state: &AppState,
        mut read: GroupedRead,
        rows: &Cond,
    ) -> Result<zn_sql::db::GroupedRows, ApiError> {
        let view = state.relaxed();
        let relaxable = self.keys.trusting(&view);
        let open = match (&relaxable, view.trust()) {
            (Some(nullable), Some(trust)) => {
                let mut open = read.clone();
                for ((_, null), &trusted) in open.records.keys.iter_mut().zip(nullable) {
                    *null = trusted;
                }
                open.groups.filter = past(rows, &self.order, self.after.as_deref(), nullable);
                Some((open, trust))
            }
            _ => None,
        };
        read.groups.filter = past(
            rows,
            &self.order,
            self.after.as_deref(),
            &self.keys.nullable,
        );
        let found = if let Some((open, trust)) = open {
            state
                .db()
                .grouped_trusting(&open, &read, trust)
                .await
                .map(|(rows, sent)| {
                    state.relaxed_pages().count(sent);
                    rows
                })
        } else {
            if relaxable.is_some() {
                // No fresh view: the closed page, counted (rule 20).
                state.relaxed_pages().count(Sent::Closed);
            }
            state.db().grouped(&read).await
        };
        match found {
            Ok(found) => Ok(found),
            // `fit_grouped` keeps every read within the bound; should one slip past, it is the
            // same answer.
            Err(DbError::AnswerCells { asked, max }) => Err(page::too_wide(asked, max)),
            Err(e) => Err(ApiError::read(&e)),
        }
    }
}

// ── The key path of the records (docs/decisions.md section 5, *A view's grouping*, #841) ──

/// How the groups' records are read: a lateral per group when an index the planner builds on
/// `model` leads with the group terms' columns ([`Model::groups_by_index`]); otherwise the groups
/// of at most `scan_rows` records by one partitioned scan for the page (`ZN_GROUP_SCAN_ROWS`) and
/// the larger ones walked along the records' `order` when an index the planner builds holds all of
/// it ([`Model::held`], #881), else by a lateral each, only past an eighth of the page's records
/// (the rest by the scan, #891).
fn key_path(model: &Model, group_by: &[Col], order: &[OrderBy], scan_rows: u32) -> KeyPath {
    let columns: Vec<zn_sql::Ident> = group_by.iter().map(|c| c.column.clone()).collect();
    if model.groups_by_index(&columns) {
        return KeyPath::Index;
    }
    let walk = match order.first() {
        Some(first) if model.held(order) == order.len() => Walk::Order {
            seek: seek(model, &first.col.column),
        },
        _ => Walk::Laterals,
    };
    KeyPath::Scan {
        rows: scan_rows,
        walk,
    }
}

// ── The walk's seek (docs/decisions.md section 5, *An unindexed grouping*, #881) ──

/// The aggregate a walk's seek takes over `column` of `model`, by its field's kind: `min`/`max`
/// for every kind Postgres orders with them, `bool_and`/`bool_or` for a `bool`, none for a kind
/// without either. `id` is no field: a number. Every kind is named, so a new one fails to compile
/// until it is mapped.
fn seek(model: &Model, column: &zn_sql::Ident) -> Seek {
    let Some(field) = model.fields().iter().find(|f| f.column() == Some(column)) else {
        return Seek::Extreme;
    };
    match &field.kind {
        FieldKind::Bool => Seek::Bool,
        FieldKind::String { .. }
        | FieldKind::Text
        | FieldKind::RichText
        | FieldKind::Email
        | FieldKind::Phone
        | FieldKind::Url
        | FieldKind::Int
        | FieldKind::Decimal { .. }
        | FieldKind::Money { .. }
        | FieldKind::Date
        | FieldKind::Datetime
        | FieldKind::Enum { .. }
        | FieldKind::Ref { .. } => Seek::Extreme,
        FieldKind::RefMany { .. }
        | FieldKind::Children { .. }
        | FieldKind::Json
        | FieldKind::File { .. } => Seek::None,
    }
}

#[cfg(test)]
mod tests;
