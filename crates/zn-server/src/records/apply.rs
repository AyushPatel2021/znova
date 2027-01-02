//! The write path shared by the record API and actions: creates, updates and deletes inside one
//! transaction for the caller's tenant, with module logic around them (docs/decisions.md 2.2).
//!
//! - Create: literal defaults for omitted fields, function defaults, stored computes, insert, links.
//! - Update: the version compare and bump, the write, links; a login change of a principal record
//!   renames its credential (`ZN-A517` on a clash).
//! - Delete: the delete; a principal record's credential goes with it.
//! - Every change is noted for [`zn_logic::Effects`]; [`Writer::settle`] then recomputes what depends
//!   on it and checks logic constraints, failing with `422 ZN-H422` when one is broken.
//!
//! Access stays the caller's: the handler checks every record against the caller's scope after its
//! write ([`Writer::check_scopes`], one statement per model and scope) before anything commits.
//!
//! Round trips (CLAUDE.md rule 17): the records of one create, and their links, are written in one
//! statement per model and per `ref_many` field whatever their number; a run of updates or deletes
//! of one model ([`Writer::update_run`], [`Writer::delete_run`]) in two statements whatever its
//! number, falling back to one op at a time wherever that could answer otherwise.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use axum::http::StatusCode;
use serde_json::{Value as Json, json};
use zn_engine::compile::{CompanyScope, ROOT_ALIAS, Scope};
use zn_engine::manifest::{Constraint, FieldKind, OnDelete};
use zn_engine::money::Write as MoneyWrite;
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{DateFill, Field, Model, ModelRef, Operation, Registry, Storage};
use zn_logic::plan::{FieldAt, Plan, Watch};
use zn_logic::{
    Broken, Change, Create, Effects, Filled, LogicFault, NewRow, Only, delete_sets_off, prepare,
};
use zn_sql::query::{
    Agg, Aggregate, CmpOp, Col, Cond, Delete, DeleteLinks, Dir, Fit, Insert, InsertLinks,
    KeepLinks, OrderBy, RowLock, Select, TableRef, Update, Value,
};
use zn_sql::{Ident, Tx};

use super::attach::Attaching;
use super::callers::{self, Written};
use super::changes::{self, Changes, Given, Links};
use super::locked::Locks;
use super::ops::Reads;
use super::sequence;
use super::user_audit::UserAudits;
use super::values::from_json;
use super::{col, id_in, id_is, ident, related_scope, root, sys};
use crate::caller::Caller;
use crate::clock;
use crate::error::{ApiError, code};
use crate::state::AppState;
use crate::writes::Meter;
use zn_sql::sequence::{self as numbering, Numbering};

pub(crate) fn int(v: Option<&Option<Value>>) -> Option<i64> {
    match v {
        Some(Some(Value::Int(i))) => Some(*i),
        _ => None,
    }
}

pub(crate) fn out_of_scope() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        code::OUT_OF_SCOPE,
        "the change would put the record out of your reach",
    )
    .fix("keep the values your access rules require")
}

pub(crate) fn conflict(id: i64) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        code::VERSION,
        format!("record {id} was changed by someone else"),
    )
    .fix("read the record again and repeat the change on its new version")
}

/// The params of function defaults, logic constraints and actions (docs/decisions.md 2.1): `now` in
/// epoch milliseconds, `today` in days in the caller's time zone `tz`, ids as decimal text. A run as
/// a role has no user and no company (`null`) and lists no companies (`[]`): it works in every
/// company of its tenant, which is never read (decisions 2.3).
pub(crate) fn params(caller: &Caller, now: SystemTime) -> Json {
    let millis = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let today = zn_logic::calendar::parse_date(&caller.ctx.today().to_string()).unwrap_or(0);
    json!({
        "now": u64::try_from(millis).unwrap_or(u64::MAX),
        "today": today,
        "tz": caller.tz(),
        "user": caller.user.map(|u| u.to_string()),
        "company": caller.ctx.company().map(|c| c.to_string()),
        "companies": match caller.ctx.companies() {
            CompanyScope::Listed(ids) => ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            CompanyScope::Every => Vec::new(),
        },
    })
}

/// A logic failure as an answer: the logic's own error (`422` when it threw, `503` when it ran out
/// of time, memory or engine threads, `500` for anything that is a module or framework bug).
pub(crate) fn fault(e: LogicFault) -> ApiError {
    match e {
        LogicFault::Db { step, error } => match error.sqlstate() {
            Some(s) if s == "23514" || s.starts_with("22") => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code::BAD_VALUE,
                "a computed value does not fit its field",
            ),
            _ => {
                tracing::warn!(step, error = %error, "module logic: database error");
                ApiError::db(&error)
            }
        },
        LogicFault::Value { .. } | LogicFault::Marked => ApiError::internal(&e.to_string()),
        // Over the logic input limit like `logic.memory` is over the memory limit: fewer records
        // fit (only rows the caller may read were counted).
        LogicFault::Budget { .. } => {
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, code::LOGIC, e.to_string())
        }
        // Names neither the target model nor a record: logic chose the reference, not the caller.
        LogicFault::Deleting { .. } => being_deleted_computed(),
        // A computed amount that does not fit its currency, at the field it is computed into.
        LogicFault::Money { field, error, .. } => ApiError::money(
            &error,
            field.map(|f| format!("/values/{}", super::body::escape(&f))),
        ),
        LogicFault::Relied { job, .. } => relied_answer(job),
        // As when a restricting reference stops the delete: the caller may not know the record.
        LogicFault::Kept { .. } => changes::referenced(),
        LogicFault::Logic {
            module,
            function,
            error,
        } => {
            use zn_runtime::LogicCode as L;
            let status = match error.code {
                L::Error => StatusCode::UNPROCESSABLE_ENTITY,
                L::Timeout
                | L::Memory
                | L::Unavailable
                | L::Expired
                | L::TenantBusy
                | L::Late
                | L::InputBudget => StatusCode::SERVICE_UNAVAILABLE,
                // An `open` the call cannot answer is a contract breach too (decisions 2.2, #919).
                L::Contract
                | L::NotFound
                | L::Load
                | L::Input
                | L::OpenTarget
                | L::OpenNoScreen
                | L::OpenUnresolved => {
                    tracing::error!(module, function, error = %error, "module logic failed");
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            };
            ApiError::new(status, code::LOGIC, format!("{module} {function}: {error}"))
        }
    }
}

fn link_table(field: &Field) -> Result<TableRef, ApiError> {
    match &field.storage {
        Storage::Link(table) => Ok(TableRef {
            table: table.clone(),
            alias: ident(ROOT_ALIAS)?,
        }),
        _ => Err(ApiError::internal(&format!(
            "{} has no link table",
            field.name
        ))),
    }
}

/// A record to create: its values by field name (absent: not given) and its `ref_many` targets.
pub(crate) struct Draft<'a> {
    pub values: BTreeMap<String, Option<Value>>,
    pub links: Vec<(&'a Field, Vec<i64>)>,
    /// Where its values stand in the request (`/values`, `/values/lines/2`, `/ops/3/values`), for
    /// the per-row conflicts of a failed create.
    pub at: String,
    /// The field the server fills (a child's inverse), never named by a conflict.
    pub filled: Option<String>,
}

impl<'a> Draft<'a> {
    pub fn of(changes: &Changes<'a>, at: impl Into<String>) -> Self {
        Self {
            at: at.into(),
            filled: None,
            values: changes
                .fields
                .iter()
                .zip(&changes.values)
                .map(|(f, v)| (f.name.clone(), v.clone()))
                .collect(),
            links: changes
                .links
                .iter()
                .map(|(f, change)| (*f, change.targets().to_vec()))
                .collect(),
        }
    }
}

/// One write transaction with its pending logic.
pub(crate) struct Writer<'a> {
    pub state: &'a AppState,
    pub tx: &'a Tx,
    pub caller: &'a Caller,
    params: Json,
    effects: Effects<'a>,
    /// The page records whose first update or delete must still match the page ([`Writer::guard`]).
    guard: Option<Guard>,
    /// The rows created so far of models with unique rules, and whether an insert then met a
    /// unique rule (`23505`): what [`Writer::collided`] hands to the conflict probe.
    created: Vec<Created>,
    collided: bool,
    /// What the request gave: the only fields the answer to a broken rule names.
    pub given: Given,
    /// The records this write numbers at its commit (docs/decisions.md 7.17).
    numbering: Numbering,
    /// The attach guard of the file ids this write sets ([`Writer::attach`]), sent with the next
    /// create's insert or update's version read.
    attaching: Option<Attaching>,
    /// The audit records of what this write does to user records, appended at its commit
    /// (docs/decisions.md 7.7).
    audits: UserAudits,
    /// Every model this write inserted into, updated or deleted from, children included: what
    /// the principal cache is told after the commit ([`Writer::touched`], docs/decisions.md 7.1).
    touched: BTreeSet<String>,
    /// The bill's meter: every statement's rows are reserved before it is sent and replaced by its
    /// answer's (docs/decisions.md 8 "Writes per principal").
    meter: &'a Meter,
    /// The records this write newly points at, by their model's table (a reference set by a create
    /// or changed by an update, a link added), checked together with its scopes: none may be one a
    /// delete job is deleting ([`Writer::check_scopes`], docs/decisions.md 2.2).
    targets: Mutex<Targets>,
    /// The writes this write still sends before its settle (an action's later ops,
    /// [`Writer::coming`]): whether a currency switch's re-fit of a computed amount waits for the
    /// recomputes (docs/decisions.md 7.20 part 4, #912).
    coming: Coming,
    /// What this write knows of locked records (docs/decisions.md 2.2 "Locked records").
    pub(super) locks: Locks,
    /// The tenant's today, once a create of this write read it for a series date
    /// ([`zn_logic::prepare`], docs/decisions.md 7.17 part 2).
    today: Option<Value>,
}

/// A row this write created, where the request gave it, the fields it gave and the values inserted
/// (defaults and own computes included).
pub(crate) struct Created {
    pub model: ModelRef,
    pub at: String,
    pub given: Vec<String>,
    pub values: BTreeMap<String, Option<Value>>,
}

impl<'a> Writer<'a> {
    pub fn new(state: &'a AppState, tx: &'a Tx, caller: &'a Caller, meter: &'a Meter) -> Self {
        let params = params(caller, SystemTime::now());
        let mut effects = Effects::new(
            tx,
            state.registry(),
            state.plan(),
            state.runtime(),
            params.clone(),
        );
        effects.reach_page(state.cascade_inline());
        effects.recompute_page(state.recompute_page());
        effects.frozen_refs();
        effects.meets_jobs();
        Self {
            state,
            tx,
            caller,
            params,
            effects,
            guard: None,
            created: Vec::new(),
            collided: false,
            given: Given::default(),
            numbering: Numbering::default(),
            attaching: None,
            audits: UserAudits::new(caller.user).for_operator(caller.operator()),
            touched: BTreeSet::new(),
            meter,
            targets: Mutex::new(BTreeMap::new()),
            coming: Coming::default(),
            locks: Locks::default(),
            today: None,
        }
    }

    /// The caller's params for logic.
    pub fn params(&self) -> &Json {
        &self.params
    }

    /// Creates `drafts` of `model` together and returns their ids, in order.
    ///
    /// # Errors
    /// `403 ZN-A630` a user record created by a caller who does not administer the account
    /// ([`account_gate`]), write errors mapped onto the values, logic failures.
    pub async fn create(
        &mut self,
        model: &Model,
        drafts: Vec<Draft<'_>>,
    ) -> Result<Vec<i64>, ApiError> {
        if drafts.is_empty() {
            return Ok(Vec::new());
        }
        self.entering(model, None)?;
        let mut rows = drafts
            .iter()
            .map(|d| drafted(model, d))
            .collect::<Result<Vec<NewRow>, ApiError>>()?;
        let create = Create {
            tx: self.tx,
            registry: self.state.registry(),
            plan: self.state.plan(),
            runtime: self.state.runtime(),
            params: &self.params,
            jobs: true,
        };
        prepare(&create, model, &mut rows, &mut self.today)
            .await
            .map_err(fault)?;
        let (numbered, due, fills) = self.numbering_rows(model, &drafts, &mut rows)?;
        // Only the references the request supplied were read-checked: those are checked with the
        // scopes and may be named; the ones the create's defaults or computes set are checked inside
        // the insert ([`own_guards`]), failing as a missing record does.
        for draft in &drafts {
            self.point_at_values(
                model,
                draft.values.iter().map(|(n, v)| (n.as_str(), v, None)),
            )?;
        }
        let names: BTreeSet<&String> = rows.iter().flat_map(|r| r.values.keys()).collect();
        let (columns, values) = insert_rows(model, &names, &rows, self.caller.user)?;
        if model
            .constraints
            .iter()
            .any(|c| matches!(c, Constraint::Unique { .. }))
        {
            self.created.extend(drafts.iter().zip(&rows).map(|(d, r)| {
                Created {
                    model: model.handle(),
                    at: d.at.clone(),
                    given: (d.values.keys())
                        .filter(|name| d.filled.as_ref() != Some(*name))
                        .cloned()
                        .collect(),
                    values: r.values.clone(),
                }
            }));
        }
        let guards = own_guards(
            self.state.registry(),
            model,
            &names,
            &rows,
            &drafts,
            &columns,
        );
        let (money, _) = self.money(model, &columns, &values, MoneyWrite::Insert, &[])?;
        let insert = Insert {
            tenant: self.caller.tenant(),
            table: model.table.clone(),
            alias: model.table.clone(),
            columns,
            computed: Vec::new(),
            rows: values,
            returning: vec![ident("id")?],
            money,
        };
        let tx = self.tx;
        let held = self.meter.reserve(drafts.len());
        let inserted = self
            .attached(tx.insert_guarded(&insert, &fills, &guards))
            .await?
            .map_err(|e| {
                // Only a unique rule's index: another `23505` (a primary key, a link table) is
                // answered as it is, without the per-row probe.
                self.collided |= changes::broken_rule(&e, self.state.registry()).is_some();
                self.write_error(&e, model, false)
            })?;
        self.meter.answer(held, wide(inserted.len()));
        // In insert order: `Tx::insert` matches each returned row to its row by number.
        let ids: Vec<i64> = inserted.iter().filter_map(|r| int(r.first())).collect();
        if ids.len() != drafts.len() {
            return Err(ApiError::internal("insert returned another number of ids"));
        }
        self.locks.wrote(model, &ids);
        self.note_created(model, numbered, &due, &rows, &ids);
        self.note_users_created(model, &drafts, &rows, &ids);
        self.create_links(model, &drafts, &ids).await?;
        self.effects
            .note(model.handle(), &ids, &Change::Created)
            .await
            .map_err(fault)?;
        Ok(ids)
    }

