//! The generic record API: search, read, count, group, create, update and delete on every model, all
//! through `Compiler::scope` with the caller's roles (`docs/decisions.md` section 7). A model or record
//! the caller may not touch looks exactly like one that does not exist.
//!
//! ```text
//! POST   /api/v1/models/{model}/search        {filter?, order?, fields?, limit?, offset?, count?,
//!                                              related_limit?, after?}
//! POST   /api/v1/models/{model}/read          {ids, fields?, related_limit?, after?}
//! POST   /api/v1/models/{model}/count         {filter?, exact?}
//! POST   /api/v1/models/{model}/group         {filter?, group_by, measures?, limit?, after?}
//! POST   /api/v1/models/{model}/records       {values}
//! GET    /api/v1/models/{model}/records/{id}[?related_limit=n]
//! PATCH  /api/v1/models/{model}/records/{id}  {version, values}
//! DELETE /api/v1/models/{model}/records/{id}
//! POST   /api/v1/models/{model}/records/{id}/password  {password}
//! POST   /api/v1/models/{model}/actions/{name}         {ids?, args?}
//! POST   /api/v1/models/{model}/records/{id}/related/{field}  {fields?, limit?, after?}
//! POST   /api/v1/audit/search                 {kind?, actor?, subject?, from?, to?, limit?,
//!                                              after?, count?}
//! POST   /api/v1/audit/count                  {kind?, actor?, subject?, from?, to?, exact?}
//! ```
//!
//! No route refuses or cuts data for its size (`docs/decisions.md` section 3 "No data caps"): reads
//! answer pages with a `next` cursor, related lists name their continuation in `more`, and one list
//! pages on its own through `.../related/{field}` (`page.rs`, `cursor.rs`, `related.rs`).

mod action;
mod apply;
mod args;
mod attach;
mod body;
mod changes;
pub(crate) mod cursor;
mod fields;
mod graph;
mod group;
mod links;
mod ops;
mod page;
mod password;
mod read;
mod related;
pub mod schedule;
mod values;
mod write;
// Appended: read answers written in one pass (C5b).
mod json;
pub use json::undercounted;

// Appended: `Idempotency-Key` (request keys).
pub mod key;

// Appended: gapless numbering (docs/decisions.md 7.17).
mod sequence;

// Appended: the audit log's read model (docs/decisions.md 7.7 "Reading"); `pub(crate)` for its
// gate, `audit::reads_audit`, which every channel reading the log will call (rule 9); no other
// channel reads the log today.
pub(crate) mod audit;

// Appended: the audit records of writes to user records (docs/decisions.md 7.7).
mod user_audit;

// Appended: caller checks on the write path (docs/decisions.md 2.2 "Caller checks"); `judge` is
// the meaning vectors' seam, never a route.
mod callers;
#[doc(hidden)]
pub use callers::judge;

// Appended: each group with its first records (docs/decisions.md 4.2 part 3, #602).
mod grouped;

// Appended: the screen an action's answer opens (docs/decisions.md 2.2, #919).
mod open;

// Appended: locked records refuse updates and deletes (docs/decisions.md 2.2 "Locked records").
mod locked;

use axum::Router;
use axum::routing::{any, get, post};
use zn_engine::compile::{Access, Compiler, ROOT_ALIAS, Scope};
use zn_engine::registry::{Model, ModelRef, Operation};
use zn_sql::Ident;
use zn_sql::query::{Col, Cond, TableRef, Value};

use crate::caller::Caller;
use crate::error::ApiError;
use crate::state::AppState;

/// Rows a search returns when the caller sets no limit.
pub const DEFAULT_LIMIT: u32 = 80;
/// Most ids one request may list (`read`, a `ref_many` value).
pub const MAX_IDS: usize = 1000;
// A role list of a user write is at most `MAX_IDS` ids, and the audit body limit's default is sized
// for that many (#631): raising this past it must raise `ROLE_IDS_MAX` too.
const _: () = assert!(
    MAX_IDS <= zn_sql::audit::ROLE_IDS_MAX as usize,
    "raise zn_sql::audit::ROLE_IDS_MAX, which sizes ZN_AUDIT_BODY_BYTES' default"
);
/// Counts stop here unless the caller asks for an exact count (`docs/decisions.md` section 3).
pub const COUNT_CAP: u32 = 10_000;
/// `related_limit` of a read of many records (`search`, `read`) that sets none: related rows per
/// record and nested field (at most `ZN_RELATED_PAGE_MAX`); the rest of a list is named in `more`
/// with its cursor. A read of one record lists `ZN_RELATED_PAGE_MAX` by default.
pub const RELATED_LIMIT_MANY: u32 = 50;