    /// Writes `changes` to record `id` of `model` inside `scope`: compares `version` when given,
    /// bumps it, sets `updated_at` and `updated_by`. Answers the series dates it filled
    /// (docs/decisions.md 7.17 part 2), for the caller checks that read one
    /// ([`callers::on_filled`]).
    ///
    /// # Errors
    /// `403 ZN-A630` a change only an account administrator makes ([`account_gate`]),
    /// `ZN-H449` the record is locked, `ZN-H406` not in scope, `ZN-H415` version, `ZN-A517` a
    /// principal's login taken, write errors.
    pub async fn update<'m>(
        &mut self,
        model: &'m Model,
        scope: &Scope,
        id: i64,
        version: Option<i64>,
        changes: Changes<'_>,
    ) -> Result<Vec<&'m str>, ApiError> {
        self.entering(model, Some(&changes))?;
        self.settle_lock(model, &[id]).await?;
        let active = self.active_written(model, &changes);
        let login = self.login_change(model, &changes);
        let login_column = login.as_ref().and_then(|(c, _)| c.as_ref());
        let olds = Olds::of(model, &[(id, &changes)]);
        let held = self.held_first(model, &olds.names(&changes));
        let Some(was) = self
            .current(
                model,
                scope,
                id,
                (active.as_ref(), login_column, &olds),
                held,
            )
            .await?
        else {
            return Err(self.not_current(model, scope, id).await?);
        };
        let current = was.version;
        if version.is_some_and(|v| v != current) {
            return Err(conflict(id));
        }
        self.point_at_changed(model, &olds.refs, &was.olds, &changes.values)?;
        let filled = olds.filled(model, &changes, &was.olds);
        let names = Change::Fields(run_names(&changes, filled.iter().copied()));
        self.effects
            .note(model.handle(), &[id], &names)
            .await
            .map_err(fault)?;
        let Changes {
            mut columns,
            mut values,
            links: link_sets,
            ..
        } = changes;
        bumped(&mut columns, &mut values, current, self.caller.user)?;
        let same_version = Cond::Cmp {
            col: sys("version")?,
            op: CmpOp::Eq,
            value: Value::Int(current),
        };
        // A numbered record keeps its series (`ZN-H812`, in the guard); a write putting a record at
        // a `when` value makes it due and fills its null series date (docs/decisions.md 7.17).
        let (guards, due, fills) = sequence::update(model, &columns, &values)?;
        let series_guarded = !guards.is_empty();
        let (money, deferred) = self.update_money(model, &columns, &values, id)?;
        let mut filter = vec![self.guarded(model, scope, id)?, same_version];
        filter.extend(guards);
        let held = self.meter.reserve(1);
        let update = Update {
            tenant: self.caller.tenant(),
            from: root(model)?,
            columns,
            computed: Vec::new(),
            rows: vec![(id, values)],
            filter: Cond::And(filter),
            old: Vec::new(),
            money,
        };
        let affected = self
            .tx
            .update_filling(&update, &fills)
            .await
            .map_err(|e| self.write_error(&e, model, false))?;
        self.meter.answer(held, affected);
        if affected == 0 {
            let at = (current, series_guarded);
            return Err(self.update_missed(model, scope, id, at).await?);
        }
        for n in due {
            self.numbering.add(&model.table, n, &[id], Vec::new());
        }
        self.refit(model, &update, &deferred);
        self.unguard(model, id);
        if let Some((_, now)) = active {
            self.audits.active(&model.id, id, was.active, now);
        }
        for (field, change) in &link_sets {
            if self.change_links(model, field, id, change).await? {
                if self.is_roles(model, field) {
                    self.audits.roles(&model.id, id, change);
                } else if self.is_companies(model, field) {
                    self.audits.companies(&model.id, id, change);
                }
            }
        }
        if let Some((_, login)) = login {
            let renamed = zn_auth::credential::rename(self.tx, id, &login)
                .await
                .map_err(|e| auth_error(&e))?;
            let differs = was.login.as_deref() != Some(login.as_str());
            self.audits.login(&model.id, id, differs, renamed);
        }
        self.effects
            .note(model.handle(), &[id], &names)
            .await
            .map_err(fault)?;
        Ok(filled)
    }

    /// Deletes record `id` of `model` inside `scope`; `false` when it is not there. A guarded record
    /// still in `scope` that no longer matches the guard, before the delete or when the delete finds
    /// it changed, gets the guard's answer instead (an action's `ZN-H427`).
    ///
    /// A record a delete job is deleting answers `409 ZN-H444` when the caller can read it, else as
    /// missing.
    ///
    /// # Errors
    /// `403 ZN-A630` a user record deleted by a caller who does not administer the account
    /// ([`account_gate`]), `ZN-H449` the record is locked, `ZN-H417` still referenced or the delete
    /// reaches a locked record ([`Writer::reached_locks`]), `ZN-H444` being deleted, the guard's
    /// answer, database errors.
    pub async fn delete(
        &mut self,
        model: &Model,
        scope: &Scope,
        id: i64,
    ) -> Result<bool, ApiError> {
        self.entering(model, None)?;
        let allowed = self.guarded(model, scope, id)?;
        let related = reads_related(&allowed);
        // A record a delete job is deleting is not this delete's (docs/decisions.md 2.2).
        let rows = Cond::And(vec![allowed, free_row(model)?]);
        // Its rules are judged on the stored values the ops so far leave.
        self.settle_judged(model, &rows, &[id]).await?;
        // Held from here on, so what is noted of it below is where it is when it goes (#997).
        if !self.take(model, rows.clone(), id, related).await? {
            return match self.delete_refusal(model, scope, id).await? {
                Some(refused) => Err(refused),
                None => Ok(false),
            };
        }
        let reached = self.reached_locks(model)?;
        self.settle_reached(&reached).await?;
        // The rows the walk reached are charged with the root (#743).
        let cascaded = self
            .effects
            .deleting(model.handle(), &[id], &self.locks.kept(&reached))
            .await
            .map_err(fault)?;
        let principal = self.is_principal(model);
        let credential = if principal {
            !zn_auth::credential::remove_users(self.tx, &[id])
                .await
                .map_err(|e| auth_error(&e))?
                .is_empty()
        } else {
            false
        };
        let held = self.meter.reserve(walk_rows(1, cascaded));
        let deleted = self
            .tx
            .delete(&Delete {
                tenant: self.caller.tenant(),
                from: root(model)?,
                ids: vec![id],
                filter: rows,
            })
            .await
            .map_err(|e| self.write_error(&e, model, true))?;
        self.meter.answer(held, answered(deleted, cascaded));
        if deleted == 0 {
            // The record is held since the check above, but a related record its rule reads is not, and
            // may have changed since: the guard's answer when it is still in scope, like an update, never
            // "not found". Defence in depth for actions: their batch load (`Loader::locked`) holds the
            // records under `when`, so no other request can change one before this delete; their race is
            // tested end to end in tests/actions.rs
            // (`a_deleting_action_whose_record_changed_is_a_conflict_not_missing`).
            return match self.delete_refusal(model, scope, id).await? {
                Some(refused) => Err(refused),
                None => Ok(false),
            };
        }
        self.unguard(model, id);
        if principal {
            self.audits.deleted(&model.id, id, credential);
        }
        Ok(true)
    }

    /// Runs the logic the writes made due; `422 ZN-H422` with every broken logic constraint. When the
    /// first broken row is `root` (the record the request wrote), the pointer names its field.
    ///
    /// # Errors
    /// `ZN-H422`, logic failures, database errors.
    pub async fn settle(&mut self, root: Option<(ModelRef, i64)>) -> Result<(), ApiError> {
        let broken = self
            .effects
            .settle()
            .await
            .map_err(|e| self.settle_error(e))?;
        if broken.is_empty() {
            return Ok(());
        }
        Err(self.violations(&broken, root).await?)
    }

    fn is_principal(&self, model: &Model) -> bool {
        self.state
            .registry()
            .principal()
            .is_some_and(|p| p.model == model.handle())
    }

    /// The new login, with the login field's column, when `changes` write the login of a principal
    /// record.
    fn login_change(
        &self,
        model: &Model,
        changes: &Changes<'_>,
    ) -> Option<(Option<Ident>, String)> {
        let p = self.state.registry().principal()?;
        if p.model != model.handle() {
            return None;
        }
        changes
            .fields
            .iter()
            .zip(&changes.values)
            .find_map(|(f, v)| match v {
                Some(Value::Text(login)) if f.name == p.login => {
                    Some((f.column().cloned(), login.clone()))
                }
                _ => None,
            })
    }

    /// The answer for broken logic constraints: each violation's own message for a row the caller
    /// may read, only the constraint's message for one it may not (docs/decisions.md 2.2).
    async fn violations(
        &self,
        broken: &[Broken],
        root: Option<(ModelRef, i64)>,
    ) -> Result<ApiError, ApiError> {
        let mut by_model: BTreeMap<ModelRef, Vec<i64>> = BTreeMap::new();
        for b in broken {
            by_model.entry(b.model).or_default().push(b.id);
        }
        let mut seen: HashSet<(ModelRef, i64)> = HashSet::new();
        for (m, ids) in by_model {
            for id in self.readable(m, &ids).await? {
                seen.insert((m, id));
            }
        }
        let registry = self.state.registry();
        let mut list = Vec::with_capacity(broken.len());
        let mut title = None;
        for b in broken {
            let Some(model) = registry.get(b.model) else {
                continue;
            };
            let Some(Constraint::Logic { name, message, .. }) = model.constraints.get(b.constraint)
            else {
                continue;
            };
            title.get_or_insert_with(|| message.clone());
            if seen.contains(&(b.model, b.id)) {
                let mut v = json!({
                    "model": model.id, "constraint": name, "record": b.id, "message": b.message,
                });
                if let Some(f) = &b.field {
                    v["field"] = json!(f);
                }
                list.push(v);
            } else {
                list.push(json!({ "model": model.id, "constraint": name, "message": message }));
            }
        }
        let mut err = ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            code::CONSTRAINT,
            title.unwrap_or_else(|| "a rule of the model is broken".into()),
        )
        .fix("change the values the listed rules name");
        if let (Some(first), Some(root)) = (broken.first(), root)
            && (first.model, first.id) == root
            && seen.contains(&root)
            && let Some(field) = &first.field
        {
            err = err.at(format!("/values/{}", super::body::escape(field)));
        }
        err.extra = Some(Box::new(("violations", Json::Array(list))));
        Ok(err)
    }

    /// The ids among `ids` of `model` the caller may read, seen from inside the transaction.
    pub async fn readable(&self, model: ModelRef, ids: &[i64]) -> Result<Vec<i64>, ApiError> {
        let Some(scope) = related_scope(self.state, self.caller, model, Operation::Read)? else {
            return Ok(Vec::new());
        };
        let Some(m) = self.state.registry().get(model) else {
            return Err(ApiError::internal("model handle from another registry"));
        };
        self.among(m, scope.rows, ids).await
    }

    /// Makes the links of `source` for `field` that the caller can see exactly `targets`: removes the
    /// other visible ones, adds the new ones. Links to targets the caller cannot read are left alone,
    /// since the caller never saw them and could not have meant to drop them. Never reads the
    /// source's links into Rust: the removal is one statement under the target's read scope
    /// ([`zn_sql::query::KeepLinks`]), and only the listed targets are looked up, so a record with
    /// any number of links costs the same at most three statements. `true` when a link was removed or
    /// added.
    async fn set_links(
        &self,
        model: &Model,
        field: &Field,
        source: i64,
        targets: &[i64],
    ) -> Result<bool, ApiError> {
        let mapped = |e: zn_sql::DbError| changes::db_error(&e, model, false);
        let table = link_table(field)?;
        let target = field
            .target
            .ok_or_else(|| ApiError::internal(&format!("{} has no target", field.name)))?;
        // A caller who reads none of the targets sees no link, so removes none.
        let mut removed = 0;
        if let Some(scope) = related_scope(self.state, self.caller, target, Operation::Read)? {
            let Some(of) = self.state.registry().get(target) else {
                return Err(ApiError::internal("model handle from another registry"));
            };
            // The links it removes are known only from its answer.
            let held = self.meter.reserve(0);
            removed = self
                .tx
                .keep_links(&KeepLinks {
                    tenant: self.caller.tenant(),
                    table: table.table.clone(),
                    source: ident(LINK_SOURCE)?,
                    target: ident(LINK_TARGET)?,
                    source_id: source,
                    keep: targets.to_vec(),
                    of: root(of)?,
                    readable: scope.rows,
                })
                .await
                .map_err(mapped)?;
            self.meter.answer(held, removed);
        }
        Ok(self.add_links(model, field, source, targets).await? || removed > 0)
    }

    // ── `ref_many` deltas: links added and removed, the rest kept (no data caps) ──

    /// Applies `change` to the links of `source` for `field`: the whole set ([`Writer::set_links`])
    /// or a delta ([`Writer::delta_links`]). `true` when a link was removed or added.
    async fn change_links(
        &self,
        model: &Model,
        field: &Field,
        source: i64,
        change: &Links,
    ) -> Result<bool, ApiError> {
        match change {
            Links::Set(targets) => self.set_links(model, field, source, targets).await,
            Links::Delta { add, remove } => {
                self.delta_links(model, field, source, add, remove).await
            }
        }
    }

    /// Removes the links of `source` to `remove` and adds those to `add` it does not hold yet;
    /// every other link stays, so a record keeps any number of links whatever one request lists.
    /// Every id was checked readable before ([`super::links::check`]). At most three statements:
    /// the delete, the links of `add` already there, the insert of the others. `true` when a link
    /// was removed or added.
    async fn delta_links(
        &self,
        model: &Model,
        field: &Field,
        source: i64,
        add: &[i64],
        remove: &[i64],
    ) -> Result<bool, ApiError> {
        let mapped = |e: zn_sql::DbError| changes::db_error(&e, model, false);
        let table = link_table(field)?;
        let (s, t): (Ident, Ident) = (ident(LINK_SOURCE)?, ident(LINK_TARGET)?);
        let mut removed = 0;
        if !remove.is_empty() {
            let held = self.meter.reserve(remove.len());
            removed = self
                .tx
                .delete_links(&DeleteLinks {
                    tenant: self.caller.tenant(),
                    table: table.table.clone(),
                    source: s.clone(),
                    target: t.clone(),
                    source_id: source,
                    target_ids: remove.to_vec(),
                })
                .await
                .map_err(mapped)?;
            self.meter.answer(held, removed);
        }
        Ok(self.add_links(model, field, source, add).await? || removed > 0)
    }

    /// Adds the links of `source` to those of `add` it does not hold yet: one look-up of `add`
    /// among its links (never all of them) and one insert of the rest. `true` when it added one.
    async fn add_links(
        &self,
        model: &Model,
        field: &Field,
        source: i64,
        add: &[i64],
    ) -> Result<bool, ApiError> {
        if add.is_empty() {
            return Ok(false);
        }
        let table = link_table(field)?;
        let (s, t): (Ident, Ident) = (ident(LINK_SOURCE)?, ident(LINK_TARGET)?);
        let rows = self
            .tx
            .select(&Select {
                tenant: self.caller.tenant(),
                from: table.clone(),
                columns: vec![col(&t)?],
                filter: Cond::And(vec![
                    Cond::Cmp {
                        col: col(&s)?,
                        op: CmpOp::Eq,
                        value: Value::Int(source),
                    },
                    id_in(col(&t)?, add),
                ]),
                order: vec![],
                limit: None,
                offset: None,
            })
            .await?;
        let held: HashSet<i64> = rows.iter().filter_map(|r| int(r.first())).collect();
        let new: Vec<(i64, i64)> = add
            .iter()
            .filter(|id| !held.contains(id))
            .map(|&id| (source, id))
            .collect();
        let added = !new.is_empty();
        self.insert_links(model, field, new).await?;
        Ok(added)
    }

    /// Inserts the `(source, target)` links `pairs` of `field` (none held yet: new records', or the
    /// rest of an [`Writer::add_links`]), from any number of sources: one statement
    /// ([`zn_sql::query::InsertLinks`], two arrays) per `zn_sql::render::MAX_LINK_PAIRS` pairs.
    async fn insert_links(
        &self,
        model: &Model,
        field: &Field,
        pairs: Vec<(i64, i64)>,
    ) -> Result<(), ApiError> {
        if pairs.is_empty() {
            return Ok(());
        }
        if let Some(target) = field.target {
            self.point_at(target, pairs.iter().map(|(_, t)| *t))?;
        }
        let table = link_table(field)?;
        let held = self.meter.reserve(pairs.len());
        let added = self
            .tx
            .insert_links(&InsertLinks {
                tenant: self.caller.tenant(),
                table: table.table,
                source: ident(LINK_SOURCE)?,
                target: ident(LINK_TARGET)?,
                pairs,
            })
            .await
            .map_err(|e| changes::db_error(&e, model, false))?;
        self.meter.answer(held, added);
        Ok(())
    }
}

/// A credential error of the write path as an answer, keeping its `ZN-A5xx` code; a database
/// failure answers as every channel's ([`ApiError::db`]), so a lock wait or a lost deadlock is `409
/// ZN-H454` with `Retry-After`, not a `500` (#762).
pub(crate) fn auth_error(e: &zn_auth::AuthError) -> ApiError {
    use zn_auth::AuthError;
    use zn_sql::audit::AuditError;
    // `Audit(Append)` is defensive: a lock wait or a lost deadlock at the audit append comes back
    // as `AuthError::Database` (zn-auth's `store.rs` `write_error`), so today this arm sees only the
    // append's shape error (`DbError::Decode`), a `500` either way. It stays so a future path that
    // keeps the audit wrapper still answers as every channel does.
    if let AuthError::Database(db) | AuthError::Audit(AuditError::Append(db)) = e {
        return ApiError::db(db);
    }
    let status = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if status.is_server_error() {
        return ApiError::internal(&e.to_string());
    }
    let mut err = ApiError::new(status, e.code(), e.public_message());
    err.retry_after = e.retry_after();
    if let Some(p) = e.pointer() {
        err = err.at(p);
    }
    match e.fix() {
        Some(fix) => err.fix(fix),
        None => err,
    }
}

// ── Schedule pages: the first write of a page record must still match the page ──

/// The records a schedule page read and the condition they matched (its read scope and filter).
struct Guard {
    model: ModelRef,
    rows: Cond,
    /// Page records not yet updated or deleted: only their first write re-checks `rows`; it then
    /// holds the row lock until commit, so the record cannot change under the later ones.
    pending: HashSet<i64>,
    /// The answer for a guarded record still in scope that no longer matches `rows`; `None` answers
    /// like a missing record.
    refused: Option<Refused>,
}

/// Builds the answer for record `id` that no longer matches a guard's rows (an action's `when`).
pub(crate) type Refused = Box<dyn Fn(i64) -> ApiError + Send + Sync>;

impl Writer<'_> {
    /// From now on, the first update or delete of each of `ids` of `model` lands only on a row that
    /// still matches `rows` (with the write's own scope): a schedule page's filter, re-checked when it
    /// writes, so a record changed since the page read it (a quotation confirmed meanwhile) is left
    /// alone (`ZN-H406` or `ZN-H415`, retried). Other records of `model` go through their scope only.
    ///
    /// An action guards its records with its `when` the same way and passes `refused`: a record still
    /// in the caller's scope that no longer meets `when` (another request changed it since the check)
    /// gets that answer, so two concurrent runs never both apply.
    pub fn guard(&mut self, model: ModelRef, ids: &[i64], rows: Cond, refused: Option<Refused>) {
        self.guard = Some(Guard {
            model,
            rows,
            pending: ids.iter().copied().collect(),
            refused,
        });
    }

    /// `scope`'s rows that are not locked ([`Writer::unlocked`]), narrowed by the guard when record
    /// `id` of `model` is a page record not yet written.
    ///
    /// # Errors
    /// As [`Writer::unlocked`].
    fn guarded(&self, model: &Model, scope: &Scope, id: i64) -> Result<Cond, ApiError> {
        let mut rows = vec![scope.rows.clone()];
        if let Some(g) = &self.guard
            && g.model == model.handle()
            && g.pending.contains(&id)
        {
            rows.push(g.rows.clone());
        }
        rows.push(self.unlocked(model, &[id])?);
        Ok(Cond::And(rows))
    }

    /// Record `id` of `model` was written: its row is held until commit, the guard is done with it,
    /// and its lock no longer judges this write.
    fn unguard(&mut self, model: &Model, id: i64) {
        self.locks.wrote(model, &[id]);
        if let Some(g) = &mut self.guard
            && g.model == model.handle()
        {
            g.pending.remove(&id);
        }
    }

    /// Whether record `id` of `model` matches `rows`, seen from inside the transaction.
    async fn matches(&self, model: &Model, rows: Cond, id: i64) -> Result<bool, ApiError> {
        let found = self
            .tx
            .select(&Select {
                tenant: self.caller.tenant(),
                from: root(model)?,
                columns: vec![sys("id")?],
                filter: Cond::And(vec![rows, id_is(id)?]),
                order: vec![],
                limit: Some(1),
                offset: None,
            })
            .await?;
        Ok(!found.is_empty())
    }
}

impl Writer<'_> {
    /// The guard's own answer when record `id` of `model` is a guarded record not yet written that is
    /// still in `rows`, its scope's (so it no longer matches the guard's rows); `None` otherwise. One
    /// statement, only on this refusal path.
    async fn refusal(
        &self,
        model: &Model,
        rows: &Cond,
        id: i64,
    ) -> Result<Option<ApiError>, ApiError> {
        let Some(g) = &self.guard else {
            return Ok(None);
        };
        let Some(refused) = &g.refused else {
            return Ok(None);
        };
        if g.model != model.handle() || !g.pending.contains(&id) {
            return Ok(None);
        }
        if self.matches(model, rows.clone(), id).await? {
            Ok(Some(refused(id)))
        } else {
            Ok(None)
        }
    }
}

// ── Unique conflicts per row (request keys) ──

impl Writer<'_> {
    /// The rows this write created when one of its inserts met a unique rule (`23505`), for the
    /// per-row conflict probe after the rollback; empty otherwise.
    pub fn collided(&mut self) -> Vec<Created> {
        if self.collided {
            std::mem::take(&mut self.created)
        } else {
            Vec::new()
        }
    }
}

// ── One statement per model and field (links) and per model and scope (checks), rule 17 ──

impl Writer<'_> {
    /// Inserts the links of the new records `ids` (`drafts` in the same order): a new record holds
    /// no link yet, so insert only, every record's links of one field in one statement.
    async fn create_links(
        &self,
        model: &Model,
        drafts: &[Draft<'_>],
        ids: &[i64],
    ) -> Result<(), ApiError> {
        let mut links: Vec<(&Field, Vec<(i64, i64)>)> = Vec::new();
        for (draft, &id) in drafts.iter().zip(ids) {
            for (field, targets) in &draft.links {
                let pairs = targets.iter().map(|&t| (id, t));
                match links.iter_mut().find(|(f, _)| f.name == field.name) {
                    Some((_, all)) => all.extend(pairs),
                    None => links.push((field, pairs.collect())),
                }
            }
        }
        for (field, pairs) in links {
            self.insert_links(model, field, pairs).await?;
        }
        Ok(())
    }

    /// Fails with `403 ZN-H403` unless every record of `checks` (a model, the caller's scope of the
    /// operation that wrote it, its id) lies inside its scope, seen from inside the transaction: a
    /// caller cannot write a record out of its own reach. One statement per model and scope over
    /// all its ids (`id = ANY(...)`), whatever the number of records. A record gone by now counts
    /// as out of scope, so a write set checks a record it deletes before that delete instead
    /// (`ops::apply`, #702). The same statement checks that neither
    /// those records nor any record this write newly points at is being deleted by a delete job;
    /// when the count falls short, one more statement, on that path only, tells `409 ZN-H444` from
    /// a scope miss ([`Writer::being_deleted`]).
    ///
    /// The caller checks each written row runs ([`Written::fires`]) are judged by one more
    /// statement, sent in the same round trip as the first scope statement and only when one runs
    /// ([`callers::failing`]): it never raises, so a scope refusal still answers first, then the
    /// failing row at the lowest position answers `422 ZN-H950` (docs/decisions.md 2.2 "Caller
    /// checks").
    ///
    /// # Errors
    /// `ZN-H403`, `ZN-H444`, `ZN-H950`, a caller check that does not compile (`500`), database
    /// errors.
    pub async fn check_scopes(&self, written: &[Written<'_>]) -> Result<(), ApiError> {
        let taken = self.take_targets();
        let targets = free_targets(&taken)?;
        every_target_checked(written.len(), &targets)?;
        let judging = callers::failing(self.state, self.caller, written)?;
        let checks: Vec<(&Model, &Scope, i64)> =
            written.iter().map(|w| (w.model, w.scope, w.id)).collect();
        let judged = async {
            match &judging {
                Some(statement) => self.tx.failing(&statement.query).await.map(Some),
                None => Ok(None),
            }
        };
        let (scoped, judged) = tokio::join!(self.scopes_inside(&checks, &targets, &taken), judged);
        scoped?;
        if let (Some(statement), Some(found)) = (&judging, judged?)
            && let Some(refused) = statement.refusal(&found, written)
        {
            return Err(refused);
        }
        Ok(())
    }

    /// The scope half of [`Writer::check_scopes`]: one aggregate per model and scope.
    async fn scopes_inside(
        &self,
        checks: &[(&Model, &Scope, i64)],
        targets: &Cond,
        taken: &Targets,
    ) -> Result<(), ApiError> {
        for ((model, scope), ids) in scope_groups(checks) {
            // The ids are distinct (`scope_groups`), so all are inside when the count matches: one
            // row back whatever their number. Nothing written or newly pointed at may be a record a
            // delete job is deleting: the checks ride in the same statement.
            let filter = Cond::And(vec![
                scope.rows.clone(),
                id_in(sys("id")?, &ids),
                free_row(model)?,
                targets.clone(),
            ]);
            let rows = self
                .tx
                .aggregate(&Aggregate {
                    tenant: self.caller.tenant(),
                    from: root(model)?,
                    group_by: vec![],
                    measures: vec![(Agg::Count, None)],
                    filter,
                    limit: None,
                })
                .await?;
            let inside = int(rows.first().and_then(|r| r.first()));
            if inside != i64::try_from(ids.len()).ok() {
                let deleting = self.being_deleted(model, &ids, Some(taken)).await?;
                return Err(deleting.unwrap_or_else(out_of_scope));
            }
        }
        Ok(())
    }
}

/// `checks` grouped by model and scope, in the order each group first appears, each group's ids
/// once in that order.
fn scope_groups<'c, 'm>(
    checks: &'c [(&'m Model, &'c Scope, i64)],
) -> Vec<((&'m Model, &'c Scope), Vec<i64>)> {
    let keyed: Vec<((&Model, &Scope), i64)> =
        checks.iter().map(|&(m, s, id)| ((m, s), id)).collect();
    grouped(&keyed, |(m, s), (n, t)| {
        m.handle() == n.handle() && (std::ptr::eq(*s, *t) || s.rows == t.rows)
    })
}

/// `items` grouped by `same` keys, in the order each group first appears, each group's ids once in
/// the order they first appear.
fn grouped<K: Copy>(items: &[(K, i64)], same: impl Fn(&K, &K) -> bool) -> Vec<(K, Vec<i64>)> {
    let mut groups: Vec<(K, Vec<i64>, HashSet<i64>)> = Vec::new();
    for &(key, id) in items {
        match groups.iter_mut().find(|(k, ..)| same(k, &key)) {
            Some((_, ids, seen)) => {
                if seen.insert(id) {
                    ids.push(id);
                }
            }
            None => groups.push((key, vec![id], HashSet::from([id]))),
        }
    }
    groups.into_iter().map(|(k, ids, _)| (k, ids)).collect()
}

// ── Runs: consecutive updates or deletes of one model in two statements (rule 17) ──

/// The rows of one update op of a run: its record and its changes.
pub(crate) type RunRow<'r, 'c> = (i64, &'r Changes<'c>);

/// How a run was applied: written together, or op by op and why (counted by `ops::RunMeter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ran {
    Together,
    /// A static reason, known before anything was sent (docs/decisions.md 2.3 "Writes in runs").
    Static,
    /// The locking read left out a row another transaction holds.
    Skipped,
    /// The locking read missed a row that is gone or no longer matches, or the write found one
    /// no longer matching (its scope or guard reads another table that changed in between).
    Mismatch,
    /// A value names a record the caller cannot read.
    Unreadable,
    /// The transaction set its savepoints already ([`zn_sql::db::SAVEPOINTS`]).
    Savepoints,
    /// The run's own deletes change a stored value its rule reads, so each delete is judged after
    /// the one before it (known before anything was sent).
    Unsettled,
}

/// The savepoint a run's locking read sets, so a run that goes op by op gives its locks back. A
/// transaction sets at most [`zn_sql::db::SAVEPOINTS`]; its later runs go op by op.
const RUN_SAVEPOINT: &str = "zn_run";

/// The fields an update writing `changes` notes for logic: its own, the three the server bumps,
/// which computes may read, and the series dates `filled`.
fn run_names<'f>(changes: &Changes<'_>, filled: impl Iterator<Item = &'f str>) -> BTreeSet<String> {
    let mut written = changes.names();
    written.extend(["version", "updated_at", "updated_by"].map(String::from));
    written.extend(filled.map(str::to_owned));
    written
}

/// The series dates the updates `rows` of `model` (all writing the same fields) may fill on any of
/// them ([`Changes::may_fill`]), each numbered field's once. Stops at the row that completes those
/// their fields can fill, and reads no row when they can fill none.
fn run_fills<'m>(model: &'m Model, rows: &[RunRow<'_, '_>]) -> Vec<DateFill<'m>> {
    let Some((_, first)) = rows.first() else {
        return Vec::new();
    };
    let writes = |name: &str| first.fields.iter().any(|f| f.name == name);
    let all = model
        .date_fills_of(writes)
        .filter(|fill| !writes(&fill.date.name))
        .count();
    let mut fills: Vec<DateFill<'_>> = Vec::with_capacity(all);
    for (_, changes) in rows {
        if fills.len() == all {
            break;
        }
        for fill in changes.may_fill(model) {
            if !fills.iter().any(|f| f.number.name == fill.number.name) {
                fills.push(fill);
            }
        }
    }
    fills
}

/// What an update reads of its records beside their versions, before it writes them, in this order:
/// the old values of the references it writes (each with its place in the changes), and the fields
/// that tell which series dates it fills ([`DateFill::reads`]). Columns of the read the update makes
/// anyway, so no statement more.
struct Olds<'c, 'm> {
    refs: Vec<(usize, &'c Field)>,
    reads: Vec<&'m Field>,
    /// The series dates they may fill, on any of their records ([`run_fills`]): not read, but counted
    /// as written when their lock is chosen ([`Olds::names`]).
    dates: Vec<&'m str>,
}

impl<'c, 'm> Olds<'c, 'm> {
    /// Those of the updates `rows` of `model`, all writing the same fields.
    fn of(model: &'m Model, rows: &[RunRow<'_, 'c>]) -> Self {
        let fills = run_fills(model, rows);
        Self {
            refs: rows
                .first()
                .map_or_default(|(_, changes)| ref_columns(changes)),
            reads: DateFill::reads(&fills),
            dates: fills.iter().map(|f| f.date.name.as_str()).collect(),
        }
    }

    /// The fields an update writing `changes` may write ([`run_names`]), every series date it may fill
    /// among them: which it does fill is known only from the read that takes its lock.
    fn names(&self, changes: &Changes<'_>) -> BTreeSet<String> {
        run_names(changes, self.dates.iter().copied())
    }

    /// Their columns, in order.
    fn columns(&self) -> Result<Vec<Col>, ApiError> {
        let refs = self.refs.iter().map(|&(_, f)| f);
        refs.chain(self.reads.iter().copied())
            .map(|f| match f.column() {
                Some(c) => col(c),
                None => Err(ApiError::internal(&format!("{} has no column", f.name))),
            })
            .collect()
    }

    /// The series dates the update `changes` of a record fills, `old` holding what was read of it: of
    /// those it may fill, the ones [`DateFill::fills`] says it does, each once. A record that holds a
    /// number outside the format and no date is filled nothing: its draw skips it.
    fn filled(
        &self,
        model: &'m Model,
        changes: &Changes<'_>,
        old: &[Option<Value>],
    ) -> Vec<&'m str> {
        let old = old.get(self.refs.len()..).unwrap_or_default();
        let unset = |field: &Field| {
            let mut read = self.reads.iter().zip(old);
            read.any(|(f, was)| f.name == field.name && was.is_none())
        };
        let mut filled: Vec<&str> = Vec::new();
        for fill in changes.may_fill(model).filter(|f| f.fills(unset)) {
            if !filled.contains(&fill.date.name.as_str()) {
                filled.push(&fill.date.name);
            }
        }
        filled
    }

    /// [`Olds::filled`] over the rows of a run, `locked` holding what its locking read answered.
    fn run_filled(&self, model: &'m Model, rows: &[RunRow<'_, '_>], locked: &Locked) -> Filled<'m> {
        let mut filled = Filled::new();
        if self.reads.is_empty() {
            return filled;
        }
        for (id, changes) in rows {
            let old = locked.get(id).map_or(&[][..], |(_, old)| old.as_slice());
            for date in self.filled(model, changes, old) {
                filled.entry(date).or_default().insert(*id);
            }
        }
        filled
    }
}

/// The rows a run's locking read locked ([`Writer::lock_run`]): each one's version and, for an
/// update, its [`Olds`].
type Locked = BTreeMap<i64, (i64, Vec<Option<Value>>)>;

impl Writer<'_> {
    /// The rows the update ops `rows` of `model` (in op order, every id distinct) may write as one
    /// run ([`Writer::update_run`]: one locking read of their ids and versions that never waits, then
    /// one `UPDATE ... FROM (VALUES ...)` bumping each version), or `None` when the run could answer
    /// otherwise than its ops applied one at a time ([`Writer::update`]): fewer than two rows, a
    /// principal record (its login renames a credential), links, another field set, a field of a
    /// unique rule (Postgres checks those row by row, so the order of the rows would matter), a
    /// required field set empty (`ZN-H410` from one row and `ZN-H409` from another would answer by
    /// the order Postgres meets them, one at a time by op order), a logic path that walks back through
    /// the model twice ([`walks_back_twice`], over every field the run notes), or a scope or guard
    /// that reads the model's own table. The caller then applies the ops one at a time, which gives
    /// exactly the answers, codes and pointers of that path. Sends nothing.
    ///
    /// # Errors
    /// An id that is not a valid name (never).
    pub fn update_run_rows(
        &self,
        model: &Model,
        scope: &Scope,
        rows: &[RunRow<'_, '_>],
    ) -> Result<Option<Cond>, ApiError> {
        let Some(((_, first), rest)) = rows.split_first() else {
            return Ok(None);
        };
        let uniques: BTreeSet<&str> = model
            .constraints
            .iter()
            .filter_map(|c| match c {
                Constraint::Unique { fields, .. } => Some(fields.iter().map(String::as_str)),
                _ => None,
            })
            .flatten()
            .collect();
        // The series dates the run may fill count as written: a path or a lock may read one.
        let names = run_names(
            first,
            run_fills(model, rows).iter().map(|f| f.date.name.as_str()),
        );
        if rest.is_empty()
            || self.is_principal(model)
            || rows.iter().any(|(_, c)| {
                !c.links.is_empty() || !c.children.is_empty() || c.columns != first.columns
            })
            || first
                .fields
                .iter()
                .any(|f| uniques.contains(f.name.as_str()))
            || rows.iter().any(|(_, c)| {
                c.fields
                    .iter()
                    .zip(&c.values)
                    .any(|(f, v)| f.required && v.is_none())
            })
            || walks_back_twice(
                self.state.plan().watches(model.handle()),
                model.handle(),
                &names,
            )
            || sequence::numbered(model)?
                .iter()
                .any(|(_, n)| numbering::moves_series(n, &first.columns))
        {
            return Ok(None);
        }
        let ids: Vec<i64> = rows.iter().map(|(id, _)| *id).collect();
        if self.updates_change_lock(model, &ids, &names)? {
            return Ok(None);
        }
        let filter = self.run_rows(model, scope, &ids)?;
        Ok((!reads_any(&filter, &[&model.table])).then_some(filter))
    }

    /// The most of `rows` one update inside `filter` binds ([`zn_sql::render::update_rows_max`]:
    /// each row its id, its values and the three the server bumps, the condition once). A run is cut
    /// there, so a run of any length binds no more than Postgres takes.
    ///
    /// # Errors
    /// The update would not render (never for rows [`Writer::update_run_rows`] took).
    pub fn update_run_max(
        &self,
        model: &Model,
        filter: Cond,
        rows: &[RunRow<'_, '_>],
    ) -> Result<usize, ApiError> {
        let Some(first) = rows.first() else {
            return Ok(0);
        };
        let (q, _) = self.run_update(model, filter, std::slice::from_ref(first), |_| Some(0))?;
        zn_sql::render::update_rows_max(&q)
            .map_err(|e| ApiError::internal(&format!("a run's update: {e}")))
    }

    /// The update of the run `rows` of `model` inside `filter`, each row's version the one `version`
    /// gives plus one.
    fn run_update(
        &self,
        model: &Model,
        filter: Cond,
        rows: &[RunRow<'_, '_>],
        version: impl Fn(i64) -> Option<i64>,
    ) -> Result<(Update, Vec<Fit>), ApiError> {
        let Some((_, first)) = rows.first() else {
            return Err(ApiError::internal("a run without rows"));
        };
        let mut columns = first.columns.clone();
        columns.extend([
            ident("version")?,
            ident("updated_at")?,
            ident("updated_by")?,
        ]);
        let now = Value::Timestamp(clock::instant(SystemTime::now()));
        let user = self.caller.user.map(Value::Int);
        let mut values = Vec::with_capacity(rows.len());
        for (id, changes) in rows {
            let Some(current) = version(*id) else {
                return Err(ApiError::internal("a locked run row has no version"));
            };
            let mut row = changes.values.clone();
            row.extend([
                Some(Value::Int(current + 1)),
                Some(now.clone()),
                user.clone(),
            ]);
            values.push((*id, row));
        }
        let ids: Vec<i64> = values.iter().map(|(id, _)| *id).collect();
        let (money, deferred) = money_checked(
            self.state.registry(),
            model,
            &columns,
            values.iter().map(|(_, row)| row.as_slice()),
            MoneyWrite::Update,
            |f| self.later(model, f, &ids),
        )?;
        let update = Update {
            tenant: self.caller.tenant(),
            from: root(model)?,
            columns,
            computed: Vec::new(),
            rows: values,
            filter,
            old: Vec::new(),
            money,
        };
        Ok((update, deferred))
    }