pub use cursor::CURSOR_MAX_BYTES;
pub use page::{
    GROUP_TERMS, KEYSET_SPLIT_BRANCHES, MAX_KEYSET_SPLIT_BRANCHES, MAX_TERMS_SETTING, ORDER_TERMS,
    PAGE_MAX, RELATED_PAGE_MAX, Reads,
};

pub use key::{Idempotency, KeyMeter, KeyStat};
pub use ops::{RunMeter, RunStat};
// Appended: the grouped read's fit to the answer's cells, public for its bench (#602).
pub use page::fit_grouped;
// Appended: the split of an unindexed grouping's records by group count (#841).
pub use page::{GROUP_SCAN_ROWS, MAX_GROUP_SCAN_ROWS};
// Appended: the sequence draws' meter, read by the metrics (#557).
pub use sequence::{SequenceMeter, SequenceStat};

/// The record routes, to nest under `/api/v1`.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/models/{model}/search", post(read::search))
        .route("/models/{model}/read", post(read::read_many))
        .route("/models/{model}/count", post(read::count))
        .route("/models/{model}/group", post(group::group))
        .route("/models/{model}/records", post(write::create))
        .route(
            "/models/{model}/records/{id}",
            get(read::read_one)
                .patch(write::update)
                .delete(write::delete),
        )
        .route("/models/{model}/records/{id}/password", post(password::set))
        .route("/models/{model}/actions/{name}", post(action::run))
        .route(
            "/models/{model}/records/{id}/related/{field}",
            post(related::page),
        )
        // Every method reaches the audit routes (`any`, which also sends no `Allow` header), so a
        // caller without the right gets the missing route's 404 for any of them; the handler
        // answers 405 past its gate. The `.post` changes nothing at run time: it declares the
        // route's method for the route lists the observe and round-trip tests read from this source.
        .route("/audit/search", any(audit::search).post(audit::search))
        .route("/audit/count", any(audit::count).post(audit::count))
}

/// A name this crate builds; an error only if a framework invariant broke.
pub(crate) fn ident(name: &str) -> Result<Ident, ApiError> {
    Ident::new(name).map_err(|e| ApiError::internal(&format!("name {name:?}: {e}")))
}

/// `<root alias>.<column>`.
pub(crate) fn col(column: &Ident) -> Result<Col, ApiError> {
    Ok(Col {
        alias: ident(ROOT_ALIAS)?,
        column: column.clone(),
    })
}

/// A system column (`id`, `version`, ...) of the root table.
pub(crate) fn sys(name: &str) -> Result<Col, ApiError> {
    col(&ident(name)?)
}

/// The model's table as the statement root.
pub(crate) fn root(model: &Model) -> Result<TableRef, ApiError> {
    Ok(TableRef {
        table: model.table.clone(),
        alias: ident(ROOT_ALIAS)?,
    })
}

/// `<root>.<column> IN (ids)`.
pub(crate) fn id_in(column: Col, ids: &[i64]) -> Cond {
    Cond::In {
        col: column,
        values: ids.iter().map(|i| Value::Int(*i)).collect(),
        negated: false,
    }
}

/// `<root>.id = id`.
pub(crate) fn id_is(id: i64) -> Result<Cond, ApiError> {
    Ok(Cond::Cmp {
        col: sys("id")?,
        op: zn_sql::query::CmpOp::Eq,
        value: Value::Int(id),
    })
}

/// The model named in the path. Unknown is `404 ZN-H405`, like a model the caller has no right on.
pub(crate) fn model<'a>(state: &'a AppState, id: &str) -> Result<&'a Model, ApiError> {
    state
        .registry()
        .model(id)
        .ok_or_else(|| ApiError::no_model(id))
}

/// The rows of `model` the caller may `op`, narrowed by the caller's JSON `filter`. No right is
/// `404 ZN-H405`; filter problems keep their `ZN-F2xx` code with pointers under `/filter`.
pub(crate) fn scope(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    op: Operation,
    filter: Option<&serde_json::Value>,
) -> Result<Scope, ApiError> {
    let filter = filter.filter(|f| !f.is_null());
    let mut compiler = Compiler::new(state.registry(), &caller.ctx);
    match compiler.scope_json(model.handle(), &caller.roles, op, filter) {
        Ok(Access::Allow(scope)) => Ok(scope),
        Ok(Access::Deny) => Err(ApiError::no_model(&model.id)),
        Err(errors) => Err(ApiError::compile(&errors, "/filter")),
    }
}