    /// Writes the run `rows` of `model` inside `filter` ([`Writer::update_run_rows`]) and answers the
    /// series dates it filled, each with its records, as [`Writer::update`] does for one; or says why
    /// it goes op by op, with nothing written, every lock of its read given back and nothing its
    /// notes made due kept: a row is not there, no longer matches or another transaction holds it,
    /// or the update met fewer rows than the read locked ([`Writer::unwrite`]).
    ///
    /// # Errors
    /// Write errors, logic failures, database errors.
    pub async fn update_run<'m>(
        &mut self,
        model: &'m Model,
        filter: Cond,
        rows: &[RunRow<'_, '_>],
    ) -> Result<Result<Filled<'m>, Ran>, ApiError> {
        let Some((_, first)) = rows.first() else {
            return Ok(Err(Ran::Static));
        };
        self.touched.insert(model.id.clone());
        let ids: Vec<i64> = rows.iter().map(|(id, _)| *id).collect();
        self.settle_lock(model, &ids).await?;
        let olds = Olds::of(model, rows);
        let lock = zn_logic::written_lock(self.taken_alone(model, &olds.names(first)));
        let versions = match self
            .lock_run(model, &filter, &ids, (Some(&olds), lock))
            .await?
        {
            Ok(versions) => versions,
            Err(ran) => return Ok(Err(ran)),
        };
        let filled = olds.run_filled(model, rows, &versions);
        let names = Change::Fields(run_names(first, std::iter::empty()));
        self.effects.mark();
        self.effects
            .note_filling(model.handle(), &ids, &names, &filled)
            .await
            .map_err(fault)?;
        let (q, deferred) =
            self.run_update(model, filter, rows, |id| versions.get(&id).map(|(v, _)| *v))?;
        let numbered = sequence::numbered(model)?;
        let fills = numbering::update_fills(numbered.iter().map(|(_, n)| n), &q.columns);
        let held = self.meter.reserve(ids.len());
        let affected = self
            .tx
            .update_filling(&q, &fills)
            .await
            .map_err(|e| self.write_error(&e, model, false))?;
        self.meter.answer(held, affected);
        if usize::try_from(affected).ok() != Some(ids.len()) {
            return Ok(Err(self.unwrite().await?));
        }
        for (_, n) in numbered {
            let due: Vec<i64> = rows
                .iter()
                .filter(|(_, c)| numbering::update_picks(&n, &c.columns, &c.values))
                .map(|(id, _)| *id)
                .collect();
            self.numbering.add(&model.table, n, &due, Vec::new());
        }
        self.effects.keep();
        self.refit(model, &q, &deferred);
        for (id, changes) in rows {
            self.unguard(model, *id);
            let old = versions.get(id).map_or(&[][..], |(_, old)| old.as_slice());
            self.point_at_changed(model, &olds.refs, old, &changes.values)?;
        }
        self.effects
            .note_filling(model.handle(), &ids, &names, &filled)
            .await
            .map_err(fault)?;
        Ok(Ok(filled))
    }

    /// Deletes the records `ids` of `model`, in op order, as one run: one locking read that never
    /// waits, then one delete. Op by op instead, with nothing deleted and every lock of the read
    /// given back, whenever the run could answer otherwise than its ops applied one at a time
    /// ([`Writer::delete`]): fewer than two ids, a principal record (its credential goes with it), a
    /// model whose deletes reach its own rows (a reference of the model to the rows its deletes
    /// remove, a cascade back to it, a restricting reference among them, [`run_deletes`]), a scope or
    /// guard that reads a table the deletes change, one that reads a stored compute the deletes set
    /// off ([`Writer::deletes_change`]), the lock of a record they reach that reads either
    /// ([`Writer::reached_apart`]), a row that is not there, no longer matches, or
    /// that another transaction holds, or a delete that met fewer rows than the read locked
    /// ([`Writer::unwrite`]). Every id is distinct.
    ///
    /// # Errors
    /// `ZN-H417` still referenced or a delete reaches a locked record, logic failures, database errors.
    pub async fn delete_run(
        &mut self,
        model: &Model,
        scope: &Scope,
        ids: &[i64],
    ) -> Result<Ran, ApiError> {
        if ids.len() < 2 || self.is_principal(model) {
            return Ok(Ran::Static);
        }
        self.touched.insert(model.id.clone());
        let Some(written) = run_deletes(self.state.registry(), self.state.plan(), model) else {
            return Ok(Ran::Static);
        };
        // A record a delete job is deleting is left out, so the run goes op by op and that op answers.
        let filter = Cond::And(vec![self.run_rows(model, scope, ids)?, free_row(model)?]);
        let written: Vec<&Ident> = written.iter().collect();
        if reads_any(&filter, &written) {
            return Ok(Ran::Static);
        }
        if self.deletes_change(model, model, &filter)? {
            return Ok(Ran::Unsettled);
        }
        let reached = self.reached_locks(model)?;
        if let Some(apart) = self.reached_apart(model, &reached, &written)? {
            return Ok(apart);
        }
        self.settle_judged(model, &filter, ids).await?;
        self.settle_reached(&reached).await?;
        let held = self
            .lock_run(model, &filter, ids, (None, RowLock::Update))
            .await?;
        if let Err(ran) = held {
            return Ok(ran);
        }
        self.effects.mark();
        // A run never reaches its own model (`run_deletes`), so no root is charged twice.
        let cascaded = self
            .effects
            .deleting(model.handle(), ids, &self.locks.kept(&reached))
            .await
            .map_err(fault)?;
        let held = self.meter.reserve(walk_rows(ids.len(), cascaded));
        let deleted = self
            .tx
            .delete(&Delete {
                tenant: self.caller.tenant(),
                from: root(model)?,
                ids: ids.to_vec(),
                filter,
            })
            .await
            .map_err(|e| self.write_error(&e, model, true))?;
        self.meter.answer(held, answered(deleted, cascaded));
        if usize::try_from(deleted).ok() != Some(ids.len()) {
            return self.unwrite().await;
        }
        self.effects.keep();
        for id in ids {
            self.unguard(model, *id);
        }
        Ok(Ran::Together)
    }

    /// The rows a run of `ids` of `model` may write: `scope`'s that are not locked, and the guard's
    /// for the ids still pending, as [`Writer::guarded`] narrows each one.
    fn run_rows(&self, model: &Model, scope: &Scope, ids: &[i64]) -> Result<Cond, ApiError> {
        let mut parts = vec![scope.rows.clone()];
        if let Some(g) = &self.guard
            && g.model == model.handle()
        {
            let pending: Vec<i64> = ids
                .iter()
                .copied()
                .filter(|id| g.pending.contains(id))
                .collect();
            if pending.len() == ids.len() {
                parts.push(g.rows.clone());
            } else if !pending.is_empty() {
                parts.push(Cond::Or(vec![
                    Cond::In {
                        col: sys("id")?,
                        values: pending.into_iter().map(Value::Int).collect(),
                        negated: true,
                    },
                    g.rows.clone(),
                ]));
            }
        }
        parts.push(self.unlocked(model, ids)?);
        Ok(Cond::And(parts))
    }

    /// Locks the rows of `ids` that match `rows` and that no other transaction holds, lowest id
    /// first, without waiting, after a savepoint sent with the read: their versions by id, with their
    /// values of the columns `olds`, in order (an update run), or only their ids (`olds` `None`, a
    /// delete run). `lock`: an update run locks `FOR NO KEY UPDATE` as its `UPDATE` does, or
    /// `FOR UPDATE` when it takes its rows alone ([`Writer::taken_alone`]); a delete run `FOR UPDATE` as
    /// its `DELETE` does. A row a concurrent insert points at is then skipped, never waited for by the
    /// run. When a row is missing, rolls back to
    /// the savepoint, so the ops that then go one at a time hold no lock the read took (a lock taken
    /// earlier in the transaction stays, as it would op by op), and says why: a row a plain read,
    /// sent with the rollback, still sees under `rows` was held by another transaction (`Skipped`),
    /// else it is gone or no longer matches (`Mismatch`). Once the transaction set its savepoints
    /// ([`zn_sql::db::SAVEPOINTS`]) it locks nothing (`Savepoints`).
    async fn lock_run(
        &mut self,
        model: &Model,
        rows: &Cond,
        ids: &[i64],
        (olds, lock): (Option<&Olds<'_, '_>>, RowLock),
    ) -> Result<Result<Locked, Ran>, ApiError> {
        let versions = olds.is_some();
        let mut columns = vec![sys("id")?];
        if let Some(olds) = olds {
            columns.push(sys("version")?);
            columns.extend(olds.columns()?);
        }
        let mut read = Select {
            tenant: self.caller.tenant(),
            from: root(model)?,
            columns,
            filter: Cond::And(vec![rows.clone(), id_in(sys("id")?, ids)]),
            order: vec![OrderBy {
                col: sys("id")?,
                dir: Dir::Asc,
                nulls_first: false,
            }],
            // Bounded by `ids`, at most the pool's lock cap (`ops::apply` splits runs there).
            limit: None,
            offset: None,
        };
        let savepoint = ident(RUN_SAVEPOINT)?;
        let Some(found) = self
            .tx
            .savepoint_then_select_skip_locked(&savepoint, &read, lock)
            .await?
        else {
            return Ok(Err(Ran::Savepoints));
        };
        // A row without its version is left out, so the run falls back to one op at a time.
        let locked: Locked = found
            .iter()
            .filter_map(|r| {
                let id = int(r.first())?;
                let version = if versions { int(r.get(1))? } else { 0 };
                let old = r.get(2..).map_or_default(<[_]>::to_vec);
                Some((id, (version, old)))
            })
            .collect();
        if locked.len() == ids.len() {
            return Ok(Ok(locked));
        }
        read.columns.truncate(1);
        read.order.clear();
        let held = self
            .tx
            .rollback_to_savepoint_then_select(&savepoint, &read)
            .await?
            .iter()
            .filter_map(|r| int(r.first()))
            .any(|id| !locked.contains_key(&id));
        Ok(Err(if held { Ran::Skipped } else { Ran::Mismatch }))
    }

    /// A locked run's write met fewer rows than its read locked: its scope or guard reads another
    /// table (only the tables the run writes are left out, [`reads_any`]), and a commit between the
    /// read and the write, which runs on a newer snapshot, took a row out. Rolls back to the run's
    /// savepoint, set before the read, so the part written is undone and the read's locks go back,
    /// and takes back what its notes made due ([`Effects::undo`]); the run then goes op by op
    /// (`Mismatch`), whose answer is the first failing op's, as for a row the read missed
    /// (docs/decisions.md 2.3 "Writes in runs", "A short write").
    async fn unwrite(&mut self) -> Result<Ran, ApiError> {
        self.tx
            .rollback_to_savepoint(&ident(RUN_SAVEPOINT)?)
            .await?;
        self.effects.undo();
        Ok(Ran::Mismatch)
    }
}

/// Whether a logic path among `watches` (those of `model`) that `written` fields trigger reads the model's rows at two of
/// its steps (a reference of the model to itself on the way, or a path through another model and
/// back). Walking back from one record of a run then meets the fields an earlier op of the run
/// wrote on another record, so the records it makes due could depend on the op order; with one
/// step on the model, each record's walk reads only its own row, and noting the run's records
/// before and after the run makes exactly the records due that its ops one at a time make due.
fn walks_back_twice(watches: &[Watch], model: ModelRef, written: &BTreeSet<String>) -> bool {
    watches.iter().any(|w| {
        w.triggers.iter().any(|t| written.contains(t))
            && w.hops
                .first()
                .map(|h| h.from)
                .into_iter()
                .chain(w.hops.iter().map(|h| h.to))
                .filter(|m| *m == model)
                .count()
                > 1
    })
}

/// Whether `cond` reads one of `tables` in a subquery (a related-record path or rule).
pub(crate) fn reads_any(cond: &Cond, tables: &[&Ident]) -> bool {
    match cond {
        Cond::And(parts) | Cond::Or(parts) => parts.iter().any(|c| reads_any(c, tables)),
        Cond::Not(c) => reads_any(c, tables),
        Cond::Exists(e) => tables.contains(&&e.from.table) || reads_any(&e.filter, tables),
        Cond::True
        | Cond::False
        | Cond::Cmp { .. }
        | Cond::Local { .. }
        | Cond::In { .. }
        | Cond::IsNull { .. }
        | Cond::Like { .. }
        | Cond::Row { .. }
        | Cond::RowIn { .. } => false,
        // A delete job term counts as reading every table: the stricter answer runs op by op.
        Cond::Cascade(_) => true,
    }
}

/// The tables a delete of rows of `model` changes (its own, those its `cascade` references reach,
/// those whose references to them it empties, their link tables), when deleting them together
/// answers as deleting them one at a time does; `None` otherwise: when `model` itself references
/// one of those models (a delete would change a later row of the run), a `cascade` leads back to
/// `model`, or one of those models restricts deletes of another (the row order would decide).
/// Reads only the fields pointing at the models it reaches ([`Plan::referring`]) and their own
/// links, never the whole registry (#942).
fn run_deletes(registry: &Registry, plan: &Plan, model: &Model) -> Option<Vec<Ident>> {
    walk_deletes(registry, plan, model, &mut 0)
}

/// [`run_deletes`], counting in `visits` each field it reads.
fn walk_deletes(
    registry: &Registry,
    plan: &Plan,
    model: &Model,
    visits: &mut usize,
) -> Option<Vec<Ident>> {
    let field = |(m, i): FieldAt| {
        registry
            .get(m)
            .and_then(|other| other.fields().get(i).map(|f| (other, f)))
    };
    let mut reached: Vec<ModelRef> = vec![model.handle()];
    let mut inside: HashSet<ModelRef> = HashSet::from([model.handle()]);
    let mut i = 0;
    while let Some(&target) = reached.get(i) {
        i += 1;
        for &at in plan.referring(target) {
            *visits += 1;
            let Some((other, f)) = field(at) else {
                continue;
            };
            if let FieldKind::Ref {
                on_delete: OnDelete::Cascade,
                ..
            } = f.kind
            {
                if other.handle() == model.handle() {
                    return None;
                }
                if inside.insert(other.handle()) {
                    reached.push(other.handle());
                }
            }
        }
    }
    let mut tables: Vec<Ident> = Vec::new();
    let mut add = |t: &Ident| {
        if !tables.contains(t) {
            tables.push(t.clone());
        }
    };
    // The fields that may act: every reference or link into a reached model, and the links of a
    // reached model, in registry model then field order (the order of the answer).
    let mut acting: Vec<FieldAt> = Vec::new();
    for m in &reached {
        acting.extend_from_slice(plan.referring(*m));
        if let Some(m) = registry.get(*m) {
            add(&m.table);
            for (k, f) in m.fields().iter().enumerate() {
                *visits += 1;
                if let (FieldKind::RefMany { .. }, Storage::Link(_), Some(_)) =
                    (&f.kind, &f.storage, f.target)
                {
                    acting.push((m.handle(), k));
                }
            }
        }
    }
    acting.sort_unstable();
    acting.dedup();
    for at in acting {
        *visits += 1;
        let Some((other, f)) = field(at) else {
            continue;
        };
        let Some(target) = f.target else { continue };
        let into = inside.contains(&target);
        match (&f.kind, &f.storage) {
            (FieldKind::Ref { on_delete, .. }, _) if into => {
                if other.handle() == model.handle()
                    || (inside.contains(&other.handle()) && *on_delete == OnDelete::Restrict)
                {
                    return None;
                }
                if *on_delete == OnDelete::SetNull {
                    add(&other.table);
                }
            }
            (FieldKind::RefMany { .. }, Storage::Link(link))
                if into || inside.contains(&other.handle()) =>
            {
                add(link);
            }
            _ => {}
        }
    }
    Some(tables)
}

// ── gapless numbering | docs/decisions.md 7.17 ──
impl Writer<'_> {
    /// The numbered fields of `model` for a create of `rows`: the rows due for each one's number,
    /// and the series dates to fill (each date field written by every row, `None` where not given).
    /// A number given by a row needs `sequence.manage`.
    ///
    /// # Errors
    /// `403 ZN-H810` for a number given by a caller who does not manage sequences; a broken
    /// declaration (`500`).
    #[allow(
        clippy::type_complexity,
        reason = "the three parts a create threads through its insert, named at the call"
    )]
    fn numbering_rows<'m>(
        &self,
        model: &'m Model,
        drafts: &[Draft<'_>],
        rows: &mut [NewRow],
    ) -> Result<
        (
            Vec<(&'m Field, zn_sql::sequence::Numbered)>,
            Vec<Vec<bool>>,
            Vec<zn_sql::sequence::InsertFill>,
        ),
        ApiError,
    > {
        let numbered = sequence::numbered(model)?;
        let mut due = Vec::with_capacity(numbered.len());
        let mut fills = Vec::new();
        for (field, n) in &numbered {
            let given = |r: usize| matches!(rows[r].values.get(&field.name), Some(Some(_)));
            if let Some(r) = (0..rows.len()).find(|r| given(*r))
                && !sequence::manages(self.state, self.caller)?
            {
                let at = drafts.get(r).map_or("/values", |d| d.at.as_str());
                let refused = sequence::explicit_refused(model, field, at);
                self.state.sequence_meter().refused(&refused);
                return Err(refused);
            }
            let when = field.sequence_when();
            let (d, filled) = numbering::create_due(
                n,
                rows.len(),
                |r| when.and_then(|w| rows[r].values.get(w)),
                given,
                &mut fills,
            );
            if let (true, Some(date)) = (filled, field.sequence_date()) {
                for row in rows.iter_mut() {
                    row.values.entry(date.to_owned()).or_insert(None);
                }
            }
            due.push(d);
        }
        Ok((numbered, due, fills))
    }

    /// Notes the created `ids` due for a number, the numbers their rows gave (kept when they match
    /// the format) and, for the write's `sequence.explicit` record, which rows gave one.
    fn note_created(
        &mut self,
        model: &Model,
        numbered: Vec<(&Field, zn_sql::sequence::Numbered)>,
        due: &[Vec<bool>],
        rows: &[NewRow],
        ids: &[i64],
    ) {
        for ((field, n), due) in numbered.into_iter().zip(due) {
            let given = |r: usize| {
                rows.get(r)
                    .and_then(|r| r.values.get(&field.name)?.as_ref())
            };
            let (gave, kept) = self.numbering.created(&model.table, n, (due, ids), given);
            self.numbering
                .give(self.caller.user, &model.id, &field.name, &gave, kept);
        }
    }

    /// Whether record `id` of `model` is still inside `scope` and the guard at `version`: an update
    /// it then refused met its series guard (`ZN-H812`).
    async fn still_at(
        &self,
        model: &Model,
        scope: &Scope,
        id: i64,
        version: i64,
    ) -> Result<bool, ApiError> {
        let rows = self
            .tx
            .select(&Select {
                tenant: self.caller.tenant(),
                from: root(model)?,
                columns: vec![sys("version")?],
                filter: Cond::And(vec![
                    self.guarded(model, scope, id)?,
                    id_is(id)?,
                    Cond::Cmp {
                        col: sys("version")?,
                        op: CmpOp::Eq,
                        value: Value::Int(version),
                    },
                ]),
                order: vec![],
                limit: Some(1),
                offset: None,
            })
            .await?;
        Ok(!rows.is_empty())
    }

    /// What this write numbers at its commit, taken out of the writer.
    pub fn numbering(&mut self) -> Numbering {
        std::mem::take(&mut self.numbering)
    }

    /// Draws now, and appends the audit records of what the write did to user records (as coming
    /// through `job`, 7.7) after the bump ending the sessions of the users it turned off (7.7
    /// "Ending sessions"), in one wave of their own: for a transaction its caller commits (a
    /// schedule page). Nothing is sent when there is neither.
    ///
    /// # Errors
    /// `409 ZN-H812` a record to number without a series date or keeping a number of another period,
    /// `409 ZN-S351` a counter at its maximum, `500` an audit record refused (its `ZN-A56x` in the
    /// log), database errors.
    pub async fn draw_now(&mut self) -> Result<(), ApiError> {
        let numbering = self.numbering();
        let audits = self.audits("job");
        let tenant = self.caller.tenant();
        let draw = if numbering.is_empty() {
            None
        } else {
            let item = numbering::draw_item(&numbering.draw(tenant))
                .map_err(|e| ApiError::internal(&format!("the draw: {e}")))?;
            Some(item)
        };
        let bump = audits.revoke(tenant)?;
        let appends = audits
            .appends(tenant, self.state.audit_body())
            .map_err(|e| ApiError::internal(&e.to_string()))?;
        let (items, drawn) = now_items(draw, bump, appends);
        // The draw's numbers are counted once sent (its job commits after it), a refusal by
        // its reason (#557).
        match super::key::sent(self.tx, items, drawn).await {
            Ok(answer) => {
                super::key::counted(self.state, answer);
                Ok(())
            }
            Err(e) => {
                let answer = now_failed(&e, drawn);
                if e.at.is_some() && e.at == drawn {
                    self.state.sequence_meter().refused(&answer);
                }
                Err(answer)
            }
        }
    }
}

// ── The attach guard rides the write's first statement | filestore step 3b ──

impl Writer<'_> {
    /// The next create or update checks the file ids of `attaching` inside its first statement's
    /// round trip (docs/decisions.md 7.8 "Attaching a file").
    pub fn attach(&mut self, attaching: Option<Attaching>) {
        self.attaching = attaching;
    }

    /// `write` sent together with the pending attach guard, if any (both awaited at once ride one
    /// round trip; the guard, sent first, answers first): the guard's refusal (`422 ZN-F246`) wins
    /// over `write`'s own result, which then only says the transaction failed.
    async fn attached<T>(
        &mut self,
        write: impl Future<Output = Result<T, zn_sql::DbError>>,
    ) -> Result<Result<T, zn_sql::DbError>, ApiError> {
        let Some(attaching) = self.attaching.take() else {
            return Ok(write.await);
        };
        let (checked, written) = tokio::join!(self.tx.guard(attaching.guard()), write);
        match checked {
            Ok(()) => Ok(written),
            Err(e) => Err(attaching.answer(&e).unwrap_or_else(|| ApiError::db(&e))),
        }
    }
}

// ── Audit records of writes to user records | docs/decisions.md 7.7 "As built (AUDIT-1, the user writers)" ──

impl Writer<'_> {
    /// The audit records of what this write did to user records, taken out of the writer, as
    /// coming through `via` (`api`, `action`, `job`): appended at its commit ([`super::key::commit`]).
    pub fn audits(&mut self, via: &'static str) -> UserAudits {
        let fresh = UserAudits::new(self.caller.user).for_operator(self.caller.operator());
        std::mem::replace(&mut self.audits, fresh).via(via)
    }

    /// Whether `field` of `model` is the principal's role links.
    fn is_roles(&self, model: &Model, field: &Field) -> bool {
        self.state
            .registry()
            .principal()
            .is_some_and(|p| p.model == model.handle() && p.roles == field.name)
    }

    /// The column of the principal's active marker and its new value, when `changes` write it on a
    /// record of the principal model (a null value is not active).
    fn active_written(&self, model: &Model, changes: &Changes<'_>) -> Option<(Ident, bool)> {
        let p = self.state.registry().principal()?;
        if p.model != model.handle() {
            return None;
        }
        changes
            .fields
            .iter()
            .zip(&changes.values)
            .find(|(f, _)| f.name == p.active)
            .and_then(|(f, v)| {
                let now = matches!(v, Some(Value::Bool(true)));
                f.column().map(|c| (c.clone(), now))
            })
    }

    /// The version of record `id` of `model` inside `scope` (`None`: not there), read with the old
    /// value of the user's active marker when the write sets it (`active`, the column and its new
    /// value) and the old login when it writes that (`login`, its column), in the same statement,
    /// so their audit records are written only when a value changes; `false` and `None` when not
    /// read. The columns `olds` are read with them.
    ///
    /// `held`: the lock this read takes of the record, before anything of it is noted
    /// ([`Writer::held_first`]). Like a delete's ([`Writer::take`]) it is then sent once more after a
    /// miss when its rule reads another table.
    async fn current(
        &mut self,
        model: &Model,
        scope: &Scope,
        id: i64,
        (active, login, olds): (Option<&(Ident, bool)>, Option<&Ident>, &Olds<'_, '_>),
        held: Option<RowLock>,
    ) -> Result<Option<Was>, ApiError> {
        let mut columns = vec![sys("version")?];
        if let Some((column, _)) = active {
            columns.push(col(column)?);
        }
        if let Some(column) = login {
            columns.push(col(column)?);
        }
        columns.extend(olds.columns()?);
        let allowed = self.guarded(model, scope, id)?;
        let again = held.is_some() && reads_related(&allowed);
        let read = Select {
            tenant: self.caller.tenant(),
            from: root(model)?,
            columns,
            filter: Cond::And(vec![allowed, id_is(id)?]),
            order: vec![],
            limit: Some(1),
            offset: None,
        };
        let tx = self.tx;
        let rows = if let Some(lock) = held {
            let rows = (self.attached(tx.select_for_update(&read, lock))).await??;
            if rows.is_empty() && again {
                tx.select_for_update(&read, lock).await?
            } else {
                rows
            }
        } else {
            self.attached(tx.select(&read)).await??
        };
        let at_login = 1 + usize::from(active.is_some());
        let at_olds = at_login + usize::from(login.is_some());
        Ok(rows.first().and_then(|r| {
            let active = active.is_some() && matches!(r.get(1), Some(Some(Value::Bool(true))));
            let login = match (login, r.get(at_login)) {
                (Some(_), Some(Some(Value::Text(text)))) => Some(text.clone()),
                _ => None,
            };
            int(r.first()).map(|version| Was {
                version,
                active,
                login,
                olds: r.get(at_olds..).map_or_default(<[_]>::to_vec),
            })
        }))
    }

    /// Notes a `user.create` record for each user record of `model` created as `ids`: whether it may
    /// sign in (its row's active marker, its default applied) and the roles its draft links.
    fn note_users_created(
        &mut self,
        model: &Model,
        drafts: &[Draft<'_>],
        rows: &[NewRow],
        ids: &[i64],
    ) {
        let Some(p) = self.state.registry().principal() else {
            return;
        };
        if p.model != model.handle() {
            return;
        }
        for ((draft, row), &id) in drafts.iter().zip(rows).zip(ids) {
            let active = matches!(row.values.get(&p.active), Some(Some(Value::Bool(true))));
            let roles = draft
                .links
                .iter()
                .find(|(f, _)| f.name == p.roles)
                .map_or(&[][..], |(_, targets)| targets.as_slice());
            self.audits.created(&model.id, id, active, roles);
        }
    }
}

// ── The wave a schedule page sends before its job commits | docs/decisions.md 7.7 "When" ──

// ── Account administration | docs/decisions.md 7.9 "Account administration" ──

impl Writer<'_> {
    /// Every model this write inserted into, updated or deleted from, taken out of the writer: the
    /// commit's caller tells the principal cache ([`crate::state::AppState::principals_changed`]).
    pub fn touched(&mut self) -> BTreeSet<String> {
        std::mem::take(&mut self.touched)
    }

    /// The start of every create, update and delete of `model`: [`account_gate`] for this
    /// writer's caller, then `model` noted as touched ([`Writer::touched`]).
    fn entering(&mut self, model: &Model, changes: Option<&Changes<'_>>) -> Result<(), ApiError> {
        account_gate(self.state, self.caller, model, changes)?;
        self.touched.insert(model.id.clone());
        Ok(())
    }
}

/// `403 ZN-A630` unless `caller` administers the account
/// ([`crate::caller::Caller::account_admin`]), when a write to `model` is one only an administrator
/// makes: a create or a delete of a principal record (`changes` `None`), or an update naming its
/// roles, companies, active marker or login. Decided before any statement and the same for every
/// record id, so a missing record and an unreadable one answer alike; any other write, and every
/// write to another model, passes. The record API calls it before it checks the records a body
/// names (no statement sent); the writer calls it again for every create, update and delete, so
/// an action's ops and nested records meet it too.
///
/// # Errors
/// `403 ZN-A630`; the compiler's errors on the principal model's access.
pub(crate) fn account_gate(
    state: &AppState,
    caller: &Caller,
    model: &Model,
    changes: Option<&Changes<'_>>,
) -> Result<(), ApiError> {
    let Some(p) = state.registry().principal() else {
        return Ok(());
    };
    if p.model != model.handle() {
        return Ok(());
    }
    if let Some(changes) = changes {
        let names = changes.names();
        let guarded = [&p.roles, &p.companies, &p.active, &p.login];
        if !guarded.iter().any(|f| names.contains(f.as_str())) {
            return Ok(());
        }
    }
    if caller.account_admin(state)? {
        return Ok(());
    }
    tracing::warn!(
        tenant = caller.tenant().0,
        actor = caller.user,
        model = %model.id,
        code = code::ACCOUNT_ADMIN,
        "a write only an account administrator makes was refused"
    );
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        code::ACCOUNT_ADMIN,
        "only an account administrator creates or deletes users or changes their roles, \
         companies, active marker or login",
    )
    .fix("ask an administrator whose update right on users is not narrowed by a record rule"))
}

/// The statements of [`Writer::draw_now`]: the draw first when there is one, then the session
/// bump when the page turned users off, then the audit records in their order (the audit head's
/// lock last), with the draw's place. None when there is nothing, so nothing is sent; sent in
/// waves of at most `MAX_WAVE_ITEMS` ([`super::key::waves`]).
fn now_items(
    draw: Option<zn_sql::Fixed>,
    bump: Option<zn_sql::Fixed>,
    appends: Vec<zn_sql::Fixed>,
) -> (Vec<zn_sql::Fixed>, Option<usize>) {
    let drawn = draw.as_ref().map(|_| 0);
    (draw.into_iter().chain(bump).chain(appends).collect(), drawn)
}

/// The answer of failed [`now_items`] whose draw sits at `drawn`: the draw's own answer for a
/// failure there (`409 ZN-H812`, `409 ZN-S351`), an audit record's (`500` for a body or head the log
/// refuses) for one at another statement, the database's for the wave as a whole.
fn now_failed(e: &zn_sql::WaveError, drawn: Option<usize>) -> ApiError {
    match e.at {
        Some(at) if Some(at) == drawn => sequence::draw_error(&e.error),
        Some(_) => super::key::audit_failed(&e.error),
        None => ApiError::db(&e.error),
    }
}

// ── Logins and companies of user records | #669 ──

/// What the version read of an update found ([`Writer::current`]): the version, the user's old
/// active marker (`false` when not read), old login (`None` when not read) and its [`Olds`].
struct Was {
    version: i64,
    active: bool,
    login: Option<String>,
    /// The values of the columns of [`Olds`], in their order.
    olds: Vec<Option<Value>>,
}

impl Writer<'_> {
    /// Whether `field` of `model` is the principal's company links.
    fn is_companies(&self, model: &Model, field: &Field) -> bool {
        self.state
            .registry()
            .principal()
            .is_some_and(|p| p.model == model.handle() && p.companies == field.name)
    }
}

// ── Writes per principal | docs/decisions.md 8 "Writes per principal" ──

/// A row count as the meter counts it.
fn wide(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

// ── Parts of create and update, kept apart so each stays readable ──

/// The row of `draft` to create in `model`: its values, its links, and the literal default of
/// every stored field without a compute that it does not give.
fn drafted(model: &Model, draft: &Draft<'_>) -> Result<NewRow, ApiError> {
    let mut row = NewRow {
        values: draft.values.clone(),
        links: draft
            .links
            .iter()
            .map(|(f, t)| (f.name.clone(), t.clone()))
            .collect(),
    };
    for f in model.fields() {
        if let (Some(default), None, true) = (&f.default, &f.compute, f.column().is_some())
            && !row.values.contains_key(&f.name)
        {
            let value = from_json(f, default, "")
                .map_err(|e| ApiError::internal(&format!("default of {}: {e:?}", f.name)))?;
            row.values.insert(f.name.clone(), value);
        }
    }
    Ok(row)
}

/// What every update sets besides its changes: the version after `current`, the time, the user.
fn bumped(
    columns: &mut Vec<Ident>,
    values: &mut Vec<Option<Value>>,
    current: i64,
    user: Option<i64>,
) -> Result<(), ApiError> {
    columns.extend([
        ident("version")?,
        ident("updated_at")?,
        ident("updated_by")?,
    ]);
    values.extend([
        Some(Value::Int(current + 1)),
        Some(Value::Timestamp(clock::instant(SystemTime::now()))),
        user.map(Value::Int),
    ]);
    Ok(())
}

// ── Records being deleted | docs/decisions.md 2.2 "Deletes too big for one request" ──

impl Writer<'_> {
    /// Notes `ids` of `target` as records this write newly points at, for [`Writer::check_scopes`].
    fn point_at(
        &self,
        target: ModelRef,
        ids: impl IntoIterator<Item = i64>,
    ) -> Result<(), ApiError> {
        let Some(m) = self.state.registry().get(target) else {
            return Err(ApiError::internal("model handle from another registry"));
        };
        let mut targets = self.targets.lock().unwrap_or_else(PoisonError::into_inner);
        targets.entry(m.table.clone()).or_default().extend(ids);
        Ok(())
    }

    /// Notes the targets of the reference fields among `values` of `model` (a field's name, its new
    /// value, and its old one when the record existed): only a value that names a record and differs
    /// from the old one, so an unchanged reference is never checked.
    fn point_at_values<'v>(
        &self,
        model: &Model,
        values: impl Iterator<Item = (&'v str, &'v Option<Value>, Option<&'v Option<Value>>)>,
    ) -> Result<(), ApiError> {
        for (name, new, old) in values {
            let Some(Value::Int(id)) = new else {
                continue;
            };
            if old.is_some_and(|old| old == new) {
                continue;
            }
            let target = model
                .field(name)
                .filter(|f| matches!(f.kind, FieldKind::Ref { .. }))
                .and_then(|f| f.target);
            if let Some(target) = target {
                self.point_at(target, [*id])?;
            }
        }
        Ok(())
    }

    /// Notes the targets of the reference columns `refs` (each with its place in `new`) whose value in
    /// `new` differs from their `old` one, in `refs` order.
    fn point_at_changed(
        &self,
        model: &Model,
        refs: &[(usize, &Field)],
        old: &[Option<Value>],
        new: &[Option<Value>],
    ) -> Result<(), ApiError> {
        self.point_at_values(
            model,
            refs.iter().zip(old).filter_map(|((i, f), old)| {
                new.get(*i).map(|new| (f.name.as_str(), new, Some(old)))
            }),
        )
    }

    /// The records this write newly pointed at since the last scope check, taken: each scope check
    /// checks those noted before it, so a write set's check before a delete covers the targets
    /// noted so far, even of a record that delete then removes from the last check.
    fn take_targets(&self) -> Targets {
        std::mem::take(&mut *self.targets.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// `409 ZN-H444` naming the first of `ids` of `model` the caller can read that a delete job is
    /// deleting, or, with `targets`, whose write newly points at a record one is deleting; `None`
    /// otherwise, and always for a caller who cannot read the model, so an unreadable record answers
    /// as before (rule 19). One statement, sent only on a refusal path.
    async fn being_deleted(
        &self,
        model: &Model,
        ids: &[i64],
        targets: Option<&Targets>,
    ) -> Result<Option<ApiError>, ApiError> {
        let Some(read) = related_scope(self.state, self.caller, model.handle(), Operation::Read)?
        else {
            return Ok(None);
        };
        let mut frozen = vec![
            zn_sql::cascade::frozen_row(&model.table, sys("id")?).map_err(|e| name_error(&e))?,
        ];
        if let Some(all) = targets {
            for (table, ids) in all {
                let ids: Vec<i64> = ids.iter().copied().collect();
                frozen.push(
                    zn_sql::cascade::frozen_targets(table, &ids).map_err(|e| name_error(&e))?,
                );
            }
        }
        let found = self
            .tx
            .select(&Select {
                tenant: self.caller.tenant(),
                from: root(model)?,
                columns: vec![sys("id")?],
                filter: Cond::And(vec![read.rows, id_in(sys("id")?, ids), Cond::Or(frozen)]),
                order: vec![],
                limit: Some(1),
                offset: None,
            })
            .await?;
        Ok(found
            .first()
            .and_then(|r| int(r.first()))
            .map(deleting_answer))
    }

    /// The answer of a delete that missed record `id` of `model` in `scope`: `409 ZN-H449` when it is
    /// locked and the caller can read it, else the guard's when the record is still in scope and not
    /// being deleted, else `409 ZN-H444` when a delete job is deleting it and the caller can read it,
    /// else `None` (not found). At most three statements, on this path only.
    async fn delete_refusal(
        &self,
        model: &Model,
        scope: &Scope,
        id: i64,
    ) -> Result<Option<ApiError>, ApiError> {
        if let Some(locked) = self.locked_refusal(model, &scope.rows, id).await? {
            return Ok(Some(locked));
        }
        let free = Cond::And(vec![scope.rows.clone(), free_row(model)?]);
        if let Some(refused) = self.refusal(model, &free, id).await? {
            return Ok(Some(refused));
        }
        self.being_deleted(model, &[id], None).await
    }
}

/// The insert guards of a create's rows (`rows`, from `drafts`, writing `names` as `columns`): each
/// reference column a create's own defaults or computed values set in some row, guarded on those
/// rows ([`zn_sql::cascade::InsertGuard`]). A value the draft supplied is checked with the scopes.
fn own_guards(
    registry: &Registry,
    model: &Model,
    names: &BTreeSet<&String>,
    rows: &[NewRow],
    drafts: &[Draft<'_>],
    columns: &[Ident],
) -> Vec<zn_sql::cascade::InsertGuard> {
    let mut guards = Vec::new();
    for (name, column) in names.iter().zip(columns) {
        let Some(target) = model
            .field(name)
            .filter(|f| matches!(f.kind, FieldKind::Ref { .. }))
            .and_then(|f| f.target)
            .and_then(|t| registry.get(t))
        else {
            continue;
        };
        let own: Vec<bool> = rows
            .iter()
            .zip(drafts)
            .map(|(row, draft)| {
                !draft.values.contains_key(*name)
                    && matches!(row.values.get(*name), Some(Some(Value::Int(_))))
            })
            .collect();
        if own.contains(&true) {
            guards.push(zn_sql::cascade::InsertGuard {
                column: column.clone(),
                target: target.table.clone(),
                rows: own,
            });
        }
    }
    guards
}

/// The records a write newly points at, by the table of their model.
type Targets = BTreeMap<Ident, BTreeSet<i64>>;

/// That no record of `targets` is being deleted: one condition per target model over all its ids,
/// `TRUE` when there are none.
fn free_targets(targets: &Targets) -> Result<Cond, ApiError> {
    let mut checks = Vec::with_capacity(targets.len());
    for (table, ids) in targets {
        let ids: Vec<i64> = ids.iter().copied().collect();
        checks.push(zn_sql::cascade::free_targets(table, &ids).map_err(|e| name_error(&e))?);
    }
    Ok(match checks.len() {
        0 => Cond::True,
        _ => Cond::And(checks),
    })
}

/// That the root row of `model` is not one a delete job is deleting.
fn free_row(model: &Model) -> Result<Cond, ApiError> {
    zn_sql::cascade::free_row(&model.table, sys("id")?).map_err(|e| name_error(&e))
}

fn name_error(e: &zn_sql::IdentError) -> ApiError {
    ApiError::internal(&format!("a delete job's name: {e}"))
}

/// The reference fields among the columns `changes` writes, with their place in its values.
fn ref_columns<'f>(changes: &Changes<'f>) -> Vec<(usize, &'f Field)> {
    changes
        .fields
        .iter()
        .enumerate()
        .filter(|(_, f)| matches!(f.kind, FieldKind::Ref { .. }) && f.column().is_some())
        .map(|(i, f)| (i, *f))
        .collect()
}

/// `409 ZN-H444`: record `id` is being deleted.
fn deleting_answer(id: i64) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        code::BEING_DELETED,
        format!("record {id}, or a record this change points at, is being deleted"),
    )
    .fix("wait until the delete finishes, or choose another record")
}