/// [`scope`] without a caller filter for a related model: `None` when the caller has no right on it.
pub(crate) fn related_scope(
    state: &AppState,
    caller: &Caller,
    model: ModelRef,
    op: Operation,
) -> Result<Option<Scope>, ApiError> {
    let mut compiler = Compiler::new(state.registry(), &caller.ctx);
    match compiler.access(model, &caller.roles, op) {
        Ok(Access::Allow(scope)) => Ok(Some(scope)),
        Ok(Access::Deny) => Ok(None),
        Err(errors) => Err(ApiError::compile(&errors, "")),
    }
}

/// A record id from the path; anything but a positive whole number is a record that does not exist.
pub(crate) fn path_id(id: &str) -> Result<i64, ApiError> {
    match id.parse::<i64>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(ApiError::new(
            axum::http::StatusCode::NOT_FOUND,
            crate::error::code::NO_RECORD,
            "record is not found",
        )),
    }
}

/// The registry of `tests/fixtures/demo.json`, for unit tests.
#[cfg(test)]
pub(crate) fn demo() -> zn_engine::registry::Registry {
    let text = include_str!("../../tests/fixtures/demo.json");
    let manifests: Vec<zn_engine::manifest::Manifest> = match serde_json::from_str(text) {
        Ok(m) => m,
        Err(e) => panic!("the demo fixture must parse: {e}"),
    };
    let catalog = zn_engine::physical::Catalog::default();
    match crate::load_registry(&manifests, &catalog, false) {
        Ok(r) => r,
        Err(e) => panic!("the demo fixture must load: {e}"),
    }
}

/// What a caller may read, for the batch of an action or a schedule page (`zn_logic::load`).
pub(crate) struct Sees<'a> {
    pub state: &'a AppState,
    pub caller: &'a Caller,
}

impl zn_logic::load::Visible for Sees<'_> {
    fn rows(&self, model: &Model) -> Option<Cond> {
        related_scope(self.state, self.caller, model.handle(), Operation::Read)
            .ok()
            .flatten()
            .map(|s| s.rows)
    }
}

// ── a name module logic gave, echoed in its refusal | #919 ──

/// Whether a refusal may echo `name`, a model, field, view, mail or target name module logic gave:
/// yes when no name the registry holds is longer ([`zn_engine::registry::MAX_ID_BYTES`]), so the
/// name cannot be one of them. Otherwise the refusal's text, naming `what` and the length, never the
/// name (CLAUDE.md rules 18 and 19): a module's long string reaches no answer and no log line.
///
/// # Errors
/// The text, when `name` is longer than any registry name.
pub(crate) fn echoable(what: &str, name: &str) -> Result<(), String> {
    let max = zn_engine::registry::MAX_ID_BYTES;
    if name.len() <= max {
        Ok(())
    } else {
        Err(format!(
            "{what} of {} bytes, longer than any name the registry holds ({max})",
            name.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_ids_are_positive_numbers() {
        assert_eq!(path_id("12").ok(), Some(12));
        for bad in ["0", "-1", "x", "", "1.5", "99999999999999999999"] {
            assert_eq!(path_id(bad).err().map(|e| e.code), Some("ZN-H406"), "{bad}");
        }
    }

    #[test]
    fn helpers_build_root_columns() {
        let c = sys("version").map_err(|e| e.message);
        assert_eq!(
            c.map(|c| (c.alias.as_str().to_owned(), c.column.as_str().to_owned())),
            Ok(("t0".into(), "version".into()))
        );
        assert_eq!(ident("bad name").err().map(|e| e.code), Some("ZN-H499"));
        let cond = id_in(
            Col {
                alias: Ident::new("t0").unwrap_or_else(|e| panic!("{e}")),
                column: Ident::new("id").unwrap_or_else(|e| panic!("{e}")),
            },
            &[3],
        );
        assert!(
            matches!(cond, Cond::In { values, negated: false, .. } if values == [Value::Int(3)])
        );
    }

    #[test]
    fn a_name_past_the_longest_registry_name_is_refused_without_echo() {
        let max = zn_engine::registry::MAX_ID_BYTES;
        assert_eq!(
            max, 128,
            "a module name of 63, a colon and a mail name of 64"
        );
        assert_eq!(echoable("names a model", &"m".repeat(max)), Ok(()));
        assert_eq!(echoable("names a model", ""), Ok(()));
        let past = "q".repeat(max + 1);
        let refused = echoable("names a model", &past).err().unwrap_or_default();
        assert_eq!(
            refused,
            "names a model of 129 bytes, longer than any name the registry holds (128)"
        );
        assert!(!refused.contains("qq"), "{refused}");
    }
}