/// `409 ZN-H444` for a computed reference: names neither the record nor its model, since logic, not
/// the caller, chose it.
fn being_deleted_computed() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        code::BEING_DELETED,
        "a value this change computes points at a record that is being deleted",
    )
    .fix("wait until the delete finishes, then repeat the change")
}

/// A `500` when a write noted references it newly points at (`targets`, not `TRUE`) but has no
/// scope check (`checks` of them) for them to ride in: a write path that forgot its check, never a
/// caller's doing.
fn every_target_checked(checks: usize, targets: &Cond) -> Result<(), ApiError> {
    if checks == 0 && *targets != Cond::True {
        return Err(ApiError::internal(
            "a write pointed at records but checked no scope",
        ));
    }
    Ok(())
}

// ── Settle pages (docs/decisions.md 2.2 "Settle pages") ──

impl Writer<'_> {
    /// Marks this write as a job's: its settle halvings count under the job lane
    /// (`zn_settle_halvings_total{lane="job"}`), and no request gave its values.
    pub fn in_job(&mut self) {
        self.given = Given::Page;
        self.effects.halving(zn_logic::Halving::Job);
    }

    /// The settle pages this write tried again at half their ids so far.
    #[must_use]
    pub fn halvings(&self) -> u64 {
        self.effects.halvings()
    }
}

// ── Rows a delete's walk reaches, charged (#743; docs/decisions.md 8 "Writes per principal") ──

/// The rows a delete of `roots` reserves: its roots and the `cascaded` rows its walk reached.
fn walk_rows(roots: usize, cascaded: u64) -> usize {
    roots.saturating_add(usize::try_from(cascaded).unwrap_or(usize::MAX))
}

/// The rows a delete's answer charges: the `deleted` roots and the `cascaded` rows below them, or
/// none when no root was deleted (nothing cascaded then).
fn answered(deleted: u64, cascaded: u64) -> u64 {
    if deleted == 0 {
        0
    } else {
        deleted.saturating_add(cascaded)
    }
}

// ── Outside writes meet the delete job (#833 step 4; docs/decisions.md 2.2, part 3b) ──

/// How long a write a delete job's reliance refused is told to wait (`Retry-After`): a job runs
/// for seconds to minutes, so the 1 s of a lock wait (`ZN-H454`) would only send retries that meet
/// it again. A constant hint, as `ZN-H454`'s is, never a protection limit.
pub(crate) const RELIED_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// `409 ZN-H446`: the write would change a computed value, or check a constraint, of a row a delete
/// job relies on; nothing was written, and a retry after the job passes. Names no model, record or
/// job: logic chose the row, not the caller, and the jobs route answers a caller who did not start
/// the job `404` anyway. The job id goes to the log line only (the tenant is on the request line).
fn relied_answer(job: Option<i64>) -> ApiError {
    tracing::warn!(
        code = code::RELIED,
        job,
        "a delete job relies on a value this write changes"
    );
    let mut answer = ApiError::new(
        StatusCode::CONFLICT,
        code::RELIED,
        "this change would alter a computed value a delete job relies on",
    )
    .fix("retry after the delete finishes");
    answer.retry_after = Some(RELIED_RETRY_AFTER);
    answer
}

// ── Money on writes (docs/decisions.md 7.20 parts 2 and 4, MO2b) ──

/// The money a write of `columns` of `model` fits in its statement, and the re-fits that wait for
/// the settle ([`zn_engine::money::fits_deferring`]),
/// after the checks no statement needs: `409 ZN-H873` an update naming a currency's decimals, `422
/// ZN-H872` a currency's decimals outside 0 to 18 in any row.
fn money_checked<'r>(
    reg: &Registry,
    model: &Model,
    columns: &[Ident],
    rows: impl Iterator<Item = &'r [Option<Value>]>,
    write: MoneyWrite,
    defer: impl Fn(&Field) -> bool,
) -> Result<(Vec<Fit>, Vec<Fit>), ApiError> {
    let fits = zn_engine::money::fits_deferring(reg, model, columns, write, defer).map_err(
        |r| match r {
            zn_engine::money::Refusal::Decimals { field } => ApiError::new(
                StatusCode::CONFLICT,
                code::DECIMALS_NAMED,
                format!(
                    "{field:?} of a currency changes through its own route, not a record write"
                ),
            )
            .at(format!("/values/{}", super::body::escape(&field))),
            zn_engine::money::Refusal::Internal(why) => ApiError::internal(&why),
        },
    )?;
    for row in rows {
        if let Some(field) = zn_engine::money::decimals_outside(reg, model, columns, row) {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code::CURRENCY_DECIMALS,
                format!(
                    "{:?} must be a whole number from 0 to {}",
                    field.name,
                    zn_sql::money::MAX_DECIMALS
                ),
            )
            .at(format!("/values/{}", super::body::escape(&field.name))));
        }
    }
    Ok(fits)
}

impl Writer<'_> {
    /// [`money_checked`] over `rows` (of the records `ids`, for an update) as the write sends them:
    /// the fits of the statement, then the re-fits left for the settle ([`Writer::later`]).
    fn money(
        &self,
        model: &Model,
        columns: &[Ident],
        rows: &[Vec<Option<Value>>],
        write: MoneyWrite,
        ids: &[i64],
    ) -> Result<(Vec<Fit>, Vec<Fit>), ApiError> {
        let rows = rows.iter().map(Vec::as_slice);
        let reg = self.state.registry();
        money_checked(reg, model, columns, rows, write, |f| {
            self.later(model, f, ids)
        })
    }
}

// ── a create's columns and rows, kept out of `Writer::create` (MO2b: its length) ──

/// One row of an insert, its values in its columns' order.
type Row = Vec<Option<Value>>;

/// The columns of a create of `model` writing the fields `names`, then `created_by` and
/// `updated_by`, and each of `rows` in that order (a field a row leaves out is NULL), both stamped
/// with `user`.
fn insert_rows(
    model: &Model,
    names: &BTreeSet<&String>,
    rows: &[NewRow],
    user: Option<i64>,
) -> Result<(Vec<Ident>, Vec<Row>), ApiError> {
    let mut columns = Vec::with_capacity(names.len() + 2);
    for name in names {
        match model.field(name).and_then(Field::column) {
            Some(c) => columns.push(c.clone()),
            None => return Err(ApiError::internal(&format!("{name} has no column"))),
        }
    }
    columns.extend([ident("created_by")?, ident("updated_by")?]);
    let user = user.map(Value::Int);
    let values = rows
        .iter()
        .map(|r| {
            let mut v: Vec<Option<Value>> = names
                .iter()
                .map(|n| r.values.get(*n).cloned().flatten())
                .collect();
            v.extend([user.clone(), user.clone()]);
            v
        })
        .collect();
    Ok((columns, values))
}

// ── A currency switch's re-fit after the recomputes (docs/decisions.md 7.20 part 4, #912) ──

/// The writes an action's write set sends, for what is still to come after the op being written
/// (#912): per model, the last op creating or deleting one of its rows and the last op writing
/// each field. Built once per set; each question costs one look-up per trigger. Generic only so a
/// unit test needs no registry.
#[derive(Debug)]
pub(crate) struct Coming<M = ModelRef> {
    last: HashMap<M, (Option<usize>, HashMap<String, usize>)>,
    /// The first op still to come; `None` before the set's first write (nothing comes).
    from: Option<usize>,
}

impl<M> Default for Coming<M> {
    fn default() -> Self {
        Self {
            last: HashMap::new(),
            from: None,
        }
    }
}

impl<M: std::hash::Hash + Eq + Copy> Coming<M> {
    /// Op `op` creates or deletes rows of `model`.
    pub fn rows(&mut self, op: usize, model: M) {
        self.last.entry(model).or_default().0 = Some(op);
    }

    /// Op `op` writes `fields` of rows of `model`, and with them the columns every update sets
    /// (`version`, `updated_at`, `updated_by`), which computes may read too.
    pub fn fields<'f>(&mut self, op: usize, model: M, fields: impl Iterator<Item = &'f str>) {
        let (_, last) = self.last.entry(model).or_default();
        for f in fields {
            last.insert(f.to_owned(), op);
        }
        for f in ["version", "updated_at", "updated_by"] {
            last.insert(f.to_owned(), op);
        }
    }

    /// Whether an op from [`Coming::from`] on creates or deletes a row of `model` or writes one
    /// of `triggers` on it.
    fn sets_off(&self, model: M, triggers: &BTreeSet<String>) -> bool {
        let (Some(from), Some((rows, fields))) = (self.from, self.last.get(&model)) else {
            return false;
        };
        rows.is_some_and(|op| op >= from)
            || triggers
                .iter()
                .any(|t| fields.get(t).is_some_and(|op| *op >= from))
    }
}

impl Writer<'_> {
    /// Sets the writes an action's write set sends ([`Coming`]); nothing comes yet.
    pub fn coming(&mut self, coming: Coming) {
        self.coming = coming;
    }

    /// The ops from `op` on are still to come.
    pub fn coming_from(&mut self, op: usize) {
        self.coming.from = Some(op);
    }

    /// Whether the re-fit of the computed money `field` of `model` (one whose depends miss its
    /// currency: the others always wait) that a currency switch of the records `ids` makes waits
    /// for the settle: this write may still recompute it
    /// ([`zn_logic::Effects::may_recompute`]), so its stored value may not be its final one.
    fn later(&self, model: &Model, field: &Field, ids: &[i64]) -> bool {
        self.effects
            .may_recompute(model.handle(), &field.name, ids, |m, triggers| {
                self.coming.sets_off(m, triggers)
            })
    }

    /// The money of an update of record `id` writing `values` in `columns`: the fits of its
    /// statement ([`money_checked`]) and the re-fits it hands the settle once it succeeded
    /// ([`zn_logic::Effects::refit_update`]).
    fn update_money(
        &self,
        model: &Model,
        columns: &[Ident],
        values: &[Option<Value>],
        id: i64,
    ) -> Result<(Vec<Fit>, Vec<Fit>), ApiError> {
        let reg = self.state.registry();
        let rows = std::iter::once(values);
        let later = |f: &Field| self.later(model, f, &[id]);
        money_checked(reg, model, columns, rows, MoneyWrite::Update, later)
    }

    /// Hands the settle the `deferred` re-fits of `update` and the currencies it wrote, after its
    /// statement succeeded ([`zn_logic::Effects::refit_update`]).
    fn refit(&mut self, model: &Model, update: &Update, deferred: &[Fit]) {
        let written: Vec<(i64, &[Option<Value>])> = update
            .rows
            .iter()
            .map(|(id, r)| (*id, r.as_slice()))
            .collect();
        self.effects
            .refit_update(model, &update.columns, &written, deferred);
    }
}

// ── Stored values settled before a judged write | docs/decisions.md 2.3 "Writes in runs" ──

impl Writer<'_> {
    /// Settles what the conditions `conds`, each on the rows of its model and judging the ids
    /// beside it, read of the stored computes, so what they judge next is what the ops so far leave
    /// ([`Writer::settle_read`]). The ids must be records the set itself wrote: what is settled
    /// depends on them, which would tell an unreadable record from a missing one
    /// ([`Writer::settle_judged`] asks first).
    ///
    /// # Errors
    /// Logic failures and database errors, as [`Writer::settle`] answers them.
    pub async fn settle_reads<'c>(
        &mut self,
        conds: impl IntoIterator<Item = (&'c Model, &'c Cond, &'c [i64])>,
    ) -> Result<(), ApiError> {
        if !self.effects.due_any(Only::Every) {
            return Ok(());
        }
        let stored = self.state.plan().stored_columns();
        let mut read = Reads::default();
        for (model, cond, ids) in conds {
            read.add(cond, &model.table, ids, stored);
        }
        self.settle_read(read).await
    }

    /// Settles what `filter`, the rule a delete of the records `ids` (each once) of `model` is judged
    /// by, or the lock an update of them is ([`Writer::settle_lock`]), reads of the stored computes
    /// ([`Writer::settle_read`]), so the rule then judges each as always. Whether a value of the
    /// judged row itself is due depends on that row, so a settle for `ids` alone, its statements
    /// and its failures would tell a record the caller cannot read from a missing one (rule 19).
    /// While such a value is due for any row, one statement asks first which of `ids` the caller
    /// reads, on the values the ops so far leave: what the read rule reads is settled before it,
    /// whatever the ids. Unless the caller reads them all, those values are settled as a related
    /// row's are, for whatever row they are due, so an unreadable record and a missing one set off
    /// the same, and one the caller may delete without reading it stays deletable.
    ///
    /// # Errors
    /// The caller's access errors; logic failures and database errors, as [`Writer::settle`]
    /// answers them.
    pub(super) async fn settle_judged(
        &mut self,
        model: &Model,
        filter: &Cond,
        ids: &[i64],
    ) -> Result<(), ApiError> {
        if !self.effects.due_any(Only::Every) {
            return Ok(());
        }
        let stored = self.state.plan().stored_columns();
        let mut read = Reads::default();
        read.add(filter, &model.table, ids, stored);
        if !read.unknown && read.own.keys().any(|&group| self.due_upstream(group)) {
            let caller = self.caller;
            let scope = related_scope(self.state, caller, model.handle(), Operation::Read)?;
            let readable = if let Some(scope) = scope {
                let mut rule = Reads::default();
                rule.add(&scope.rows, &model.table, &[], stored);
                rule.any_row();
                self.settle_read(rule).await?;
                self.among(model, scope.rows, ids).await?.len() == ids.len()
            } else {
                false
            };
            if !readable {
                read.any_row();
            }
        }
        self.settle_read(read).await
    }

    /// Settles the stored computes `read`. A column of the judged rows themselves counts only while
    /// the ops so far may still change it for one of their ids ([`Effects::unsettled`]), one of a
    /// related row while its group or one feeding it is due for any row: which rows a path reaches
    /// is known only by a statement. The groups that count are settled with every group feeding one
    /// and those that may change the currency of an amount they write
    /// ([`zn_logic::plan::Plan::settling`]); every due group when a column cannot be placed.
    /// Everything else waits for [`Writer::settle`]. Sends nothing when none of them is due. Never
    /// inside a run's mark.
    pub(super) async fn settle_read(&mut self, read: Reads) -> Result<(), ApiError> {
        if !self.effects.due_any(Only::Every) {
            return Ok(());
        }
        let groups: BTreeSet<(ModelRef, usize)>;
        let only = if read.unknown {
            Only::Every
        } else {
            let own = read
                .own
                .iter()
                .filter(|&(&(m, g), ids)| self.effects.unsettled(m, g, ids))
                .map(|(&key, _)| key);
            let related = read
                .related
                .iter()
                .copied()
                .filter(|&group| self.due_upstream(group));
            groups = self.state.plan().settling(own.chain(related));
            if groups.is_empty() {
                return Ok(());
            }
            Only::Groups(&groups)
        };
        self.state.run_meter().settled(read.unknown);
        self.effects
            .settle_upstream(only)
            .await
            .map_err(|e| self.settle_error(e))
    }

    /// Whether compute group `group` or one feeding it is due for any row.
    fn due_upstream(&self, (model, group): (ModelRef, usize)) -> bool {
        let fed = self.state.plan().upstream(model, group).reached;
        self.effects.due_any(Only::Groups(&fed))
    }

    /// Whether deleting rows of `model` can change a stored value `filter`, judging rows of `judged`,
    /// reads: a delete sets off one of the watches that make its groups, or any group feeding them,
    /// due. Counts as yes when a column cannot be placed. Reads the plan alone.
    pub(super) fn deletes_change(
        &self,
        model: &Model,
        judged: &Model,
        filter: &Cond,
    ) -> Result<bool, ApiError> {
        let plan = self.state.plan();
        let mut read = Reads::default();
        read.add(filter, &judged.table, &[], plan.stored_columns());
        if read.unknown {
            return Ok(true);
        }
        let watches: Vec<(ModelRef, &Watch)> = read
            .own
            .keys()
            .chain(&read.related)
            .flat_map(|&(m, g)| plan.upstream(m, g).watches)
            .collect();
        delete_sets_off(plan, model.handle(), &watches).map_err(fault)
    }

    /// Those of the records `ids` of `model` in `rows`, seen from inside the transaction.
    async fn among(&self, model: &Model, rows: Cond, ids: &[i64]) -> Result<Vec<i64>, ApiError> {
        let found = self
            .tx
            .select(&Select {
                tenant: self.caller.tenant(),
                from: root(model)?,
                columns: vec![sys("id")?],
                filter: Cond::And(vec![rows, id_in(sys("id")?, ids)]),
                order: vec![],
                limit: None,
                offset: None,
            })
            .await?;
        Ok(found.iter().filter_map(|r| int(r.first())).collect())
    }
}

// ── What an update that met no row answers ──

impl Writer<'_> {
    /// The answer of an update of record `id` of `model` that met no row, though a read before it found
    /// the record at version `current`: `ZN-H449` when it is locked, `ZN-H812` when it is as it was and
    /// its series held it (`series_guarded`), the guard's when it no longer meets the guard's rows, else
    /// `ZN-H415`, since it changed in between.
    async fn update_missed(
        &self,
        model: &Model,
        scope: &Scope,
        id: i64,
        (current, series_guarded): (i64, bool),
    ) -> Result<ApiError, ApiError> {
        if let Some(locked) = self.locked_refusal(model, &scope.rows, id).await? {
            return Ok(locked);
        }
        if series_guarded && self.still_at(model, scope, id, current).await? {
            let moved = sequence::series_moved(id);
            self.state.sequence_meter().refused(&moved);
            return Ok(moved);
        }
        let refused = self.refusal(model, &scope.rows, id).await?;
        Ok(refused.unwrap_or_else(|| conflict(id)))
    }
}

// ── A rule broken by the write's own statement or by its settle | #1089 ──

impl Writer<'_> {
    /// The answer to a failed statement of this write on `model`: the rule it broke, whichever
    /// model that rule stands on, else the values that caused it.
    fn write_error(&self, e: &zn_sql::DbError, model: &Model, deleting: bool) -> ApiError {
        changes::broken_rule(e, self.state.registry()).map_or_else(
            || changes::db_error(e, model, deleting),
            |rule| rule.answer(&self.given),
        )
    }

    /// The answer to a failed settle: a rule broken by a value the settle wrote answers as one the
    /// write's own statement breaks. It never marks the write [`Writer::collided`]: the created
    /// rows lack the settled values, so the conflict probe would find nothing and say "try again".
    fn settle_error(&self, e: LogicFault) -> ApiError {
        if let LogicFault::Db { error, .. } = &e
            && let Some(answer) = changes::settle_refused(error, self.state.registry(), &self.given)
        {
            return answer;
        }
        fault(e)
    }
}

// ── A record locked for its delete before anything of it is noted | docs/decisions.md 2.2, #997 ──

impl Writer<'_> {
    /// Locks record `id` of `model` `FOR UPDATE`, as its `DELETE` does, when it matches `rows`; `false`
    /// when none does. It waits for another request that holds the record and then judges the row that
    /// request left.
    ///
    /// `related`: `rows` reads another table ([`reads_related`]). Postgres judges a row it waited for
    /// against the related rows of before the wait, so a record moved to another owner misses there even
    /// when its new owner passes. A miss is then read once more, by a new statement that sees what was
    /// committed meanwhile. The second read follows from the rule alone, so a record the caller cannot
    /// reach and one that is not there answer after the same statements (rule 19). The other way round, a
    /// rule that asks for no related row is judged on the record as it is after the wait, though with the
    /// related rows of before it: the `DELETE`, a later statement on a row now held, judges it again and
    /// deletes nothing when one of those changed.
    async fn take(
        &self,
        model: &Model,
        rows: Cond,
        id: i64,
        related: bool,
    ) -> Result<bool, ApiError> {
        let read = Select {
            tenant: self.caller.tenant(),
            from: root(model)?,
            columns: vec![sys("id")?],
            filter: Cond::And(vec![rows, id_is(id)?]),
            order: vec![],
            limit: Some(1),
            offset: None,
        };
        let reads = if related { 2 } else { 1 };
        for _ in 0..reads {
            let found = self.tx.select_for_update(&read, RowLock::Update).await?;
            if !found.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

// ── A record whose change others read through a reference | docs/decisions.md 2.2 "Values read through references", #998 ──

impl Writer<'_> {
    /// Whether an update writing `written` takes its records alone: a stored compute or a logic check
    /// reads one of those fields through a reference ([`zn_logic::Plan::read_through`]).
    fn taken_alone(&self, model: &Model, written: &BTreeSet<String>) -> bool {
        let fields = written.iter().map(String::as_str);
        self.state.plan().read_through(model.handle(), fields)
    }

    /// The lock a single update writing `written` takes of its record at its first read, before it looks for
    /// what reads it: `FOR UPDATE` when it takes it alone, what its `UPDATE` takes when that look locks other
    /// rows on its way ([`zn_logic::Plan::steps_over`]), so that every write holds its own record before the
    /// ones above it. `None` when its `UPDATE` is the first lock.
    fn held_first(&self, model: &Model, written: &BTreeSet<String>) -> Option<RowLock> {
        let alone = self.taken_alone(model, written);
        let fields = written.iter().map(String::as_str);
        let over = || self.state.plan().steps_over(model.handle(), fields);
        (alone || over()).then(|| zn_logic::written_lock(alone))
    }

    /// The answer for an update whose read ([`Writer::current`]) found no record `id`: that it is locked,
    /// that it left the guard, or that there is none.
    async fn not_current(
        &self,
        model: &Model,
        scope: &Scope,
        id: i64,
    ) -> Result<ApiError, ApiError> {
        if let Some(locked) = self.locked_refusal(model, &scope.rows, id).await? {
            return Ok(locked);
        }
        let refused = self.refusal(model, &scope.rows, id).await?;
        Ok(refused.unwrap_or_else(|| ApiError::no_record(id)))
    }
}

/// Whether `cond` joins its record to rows of another table ([`Cond::Exists`]), which Postgres does not join
/// again for a record it waited for. A delete job's term does not count: it looks up the job's rows by the
/// values the record has after the wait.
fn reads_related(cond: &Cond) -> bool {
    match cond {
        Cond::And(parts) | Cond::Or(parts) => parts.iter().any(reads_related),
        Cond::Not(c) => reads_related(c),
        Cond::Exists(_) => true,
        Cond::Cascade(_)
        | Cond::True
        | Cond::False
        | Cond::Cmp { .. }
        | Cond::Local { .. }
        | Cond::In { .. }
        | Cond::IsNull { .. }
        | Cond::Like { .. }
        | Cond::Row { .. }
        | Cond::RowIn { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::grouped;
    use super::{now_failed, now_items};

    #[test]
    fn checks_group_by_key_in_first_order_with_each_id_once() {
        let items = [
            (("a", 1), 5),
            (("b", 1), 7),
            (("a", 1), 3),
            (("a", 2), 5),
            (("a", 1), 5),
        ];
        let same = |x: &(&str, i32), y: &(&str, i32)| x == y;
        assert_eq!(
            grouped(&items, same),
            vec![
                (("a", 1), vec![5, 3]),
                (("b", 1), vec![7]),
                (("a", 2), vec![5])
            ]
        );
        assert_eq!(grouped(&[], same), vec![]);
        // One key for all: one group, whatever the number of records.
        let many: Vec<((), i64)> = (1..=100).map(|id| ((), id)).collect();
        let all = grouped(&many, |(), ()| true);
        assert_eq!((all.len(), all[0].1.len()), (1, 100));
    }

    #[test]
    fn records_over_the_logic_input_limit_answer_like_logic_memory() {
        use zn_runtime::{LogicCode, LogicError};
        let budget = super::fault(zn_logic::LogicFault::Budget {
            model: "contacts:contact".into(),
            limit: 100,
            read: 112,
        });
        let memory = super::fault(zn_logic::LogicFault::Logic {
            module: "contacts".into(),
            function: "f".into(),
            error: LogicError::new(LogicCode::Memory, "x"),
        });
        let engine = super::fault(zn_logic::LogicFault::Logic {
            module: "contacts".into(),
            function: "f".into(),
            error: LogicError::new(LogicCode::InputBudget, "x"),
        });
        for e in [&budget, &engine] {
            assert_eq!((e.status, e.code), (memory.status, memory.code));
        }
        assert_eq!(budget.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            budget.message.starts_with(
                "contacts:contact: ZN-L612 logic.input_budget: the records read for the call \
                 hold at least 112 bytes, over the input limit of 100 bytes"
            ),
            "{}",
            budget.message
        );
    }

    /// A run as a role has no user and no company, and lists no companies: it works in every company
    /// of its tenant, which nothing reads (decisions 2.3); a user's params carry theirs.
    #[test]
    fn a_role_runs_params_name_no_user_or_company() {
        use std::time::{Duration, UNIX_EPOCH};

        use zn_engine::registry::Registry;
        use zn_sql::query::TenantId;

        let now = UNIX_EPOCH + Duration::from_hours(24);
        let role = crate::caller::Caller::role(&Registry::default(), TenantId(9), "demo:none", now);
        let p = super::params(&role, now);
        assert_eq!(
            (&p["user"], &p["company"], &p["companies"], &p["tz"]),
            (&json!(null), &json!(null), &json!([]), &json!("UTC"))
        );
        let principal = zn_auth::Principal {
            tenant: TenantId(9),
            user: 4,
            roles: Vec::new(),
            company: 3,
            companies: vec![2, 3],
            tz: zn_auth::UTC.to_owned(),
        };
        let user = crate::caller::Caller::new(&Registry::default(), principal, now, Some(0))
            .unwrap_or_else(|| panic!("company 3 is one of 2 and 3"));
        let p = super::params(&user, now);
        assert_eq!(
            (&p["user"], &p["company"], &p["companies"]),
            (&json!("4"), &json!("3"), &json!(["2", "3"]))
        );
    }

    /// The registry of the demo fixture with `fields` added to model `model`.
    fn demo_with(model: &str, fields: &serde_json::Value) -> zn_engine::registry::Registry {
        let text = include_str!("../../tests/fixtures/demo.json");
        let mut manifests: serde_json::Value = serde_json::from_str(text)
            .unwrap_or_else(|e| panic!("the demo fixture must parse: {e}"));
        let models = manifests[0]["models"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("models"));
        let target = models
            .iter_mut()
            .find(|m| m["id"] == model)
            .unwrap_or_else(|| panic!("{model}"));
        let list = target["fields"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("fields"));
        list.extend(fields.as_array().cloned().unwrap_or_default());
        let manifests: Vec<zn_engine::manifest::Manifest> = serde_json::from_value(manifests)
            .unwrap_or_else(|e| panic!("the patched fixture must parse: {e}"));
        crate::load_registry(&manifests, &zn_engine::physical::Catalog::default(), false)
            .unwrap_or_else(|e| panic!("the patched fixture must load: {e}"))
    }

    fn table(registry: &zn_engine::registry::Registry, model: &str) -> zn_sql::Ident {
        registry
            .model(model)
            .map_or_else(|| panic!("{model}"), |m| m.table.clone())
    }

    fn link(registry: &zn_engine::registry::Registry, model: &str, field: &str) -> zn_sql::Ident {
        match registry
            .model(model)
            .and_then(|m| m.field(field))
            .map(|f| &f.storage)
        {
            Some(zn_engine::registry::Storage::Link(t)) => t.clone(),
            other => panic!("{model}.{field}: {other:?}"),
        }
    }

    /// A delete run changes its model's table, what its cascades reach, the rows whose references
    /// it empties and the link tables of all of them; a model whose deletes reach its own rows (or
    /// restrict each other) is left to one delete at a time.
    #[test]
    fn a_delete_run_names_the_tables_it_changes_or_none() {
        let r = crate::records::demo();
        let plan = zn_logic::Plan::new(&r);
        let run =
            |m: &str| super::run_deletes(&r, &plan, r.model(m).unwrap_or_else(|| panic!("{m}")));
        assert_eq!(
            run("demo:item"),
            Some(vec![
                table(&r, "demo:item"),
                table(&r, "demo:note"),
                link(&r, "demo:item", "tags"),
            ])
        );
        // An item's `group` is emptied with its group; an item's `unit` restricts the delete,
        // whatever the order of the rows.
        assert_eq!(
            run("demo:group"),
            Some(vec![table(&r, "demo:group"), table(&r, "demo:item")])
        );
        assert_eq!(run("demo:unit"), Some(vec![table(&r, "demo:unit")]));
        assert_eq!(
            run("demo:tag"),
            Some(vec![table(&r, "demo:tag"), link(&r, "demo:item", "tags")])
        );
        let field = |name: &str, target: &str, on_delete: &str| {
            serde_json::json!([{
                "name": name, "stable_id": 90, "label": name, "help": "A test reference",
                "type": { "kind": "ref", "target": target, "on_delete": on_delete },
            }])
        };
        // A reference of the model to its own rows, a cascade back to it, a restricting reference
        // among the rows a delete removes.
        for (model, f, deleted) in [
            (
                "demo:item",
                field("parent", "demo:item", "set_null"),
                "demo:item",
            ),
            (
                "demo:item",
                field("first", "demo:note", "cascade"),
                "demo:item",
            ),
            (
                "demo:note",
                field("origin", "demo:item", "restrict"),
                "demo:item",
            ),
        ] {
            let r = demo_with(model, &f);
            let m = r.model(deleted).unwrap_or_else(|| panic!("{deleted}"));
            assert_eq!(
                super::run_deletes(&r, &zn_logic::Plan::new(&r), m),
                None,
                "{model} {f}"
            );
            assert_eq!(scan_deletes(&r, m), None, "{model} {f}");
        }
    }

    /// A condition reads a table only through a subquery on it, at any depth.
    #[test]
    fn a_condition_reads_the_tables_of_its_subqueries() {
        use zn_sql::query::{Col, Cond, Exists, TableRef, Value};
        let id = |s: &str| zn_sql::Ident::new(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        let col = |a: &str, c: &str| Col {
            alias: id(a),
            column: id(c),
        };
        let cmp = Cond::Cmp {
            col: col("a", "state"),
            op: zn_sql::query::CmpOp::Eq,
            value: Value::Text("draft".into()),
        };
        let exists = |table: &str, filter: Cond| {
            Cond::Exists(Box::new(Exists {
                from: TableRef {
                    table: id(table),
                    alias: id("b"),
                },
                join: vec![(col("b", "id"), col("a", "owner"))],
                filter,
            }))
        };
        let (own, other) = (id("demo_item"), id("demo_unit"));
        let tables = [&own];
        for flat in [
            Cond::True,
            Cond::False,
            cmp.clone(),
            Cond::IsNull {
                col: col("a", "x"),
                negated: false,
            },
            exists("demo_unit", cmp.clone()),
        ] {
            assert!(!super::reads_any(&flat, &tables), "{flat:?}");
        }
        for reads in [
            exists("demo_item", Cond::True),
            Cond::Not(Box::new(exists("demo_item", Cond::True))),
            Cond::Or(vec![
                cmp.clone(),
                exists("demo_unit", exists("demo_item", Cond::True)),
            ]),
            Cond::And(vec![Cond::True, exists("demo_item", cmp)]),
        ] {
            assert!(super::reads_any(&reads, &tables), "{reads:?}");
        }
        assert!(super::reads_any(
            &exists("demo_unit", Cond::True),
            &[&own, &other]
        ));
    }

    /// A logic path reads the run's model twice when it passes through it before its end (a
    /// reference to itself, or out and back); only paths a written field triggers count.
    #[test]
    fn a_logic_path_through_the_model_twice_is_found() {
        use std::collections::BTreeSet;

        use zn_logic::plan::{Hop, Target, Watch};
        let r = crate::records::demo();
        let handle = |m: &str| r.model(m).unwrap_or_else(|| panic!("{m}")).handle();
        let (item, unit) = (handle("demo:item"), handle("demo:unit"));
        let hop = |from, field: &str, to| Hop {
            from,
            field: field.to_owned(),
            to,
        };
        let watch = |hops: Vec<Hop>, trigger: &str| Watch {
            owner: hops.first().map_or(item, |h| h.from),
            target: Target::Compute(0),
            hops,
            named: false,
            triggers: BTreeSet::from([trigger.to_owned()]),
        };
        let written = BTreeSet::from(["name".to_owned()]);
        let twice = |w: Watch| super::walks_back_twice(&[w], item, &written);
        // Its own row, and one step from another model: each record's walk reads only its row.
        assert!(!twice(watch(Vec::new(), "name")));
        assert!(!twice(watch(vec![hop(unit, "items", item)], "name")));
        // A reference to itself, and a path out and back.
        assert!(twice(watch(vec![hop(item, "parent", item)], "name")));
        assert!(twice(watch(
            vec![hop(item, "unit", unit), hop(unit, "items", item)],
            "name"
        )));
        assert!(twice(watch(
            vec![
                hop(unit, "items", item),
                hop(item, "unit", unit),
                hop(unit, "items", item)
            ],
            "name"
        )));
        // A path no written field triggers.
        assert!(!twice(watch(vec![hop(item, "parent", item)], "price")));
    }

    /// An audit record of `user` turned off, as a schedule page appends it.
    fn append(user: i64) -> zn_sql::Fixed {
        let via = zn_sql::audit::Via::named("job").unwrap_or_else(|e| panic!("{e}"));
        let body = zn_sql::audit::Body::user_active(None, via, "base:user", user, false)
            .unwrap_or_else(|e| panic!("{e}"));
        zn_sql::audit::append(
            zn_sql::query::TenantId(1),
            &body,
            zn_sql::audit::BodyLimit::default(),
        )
        .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn a_schedule_page_sends_its_draw_first_then_its_audits_and_nothing_without_either() {
        let (items, drawn) = now_items(None, None, Vec::new());
        assert_eq!((items.len(), drawn), (0, None), "nothing to send");
        // Audits only: their own wave, no draw.
        let (items, drawn) = now_items(None, None, vec![append(2), append(3)]);
        assert_eq!((items.len(), drawn), (2, None));
        // A draw and audits: one wave, the draw first. (The draw alone: one statement.)
        let (items, drawn) = now_items(Some(append(4)), None, vec![append(2), append(3)]);
        assert_eq!((items.len(), drawn), (3, Some(0)));
        assert_eq!(format!("{:?}", items[0]), format!("{:?}", append(4)));
        let (items, drawn) = now_items(Some(append(4)), None, Vec::new());
        assert_eq!((items.len(), drawn), (1, Some(0)));
        // A page that turned users off: the session bump after the draw, before the records.
        let bump = zn_auth::credential::revoke_item(
            zn_sql::query::TenantId(1),
            &[2],
            std::time::SystemTime::now(),
        )
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("a bump"));
        let (items, drawn) = now_items(Some(append(4)), Some(bump.clone()), vec![append(2)]);
        let shown: Vec<String> = items.iter().map(|f| format!("{f:?}")).collect();
        let want = [append(4), bump, append(2)].map(|f| format!("{f:?}"));
        assert_eq!((shown.as_slice(), drawn), (want.as_slice(), Some(0)));
        // Sent in one wave below the limit, one more per full wave above it.
        let many = |n: usize| {
            (0..n)
                .map(|i| append(2 + i64::try_from(i).unwrap_or(0)))
                .collect()
        };
        let lens = |n: usize| {
            super::super::key::waves(now_items(Some(append(4)), None, many(n)).0)
                .iter()
                .map(|(from, w)| (*from, w.len()))
                .collect::<Vec<_>>()
        };
        let max = zn_sql::MAX_WAVE_ITEMS;
        assert_eq!(lens(max - 1), [(0, max)]);
        assert_eq!(lens(max), [(0, max), (max, 1)]);
        assert_eq!(lens(2 * max + 5), [(0, max), (max, max), (2 * max, 6)]);
    }

    #[test]
    fn a_failed_page_wave_answers_for_the_statement_that_failed() {
        use axum::http::StatusCode;
        use zn_sql::{DbError, Outcome, WaveError};

        use crate::error::{ApiError, code};

        let wave = |error: DbError, at: Option<usize>| WaveError {
            at,
            error,
            outcome: Outcome::RolledBack,
        };
        let got = |e: &WaveError, drawn: Option<usize>| {
            let a = now_failed(e, drawn);
            (a.status, a.code)
        };
        let series = || DbError::Series {
            rule: 0,
            ids: vec![7],
        };
        let no_head = || DbError::Query {
            sqlstate: Some("ZA561".to_owned()),
            constraint: None,
            message: "no audit head".to_owned(),
        };
        // The draw's own answers, at the draw's place.
        assert_eq!(
            got(&wave(series(), Some(0)), Some(0)),
            (StatusCode::CONFLICT, code::SEQUENCE_SERIES)
        );
        assert_eq!(
            got(&wave(DbError::CounterMax, Some(0)), Some(0)),
            (StatusCode::CONFLICT, "ZN-S351")
        );
        // An audit record the log refuses, after a draw or with none: 500, never the draw's.
        for drawn in [Some(0), None] {
            assert_eq!(
                got(&wave(no_head(), Some(1)), drawn),
                (StatusCode::INTERNAL_SERVER_ERROR, code::INTERNAL),
                "{drawn:?}"
            );
        }
        // The wave as a whole (its start, a lost connection): the database's answer.
        let lost = wave(no_head(), None);
        assert_eq!(now_failed(&lost, Some(0)), ApiError::db(&lost.error));
        // Any other failure of an audit statement is the database's too.
        let other = DbError::Query {
            sqlstate: Some("57014".to_owned()),
            constraint: None,
            message: "canceling statement due to statement timeout".to_owned(),
        };
        let timeout = wave(other.clone(), Some(1));
        assert_eq!(now_failed(&timeout, Some(0)), ApiError::db(&other));
    }

    /// Targets without a scope check to ride in are a `500`; no targets, or a check, pass.
    #[test]
    fn targets_without_a_scope_check_are_an_internal_error() {
        use zn_sql::Ident;
        use zn_sql::query::Cond;

        let noted = std::collections::BTreeMap::from([(
            Ident::new("demo_group").unwrap_or_else(|e| panic!("{e}")),
            std::collections::BTreeSet::from([4]),
        )]);
        let targets = super::free_targets(&noted).unwrap_or_else(|e| panic!("{}", e.message));
        assert_ne!(targets, Cond::True);
        let refused = super::every_target_checked(0, &targets).err();
        assert_eq!(
            refused.as_ref().map(|e| (e.status, e.code)),
            Some((
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                crate::error::code::INTERNAL
            ))
        );
        assert!(super::every_target_checked(1, &targets).is_ok());
        assert!(super::every_target_checked(0, &Cond::True).is_ok());
        let none = super::free_targets(&std::collections::BTreeMap::new())
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(none, Cond::True);
    }

    #[test]
    fn a_deletes_walk_rows_are_charged_only_with_a_deleted_root() {
        assert_eq!(super::walk_rows(1, 249), 250);
        assert_eq!(super::walk_rows(2, 0), 2);
        assert_eq!(super::walk_rows(usize::MAX, 1), usize::MAX);
        assert_eq!(super::answered(1, 249), 250);
        assert_eq!(super::answered(0, 249), 0);
        assert_eq!(super::answered(u64::MAX, 1), u64::MAX);
    }

    // ── a credential write that lost to another transaction | #762 ──

    #[test]
    fn a_credential_writes_lost_deadlock_is_a_conflict_to_retry() {
        use std::time::Duration;
        use zn_auth::AuthError;
        use zn_sql::DbError;
        use zn_sql::audit::AuditError;
        let lost = |s: &str| DbError::Query {
            sqlstate: Some(s.to_owned()),
            constraint: None,
            message: "deadlock detected".into(),
        };
        for e in [
            AuthError::Database(lost("40P01")),
            AuthError::Database(lost("55P03")),
            AuthError::Database(lost("40001")),
        ] {
            let answer = super::auth_error(&e);
            assert_eq!(
                (answer.status, answer.code, answer.retry_after),
                (
                    axum::http::StatusCode::CONFLICT,
                    crate::error::code::LOCKED,
                    Some(Duration::from_secs(1))
                ),
                "{e:?}"
            );
        }
        // Any other database failure stays a 500, and a credential refusal keeps its own code.
        let other = super::auth_error(&AuthError::Database(lost("23505")));
        assert_eq!(other.status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        // The audit append's own error, the one shape that reaches its arm, answers as
        // `ApiError::db` does: a `500` without its text.
        let shape = DbError::Decode("the audit append answered another shape than one seq".into());
        let audit = super::auth_error(&AuthError::Audit(AuditError::Append(shape.clone())));
        let db = crate::error::ApiError::db(&shape);
        assert_eq!((audit.status, audit.code), (db.status, db.code));
        assert_eq!(audit.status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        let taken = super::auth_error(&AuthError::LoginTaken);
        assert_eq!(taken.code, "ZN-A517");
    }

    /// A delete job term counts as reading every table, so a run whose filter holds one goes op by
    /// op: the stricter answer.
    #[test]
    fn a_delete_job_term_counts_as_reading_every_table() {
        use zn_sql::query::{CascadeTerm, Cond, Jobs, Without};
        let id = |n: &str| zn_sql::Ident::new(n).unwrap_or_else(|e| panic!("{e:?}"));
        let own = id("demo_item");
        let term = Cond::Cascade(Box::new(CascadeTerm::Without(Without {
            jobs: Jobs::Hiding,
            row: Some((
                own.clone(),
                zn_sql::query::Col {
                    alias: id("t0"),
                    column: id("id"),
                },
            )),
            refs: vec![],
        })));
        assert!(super::reads_any(&term, &[&own]));
        // A table the term names nowhere too: every table.
        let other = id("demo_tag");
        assert!(super::reads_any(&term, &[&other]));
        assert!(super::reads_any(&Cond::Not(Box::new(term)), &[&own]));
    }

    /// What is still to come after an op: a create or delete of a model's rows sets off any watch
    /// of it, an update only a watch of a field it writes (or of the columns every update sets),
    /// and nothing before the first write or once the ops are past.
    #[test]
    fn what_comes_after_an_op_sets_off_only_the_watches_it_reaches() {
        let mut coming: super::Coming<u8> = super::Coming::default();
        let triggers = |t: &[&str]| {
            t.iter()
                .map(|&t| t.to_owned())
                .collect::<std::collections::BTreeSet<_>>()
        };
        coming.fields(0, 1, ["currency"].into_iter());
        coming.fields(1, 2, ["price"].into_iter());
        coming.rows(2, 3);
        // Nothing comes before the set's first write is placed.
        assert!(!coming.sets_off(2, &triggers(&["price"])));
        coming.from = Some(1);
        assert!(coming.sets_off(2, &triggers(&["price", "quantity"])));
        assert!(!coming.sets_off(2, &triggers(&["quantity"])));
        assert!(coming.sets_off(2, &triggers(&["updated_at"])));
        assert!(coming.sets_off(3, &triggers(&["anything"])));
        assert!(
            !coming.sets_off(1, &triggers(&["currency"])),
            "op 0 is written"
        );
        assert!(
            !coming.sets_off(4, &triggers(&["price"])),
            "no op on model 4"
        );
        coming.from = Some(3);
        assert!(!coming.sets_off(2, &triggers(&["price"])));
        assert!(!coming.sets_off(3, &triggers(&["anything"])));
    }

    // ── A delete run reads the plan, never the whole registry | #942 ──

    /// [`super::run_deletes`] as it was before the plan's index: each model reached scans every
    /// field of the registry. The reference the index must answer exactly like.
    fn scan_deletes(
        registry: &zn_engine::registry::Registry,
        model: &zn_engine::registry::Model,
    ) -> Option<Vec<zn_sql::Ident>> {
        use zn_engine::manifest::{FieldKind, OnDelete};
        use zn_engine::registry::{ModelRef, Storage};
        let mut reached: Vec<ModelRef> = vec![model.handle()];
        let mut i = 0;
        while let Some(&target) = reached.get(i) {
            i += 1;
            for other in registry.models() {
                for f in other.fields() {
                    if f.target != Some(target) {
                        continue;
                    }
                    if let FieldKind::Ref {
                        on_delete: OnDelete::Cascade,
                        ..
                    } = f.kind
                    {
                        if other.handle() == model.handle() {
                            return None;
                        }
                        if !reached.contains(&other.handle()) {
                            reached.push(other.handle());
                        }
                    }
                }
            }
        }
        let mut tables: Vec<zn_sql::Ident> = Vec::new();
        let mut add = |t: &zn_sql::Ident| {
            if !tables.contains(t) {
                tables.push(t.clone());
            }
        };
        for m in &reached {
            if let Some(m) = registry.get(*m) {
                add(&m.table);
            }
        }
        for other in registry.models() {
            let inside = reached.contains(&other.handle());
            for f in other.fields() {
                let Some(target) = f.target else { continue };
                let into = reached.contains(&target);
                match (&f.kind, &f.storage) {
                    (FieldKind::Ref { on_delete, .. }, _) if into => {
                        if other.handle() == model.handle()
                            || (inside && *on_delete == OnDelete::Restrict)
                        {
                            return None;
                        }
                        if *on_delete == OnDelete::SetNull {
                            add(&other.table);
                        }
                    }
                    (FieldKind::RefMany { .. }, Storage::Link(link)) if into || inside => add(link),
                    _ => {}
                }
            }
        }
        Some(tables)
    }

    /// The registries of the engine fixtures (contacts, sales, invoicing and their bridge).
    fn engine_fixtures() -> zn_engine::registry::Registry {
        let manifests: Vec<zn_engine::manifest::Manifest> = [
            include_str!("../../../zn-engine/tests/fixtures/contacts.json"),
            include_str!("../../../zn-engine/tests/fixtures/sales.json"),
            include_str!("../../../zn-engine/tests/fixtures/invoicing.json"),
            include_str!("../../../zn-engine/tests/fixtures/sales_invoicing.json"),
        ]
        .iter()
        .map(|t| serde_json::from_str(t).unwrap_or_else(|e| panic!("{e}")))
        .collect();
        zn_engine::registry::Registry::load(&manifests, &zn_engine::physical::Catalog::default())
            .unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// A registry of `n` models (`n` a multiple of 4) of 14 fields: each references the first
    /// with `set_null` and links to it, and, unless its number is a multiple of 4, the model
    /// before it with `cascade`: chains of four models a delete of the chain's first reaches.
    fn delete_scale(n: usize) -> zn_engine::registry::Registry {
        let id = |i: usize| format!("wide:t{i:04}");
        let models: Vec<serde_json::Value> = (0..n)
            .map(|i| {
                let mut fields: Vec<serde_json::Value> = (0..10)
                    .map(|f| {
                        json!({
                            "name": format!("f{f}"), "stable_id": f + 1, "label": "A number",
                            "help": "A number", "type": { "kind": "int" },
                        })
                    })
                    .collect();
                fields.push(json!({
                    "name": "first", "stable_id": 11, "label": "First", "help": "The first model",
                    "type": { "kind": "ref", "target": id(0), "on_delete": "set_null" },
                }));
                fields.push(json!({
                    "name": "tags", "stable_id": 12, "label": "Tags", "help": "Links to the first",
                    "type": { "kind": "ref_many", "target": id(0) },
                }));
                if i % 4 != 0 {
                    fields.push(json!({
                        "name": "up", "stable_id": 13, "label": "Up", "help": "The model before",
                        "type": { "kind": "ref", "target": id(i - 1), "on_delete": "cascade" },
                    }));
                }
                json!({
                    "id": id(i), "stable_id": i + 1, "label": "Wide", "help": "A wide model",
                    "fields": fields,
                })
            })
            .collect();
        let manifest: zn_engine::manifest::Manifest = serde_json::from_value(json!({
            "format": 1,
            "module": {
                "name": "wide", "version": "0.1.0", "framework": "^0.1", "label": "Wide",
                "summary": "Many models for the delete run's scale test",
            },
            "models": models,
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        zn_engine::registry::Registry::load(&[manifest], &zn_engine::physical::Catalog::default())
            .unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// Every model of the demo, the engine fixtures and a patched demo answers as the scan did.
    #[test]
    fn a_delete_run_answers_as_the_registry_scan_did() {
        let field = |name: &str, target: &str, on_delete: &str| {
            json!([{
                "name": name, "stable_id": 90, "label": name, "help": "A test reference",
                "type": { "kind": "ref", "target": target, "on_delete": on_delete },
            }])
        };
        let registries = [
            crate::records::demo(),
            engine_fixtures(),
            demo_with("demo:note", &field("origin", "demo:item", "restrict")),
            demo_with("demo:item", &field("first", "demo:note", "cascade")),
        ];
        let (mut some, mut none) = (0, 0);
        for r in &registries {
            let plan = zn_logic::Plan::new(r);
            for m in r.models() {
                let answer = super::run_deletes(r, &plan, m);
                assert_eq!(answer, scan_deletes(r, m), "{}", m.id);
                if answer.is_some() {
                    some += 1;
                } else {
                    none += 1;
                }
            }
        }
        assert!(some > 0 && none > 0, "both answers are met: {some} {none}");
    }

    /// A delete run reads the same fields in a registry of 20 models as in one of 2,000, and
    /// answers as the scan did there.
    #[test]
    fn a_delete_run_does_not_grow_with_the_registry() {
        let walk = |n: usize| {
            let r = delete_scale(n);
            let plan = zn_logic::Plan::new(&r);
            let chain = r
                .model(&format!("wide:t{:04}", n - 4))
                .unwrap_or_else(|| panic!("chain"));
            let mut visits = 0;
            let answer = super::walk_deletes(&r, &plan, chain, &mut visits);
            assert_eq!(answer, scan_deletes(&r, chain));
            // Every 32nd model and the first (whose references reach every model) answer as the
            // scan did too.
            for m in r.models().iter().step_by(32) {
                assert_eq!(
                    super::run_deletes(&r, &plan, m),
                    scan_deletes(&r, m),
                    "{}",
                    m.id
                );
            }
            let tables: Vec<String> = answer
                .unwrap_or_else(|| panic!("a chain deletes together"))
                .iter()
                .map(ToString::to_string)
                .collect();
            (tables, visits)
        };
        let (small, small_visits) = walk(20);
        let (large, large_visits) = walk(2_000);
        assert_eq!(small_visits, large_visits);
        // The chain's four tables and their four link tables.
        assert_eq!(small.len(), 8, "{small:?}");
        assert_eq!(large.len(), 8, "{large:?}");
    }

    /// A rule that reads another table is the one a moved record can miss after a wait, so only it is
    /// read twice. A delete job's term is judged on the record as it is after the wait.
    #[test]
    fn only_a_rule_on_another_table_is_read_again_after_a_miss() {
        use zn_sql::query::{CascadeTerm, Col, Cond, Exists, Jobs, TableRef, Without};
        let id = |s: &str| zn_sql::Ident::new(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        let col = |a: &str, c: &str| Col {
            alias: id(a),
            column: id(c),
        };
        let own = Cond::IsNull {
            col: col("a", "x"),
            negated: false,
        };
        let job = Cond::Cascade(Box::new(CascadeTerm::Without(Without {
            jobs: Jobs::Hiding,
            row: Some((id("demo_item"), col("a", "id"))),
            refs: vec![],
        })));
        let other = Cond::Exists(Box::new(Exists {
            from: TableRef {
                table: id("demo_unit"),
                alias: id("b"),
            },
            join: vec![(col("b", "id"), col("a", "owner"))],
            filter: Cond::True,
        }));
        for flat in [
            Cond::True,
            Cond::False,
            own.clone(),
            job.clone(),
            Cond::And(vec![
                own.clone(),
                Cond::Not(Box::new(own.clone())),
                job.clone(),
            ]),
        ] {
            assert!(!super::reads_related(&flat), "{flat:?}");
        }
        for reads in [
            other.clone(),
            Cond::Not(Box::new(other.clone())),
            Cond::Or(vec![own.clone(), other.clone()]),
            Cond::And(vec![own, Cond::Or(vec![job, other])]),
        ] {
            assert!(super::reads_related(&reads), "{reads:?}");
        }
    }

    /// An op that puts a record at a `when` value may fill its series date, so what reads that date
    /// is still to come before it; an op writing another value fills nothing (#1010).
    #[test]
    fn a_later_op_that_numbers_a_record_may_write_its_date() {
        let registry = demo_with(
            "demo:note",
            &serde_json::json!([
                { "name": "phase", "stable_id": 90, "label": "Phase", "help": "Phase",
                  "type": { "kind": "enum", "values": [
                      { "key": "open", "label": "Open" }, { "key": "filed", "label": "Filed" }] } },
                { "name": "filed_on", "stable_id": 91, "label": "Filed on", "help": "Its day",
                  "type": { "kind": "date" }, "pii": false },
                { "name": "file_number", "stable_id": 92, "label": "File number", "help": "Its number",
                  "type": { "kind": "string", "max": 40 }, "readonly": true, "pii": false,
                  "sequence": { "kind": "gapless", "format": "F{year}-{n:3}", "reset": "year",
                                "scope": [], "date": "filed_on",
                                "assign": { "when": { "phase": ["filed"] } }, "start": 1 } },
            ]),
        );
        let note = registry
            .model("demo:note")
            .unwrap_or_else(|| panic!("demo:note"))
            .handle();
        let triggers = std::collections::BTreeSet::from(["filed_on".to_owned()]);
        for (phase, fills) in [("filed", true), ("open", false)] {
            let values = serde_json::json!({ "phase": phase });
            let set = zn_runtime::WriteSet {
                ops: vec![zn_runtime::WriteOp::Update {
                    model: "demo:note".to_owned(),
                    id: zn_runtime::IdRef::Id(1),
                    values: values.as_object().cloned().unwrap_or_default(),
                }],
                ..zn_runtime::WriteSet::default()
            };
            let mut coming = crate::records::ops::coming(&registry, &set);
            coming.from = Some(0);
            assert_eq!(coming.sets_off(note, &triggers), fills, "{phase}");
        }
    }
}
