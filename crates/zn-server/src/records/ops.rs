//! Applies an action's write set through the normal write path as the caller (docs/decisions.md 2.2):
//! ops in order, inside the action's transaction. Each op is checked against the caller's access on
//! its model; it may target only models of the action's module and of the modules it depends on; it
//! may set a `readonly` field only when the action's module declared that field, never a computed
//! field, a system column, a file or `children`. Values are in logic's JSON form (2.1) and checked
//! like an API write; `{ "tmp": "<label>" }` names a record an earlier `create` of the same set made.
//! An action that declares `writes` may set only those fields on records of its own model (creates and
//! deletes, and records of other models, are not covered by `writes`).
//! A breach of these rules is `logic.contract`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value as Json, json};
use zn_engine::compile::{ROOT_ALIAS, Scope};
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, Model, ModelRef, Operation, Registry, Storage};
use zn_logic::{Filled, LogicFault, StoredColumns};
use zn_runtime::{IdRef, Labels, LogicCode, LogicError, WriteOp, WriteSet};
use zn_sql::Ident;
use zn_sql::query::{Col, Cond, Value};

use super::apply::{Coming, Ran, RunRow, Writer, fault, reads_any};
use super::callers::{self, Judged, Written};
use super::changes::{Changes, Links};
use super::fields::SYSTEM;
use super::{related_scope, scope};
use crate::caller::Caller;
use crate::error::ApiError;
use crate::state::AppState;

/// What the action wrote, in op order.
#[derive(Debug, Default)]
pub struct Applied {
    pub created: Vec<(String, i64)>,
    pub updated: Vec<(String, i64)>,
    pub deleted: Vec<(String, i64)>,
    /// The screen the answer opens (`open`, [`super::open`]), its label resolved to the id its create
    /// made; the caller puts it in its answer.
    pub open: Option<Json>,
}

impl Applied {
    pub fn json(&self) -> Json {
        let list = |l: &[(String, i64)]| {
            l.iter()
                .map(|(m, id)| json!({ "model": m, "id": id }))
                .collect::<Vec<_>>()
        };
        json!({
            "created": list(&self.created),
            "updated": list(&self.updated),
            "deleted": list(&self.deleted),
        })
    }
}

/// Which action is writing, for the rules on its ops.
pub struct Origin<'a> {
    /// The module whose bundle ran the function (the action's or schedule's declaring module, #932).
    pub module: &'a str,
    pub function: &'a str,
    /// The action's model and its declared `writes`; `None` declares nothing (an empty list is refused
    /// by `zn check`, and here it would allow no field, never any).
    pub writes: (&'a str, Option<&'a [String]>),
    /// The screen the caller answers on, for the set's `open`; `None` refuses any `open`
    /// (`ZN-L631`, a schedule run).
    pub screen: Option<super::open::Screen<'a>>,
}

fn breach(o: &Origin<'_>, op: usize, message: impl Into<String>) -> ApiError {
    fault(LogicFault::Logic {
        module: o.module.to_owned(),
        function: o.function.to_owned(),
        error: LogicError::new(LogicCode::Contract, format!("op {op}: {}", message.into())),
    })
}

/// Applies `set`; returns what it wrote, and puts in `scopes` the records whose scope the handler
/// checks before commit.
///
/// A record an earlier op of the set created or updated and a later op deletes is checked before
/// the first delete of that op's run, as it stands then, and not again after the write
/// ([`check_before_delete`]): its create or update answers `ZN-H403` in op order when it left the
/// caller's scope, and a record it left in scope is deleted as the delete op alone would. What a
/// scope reads of stored computes is settled first ([`Writer::settle_reads`]).
///
/// Consecutive updates of one model and field set, or deletes of one model, each record once, are
/// applied together as a run of at most the pool's lock cap (`ZN_LOCK_CAP`), cut again where one
/// update would bind more values than Postgres takes: the records their values name checked in one
/// statement per target model, then two statements whatever their number ([`Writer::update_run`],
/// [`Writer::delete_run`]; CLAUDE.md rule 17). A run that could answer otherwise than its ops
/// applied one at a time (a record missing, changed, held by another transaction or out of reach, or
/// a model the run rules leave out) writes nothing, gives back the locks its read took, and is
/// applied op by op instead, so the answer is always the one of the first failing op in op order.
/// Creates, and an error found while reading an op, end the run before them.
///
/// # Errors
/// `logic.contract` for an op breaking the rules, the caller's access errors, write errors.
pub async fn apply<'s>(
    w: &mut Writer<'s>,
    o: &Origin<'_>,
    set: &WriteSet,
    scopes: &mut Vec<Judged<'s>>,
) -> Result<Applied, ApiError> {
    let state = w.state;
    // Judged before the first op, so a refused `open` writes nothing (docs/decisions.md 2.2).
    let open = super::open::check(state, w.caller, o, set)?;
    let labels = set.labels();
    let mut made: HashMap<String, i64> = HashMap::new();
    let mut applied = Applied::default();
    let cap = usize::try_from(w.tx.lock_cap()).unwrap_or(usize::MAX);
    let mut run: Option<Run<'s>> = None;
    let mut pending = ScopeChecks::default();
    let checks = &mut pending;
    w.coming(coming(state.registry(), set));
    for (i, op) in set.ops.iter().enumerate() {
        let ctx = Op {
            o,
            i,
            labels: &labels,
            made: &made,
        };
        let step = match ctx.step(state, w.caller, op) {
            Ok(step) => step,
            Err(halt) => {
                if let Some(r) = run.take() {
                    r.flush(w, checks, &mut applied).await?;
                }
                return Err((*halt).answer(w).await);
            }
        };
        match step {
            Step::Create {
                model,
                tmp,
                changes,
                refs,
                scope,
            } => {
                if let Some(r) = run.take() {
                    r.flush(w, checks, &mut applied).await?;
                }
                check_refs(w, &refs).await?;
                let ids = w
                    .create(
                        model,
                        vec![super::apply::Draft::of(
                            &changes,
                            format!("/ops/{i}/values"),
                        )],
                    )
                    .await?;
                let Some(&id) = ids.first() else {
                    return Err(ApiError::internal("insert returned no id"));
                };
                let fires = callers::on_create(model);
                let label = if fires.is_empty() { None } else { tmp.clone() };
                if let Some(label) = tmp {
                    made.insert(label, id);
                }
                checks.check(Judged {
                    model,
                    scope,
                    id,
                    op: i,
                    label,
                    fires,
                });
                applied.created.push((model.id.clone(), id));
            }
            Step::Write(item) => {
                if let Some(r) = run.take_if(|r| !r.takes(&item, cap)) {
                    r.flush(w, checks, &mut applied).await?;
                }
                run.get_or_insert_with(Run::default).push(item);
            }
        }
    }
    if let Some(r) = run.take() {
        r.flush(w, checks, &mut applied).await?;
    }
    scopes.extend(pending.into_vec());
    applied.open = open.map(|o| o.resolve(&made)).transpose()?;
    Ok(applied)
}

/// One op being applied.
struct Op<'a> {
    o: &'a Origin<'a>,
    i: usize,
    labels: &'a Labels,
    made: &'a HashMap<String, i64>,
}

impl Op<'_> {
    fn breach(&self, message: impl Into<String>) -> ApiError {
        breach(self.o, self.i, message)
    }

    /// The id an `IdRef` names.
    fn target(&self, id: &IdRef) -> Result<i64, ApiError> {
        match id {
            IdRef::Id(i) => Ok(*i),
            IdRef::Tmp(label) => self
                .made
                .get(label)
                .copied()
                .ok_or_else(|| self.breach(format!("label {label:?} names no record yet"))),
        }
    }

    /// The stored id `value` names where a record of `target` is expected, and whether a `tmp` label
    /// named it (a record this set created, so the caller's own).
    fn id(&self, value: &Json, target: &str) -> Result<(i64, bool), ApiError> {
        let id = self
            .labels
            .id(self.i, value, target)
            .map_err(|e| self.breach(e.message))?;
        Ok((self.target(&id)?, matches!(id, IdRef::Tmp(_))))
    }

    /// The op's `values` as changes of `model`, checked like an API write in logic's JSON form; the
    /// stored records they name go to `refs`, in order, to check readable before the write (on an
    /// error, those named before it).
    fn changes<'m>(
        &self,
        registry: &'m Registry,
        model: &'m Model,
        values: &Map<String, Json>,
        creating: bool,
        refs: &mut Named<'m>,
    ) -> Result<Changes<'m>, ApiError> {
        let mut out = Changes {
            columns: Vec::new(),
            values: Vec::new(),
            fields: Vec::new(),
            links: Vec::new(),
            refs: Vec::new(),
            children: Vec::new(),
            files: Vec::new(),
        };
        if !creating && values.is_empty() {
            return Err(self.breach("an update with no values"));
        }
        for (name, json) in values {
            let field = self.writable(registry, model, name)?;
            let target = field.target.and_then(|t| registry.get(t));
            match (&field.kind, &field.storage) {
                (FieldKind::Ref { .. }, Storage::Column(c)) => {
                    let value = if json.is_null() {
                        None
                    } else {
                        let t =
                            target.ok_or_else(|| self.breach("a reference without a target"))?;
                        let (id, labelled) = self.id(json, &t.id)?;
                        if !labelled {
                            refs.push((field, vec![id]));
                        }
                        Some(Value::Int(id))
                    };
                    out.columns.push(c.clone());
                    out.values.push(value);
                    out.fields.push(field);
                }
                (_, Storage::Column(c)) => {
                    let value = zn_logic::json::from_json(&field.kind, json)
                        .map_err(|m| self.breach(format!("{}.{name}: {m}", model.id)))?;
                    out.columns.push(c.clone());
                    out.values.push(value);
                    out.fields.push(field);
                }
                (FieldKind::RefMany { .. }, Storage::Link(_)) => {
                    let t = target.ok_or_else(|| self.breach("a reference without a target"))?;
                    let items = match json {
                        Json::Null => Vec::new(),
                        Json::Array(items) => items.clone(),
                        _ => return Err(self.breach(format!("{name}: expected a list of ids"))),
                    };
                    let mut ids = Vec::with_capacity(items.len());
                    let mut stored = Vec::new();
                    for item in &items {
                        let (id, labelled) = self.id(item, &t.id)?;
                        if !ids.contains(&id) {
                            ids.push(id);
                            if !labelled {
                                stored.push(id);
                            }
                        }
                    }
                    refs.push((field, stored));
                    out.links.push((field, Links::Set(ids)));
                }
                _ => return Err(self.breach(format!("{name}: cannot be written"))),
            }
        }
        if creating
            && let Some(f) = model.fields().iter().find(|f| {
                f.required
                    && f.default.is_none()
                    && f.default_function.is_none()
                    && f.compute.is_none()
                    && f.column().is_some()
                    && !values.contains_key(&f.name)
            })
        {
            return Err(self.breach(format!("{}.{} is required", model.id, f.name)));
        }
        Ok(out)
    }

    /// The field `name` of `model` when the action may write it.
    fn writable<'m>(
        &self,
        registry: &Registry,
        model: &'m Model,
        name: &str,
    ) -> Result<&'m Field, ApiError> {
        if SYSTEM.contains(&name) {
            return Err(self.breach(format!("{name:?} is set by the framework")));
        }
        let Some(field) = model.field(name) else {
            super::echoable("names a field", name).map_err(|e| self.breach(e))?;
            return Err(self.breach(format!("{:?} has no field {name:?}", model.id)));
        };
        let why = if !registry.sees(self.o.module, &field.origin.module) {
            Some("is declared by a module the action's module does not depend on")
        } else if field.compute.is_some() {
            Some("is computed")
        } else if field.secret {
            Some("is secret")
        } else if field.sequence.is_some() {
            Some("is numbered by its sequence")
        } else if field.readonly && field.origin.module != self.o.module {
            Some("is read-only and declared by another module")
        } else {
            match field.kind {
                FieldKind::Children { .. } => Some("lists records pointing here"),
                FieldKind::File { .. } => Some("is a file"),
                _ => None,
            }
        };
        match why {
            Some(why) => Err(self.breach(format!("{}.{name} {why}", model.id))),
            None => Ok(field),
        }
    }

    /// Reads op `self.i` against the rules and the caller's access on its model; sends nothing.
    fn step<'s>(
        &self,
        state: &'s AppState,
        caller: &Caller,
        op: &WriteOp,
    ) -> Result<Step<'s>, Box<Halt<'s>>> {
        let model_id = match op {
            WriteOp::Create { model, .. }
            | WriteOp::Update { model, .. }
            | WriteOp::Delete { model, .. } => model,
            // Mail definitions are in the manifest; the host that queues the send comes with mail N1.
            WriteOp::SendMail { mail, .. } => {
                super::echoable("sends a mail", mail).map_err(|e| Halt::of(self.breach(e)))?;
                return Err(Halt::of(self.breach(format!(
                    "sends mail {mail:?}, but this server does not send mail yet"
                ))));
            }
        };
        let registry = state.registry();
        let Some(model) = registry.model(model_id) else {
            super::echoable("names a model", model_id).map_err(|e| Halt::of(self.breach(e)))?;
            return Err(Halt::of(
                self.breach(format!("{model_id:?} is not an installed model")),
            ));
        };
        if !registry.sees(self.o.module, &model.origin.module) {
            return Err(Halt::of(self.breach(format!(
                "{model_id:?} belongs to {:?}, which {:?} does not depend on",
                model.origin.module, self.o.module
            ))));
        }
        let mut refs = Vec::new();
        match op {
            WriteOp::Create { tmp, values, .. } => {
                let changes = match self.changes(registry, model, values, true, &mut refs) {
                    Ok(changes) => changes,
                    Err(error) => return Err(Box::new(Halt { refs, error })),
                };
                match scope(state, caller, model, Operation::Create, None) {
                    Ok(scope) => Ok(Step::Create {
                        model,
                        tmp: tmp.clone(),
                        changes,
                        refs,
                        scope,
                    }),
                    Err(error) => Err(Box::new(Halt { refs, error })),
                }
            }
            WriteOp::Update { id, values, .. } => {
                let (own, writes) = self.o.writes;
                if model.id == own
                    && let Some(writes) = writes
                    && let Some(name) = values.keys().find(|k| !writes.contains(k))
                {
                    super::echoable("sets a field", name).map_err(|e| Halt::of(self.breach(e)))?;
                    return Err(Halt::of(self.breach(format!(
                        "sets {name:?}, which the action's writes do not list"
                    ))));
                }
                let id = self.target(id).map_err(Halt::of)?;
                let changes = match self.changes(registry, model, values, false, &mut refs) {
                    Ok(changes) => changes,
                    Err(error) => return Err(Box::new(Halt { refs, error })),
                };
                match scope(state, caller, model, Operation::Update, None) {
                    Ok(scope) => Ok(Step::Write(Item {
                        model,
                        id,
                        scope,
                        write: Write::Update { changes, refs },
                        op: self.i,
                    })),
                    Err(error) => Err(Box::new(Halt { refs, error })),
                }
            }
            WriteOp::Delete { id, .. } => {
                let id = self.target(id).map_err(Halt::of)?;
                let scope =
                    scope(state, caller, model, Operation::Delete, None).map_err(Halt::of)?;
                Ok(Step::Write(Item {
                    model,
                    id,
                    scope,
                    write: Write::Delete,
                    op: self.i,
                }))
            }
            WriteOp::SendMail { .. } => Err(Halt::of(ApiError::internal("refused above"))),
        }
    }
}

/// Fails unless the caller may read every one of the stored `ids` the field points at: a write can
/// neither point at nor probe for records out of reach. Ids a `tmp` label named are left out: the
/// set created them, and the scope check after the write covers them.
async fn readable(w: &Writer<'_>, field: &Field, ids: &[i64]) -> Result<(), ApiError> {
    let Some(target) = field.target else {
        return Ok(());
    };
    let seen = w.readable(target, ids).await?;
    match ids.iter().find(|id| !seen.contains(id)) {
        Some(id) => Err(ApiError::no_record(*id)),
        None => Ok(()),
    }
}

// ── Runs: back-to-back updates or deletes of one model written together (rule 17) ──

/// The stored records an op's `ref` and `ref_many` values name, by field, in the order the op gives
/// them, to check readable before it writes ([`readable`]).
type Named<'s> = Vec<(&'s Field, Vec<i64>)>;

/// An op read and checked, ready to write.
enum Step<'s> {
    Create {
        model: &'s Model,
        tmp: Option<String>,
        changes: Changes<'s>,
        refs: Named<'s>,
        scope: Scope,
    },
    Write(Item<'s>),
}

/// An update or delete of one record.
struct Item<'s> {
    model: &'s Model,
    id: i64,
    scope: Scope,
    write: Write<'s>,
    /// Its op in the set.
    op: usize,
}

enum Write<'s> {
    Update {
        changes: Changes<'s>,
        refs: Named<'s>,
    },
    Delete,
}

/// An op that cannot be applied, with the records its values named before the failure: those are
/// checked first, as the op checked them while it was read (one statement per field, only on this
/// path), so an unreadable one still answers before the failure.
struct Halt<'s> {
    refs: Named<'s>,
    error: ApiError,
}

impl Halt<'_> {
    fn of(error: ApiError) -> Box<Self> {
        Box::new(Self {
            refs: Vec::new(),
            error,
        })
    }

    async fn answer(self, w: &Writer<'_>) -> ApiError {
        match check_refs(w, &self.refs).await {
            Ok(()) => self.error,
            Err(e) => e,
        }
    }
}

/// Consecutive updates of one model and field set, or deletes of one model, each record once.
#[derive(Default)]
struct Run<'s> {
    items: Vec<Item<'s>>,
    /// The records of `items`, so a run of any length tells a repeated record at once.
    ids: HashSet<i64>,
}

impl<'s> Run<'s> {
    fn push(&mut self, item: Item<'s>) {
        self.ids.insert(item.id);
        self.items.push(item);
    }

    /// Whether `item` continues the run: same model and kind (and field set), another record, and
    /// still under the lock cap.
    fn takes(&self, item: &Item<'_>, cap: usize) -> bool {
        let Some(first) = self.items.first() else {
            return true;
        };
        let same = match (&first.write, &item.write) {
            (Write::Update { changes: a, .. }, Write::Update { changes: b, .. }) => {
                a.columns == b.columns
            }
            (Write::Delete, Write::Delete) => true,
            _ => false,
        };
        same && first.model.handle() == item.model.handle()
            && self.items.len() < cap
            && !self.ids.contains(&item.id)
    }

    /// The update rows of the run, in op order; `None` for deletes.
    fn rows(&self) -> Option<Vec<RunRow<'_, 's>>> {
        self.items
            .iter()
            .map(|item| match &item.write {
                Write::Update { changes, .. } => Some((item.id, changes)),
                Write::Delete => None,
            })
            .collect()
    }

    /// Writes the run, cut where one update would bind more values than Postgres takes
    /// ([`Writer::update_run_max`]; the lock cap cut it already), each piece together when that
    /// answers as its ops one at a time would, else op by op.
    async fn flush(
        self,
        w: &mut Writer<'s>,
        checks: &mut ScopeChecks<'s>,
        applied: &mut Applied,
    ) -> Result<(), ApiError> {
        let size = self.size(w)?;
        let mut items = self.items;
        while !items.is_empty() {
            let rest = items.split_off(size.min(items.len()));
            let piece = std::mem::replace(&mut items, rest);
            Run {
                items: piece,
                ids: HashSet::new(),
            }
            .write(w, checks, applied)
            .await?;
        }
        Ok(())
    }

    /// The most ops of this run one piece takes: for updates that go together the bind limit of
    /// their statement, measured on the whole run's condition (a piece's binds no more values).
    fn size(&self, w: &Writer<'s>) -> Result<usize, ApiError> {
        if let (Some(first), Some(rows)) = (self.items.first(), self.rows())
            && rows.len() > 1
            && let Some(filter) = w.update_run_rows(first.model, &first.scope, &rows)?
        {
            return Ok(w.update_run_max(first.model, filter, &rows)?.max(1));
        }
        Ok(self.items.len().max(1))
    }

    /// Writes one piece of the run together when that answers as its ops one at a time would, else
    /// op by op; counts how it went ([`RunMeter`]).
    async fn write(
        self,
        w: &mut Writer<'s>,
        checks: &mut ScopeChecks<'s>,
        applied: &mut Applied,
    ) -> Result<(), ApiError> {
        let Some(first) = self.items.first() else {
            return Ok(());
        };
        let model = first.model;
        if matches!(first.write, Write::Delete) {
            let ids = self.items.iter().map(|i| i.id);
            check_before_delete(w, model, &first.scope, ids, checks).await?;
        }
        if let Some(last) = self.items.last() {
            w.coming_from(last.op + 1);
        }
        let mut filled = Filled::new();
        let ran = if self.items.len() < 2 {
            None
        } else {
            Some(match &first.write {
                Write::Update { .. } => match self.update(w).await? {
                    Ok(dates) => {
                        filled = dates;
                        Ran::Together
                    }
                    Err(ran) => ran,
                },
                Write::Delete => {
                    let ids: Vec<i64> = self.items.iter().map(|i| i.id).collect();
                    w.delete_run(model, &first.scope, &ids).await?
                }
            })
        };
        if let Some(ran) = ran {
            w.state.run_meter().record(ran, self.items.len());
        }
        let together = ran == Some(Ran::Together);
        for Item {
            id,
            scope,
            write,
            op,
            ..
        } in self.items
        {
            let fires = match &write {
                Write::Update { changes, .. } => Some(callers::on_update(model, changes)),
                Write::Delete => None,
            };
            let dates: Vec<&str> = if together {
                let on_it = filled.iter().filter(|(_, ids)| ids.contains(&id));
                on_it.map(|(date, _)| *date).collect()
            } else {
                w.coming_from(op + 1);
                write_one(w, model, &scope, id, write).await?
            };
            if let Some(mut fires) = fires {
                callers::on_filled(model, &mut fires, &dates);
                applied.updated.push((model.id.clone(), id));
                checks.check(Judged {
                    model,
                    scope,
                    id,
                    op,
                    label: None,
                    fires,
                });
            } else {
                applied.deleted.push((model.id.clone(), id));
            }
        }
        Ok(())
    }

    /// Writes an update run together and answers the series dates it filled
    /// ([`Writer::update_run`]), or says why it goes op by op, with nothing written. The records the
    /// run's values name are checked in one statement per target model; a target that is the run's
    /// own model, or whose read scope reads its table, goes op by op, since an earlier op of the run
    /// could change what the caller reads there.
    async fn update(&self, w: &mut Writer<'s>) -> Result<Result<Filled<'s>, Ran>, ApiError> {
        let (Some(first), Some(rows)) = (self.items.first(), self.rows()) else {
            return Ok(Err(Ran::Static));
        };
        let model = first.model;
        let mut named: Vec<(ModelRef, Vec<i64>, HashSet<i64>)> = Vec::new();
        for item in &self.items {
            let Write::Update { refs, .. } = &item.write else {
                return Ok(Err(Ran::Static));
            };
            for (field, ids) in refs {
                let Some(target) = field.target else { continue };
                if target == model.handle() {
                    return Ok(Err(Ran::Static));
                }
                let at = if let Some(at) = named.iter().position(|(t, ..)| *t == target) {
                    at
                } else {
                    named.push((target, Vec::new(), HashSet::new()));
                    named.len() - 1
                };
                if let Some((_, all, seen)) = named.get_mut(at) {
                    all.extend(ids.iter().filter(|id| seen.insert(**id)));
                }
            }
        }
        let Some(filter) = w.update_run_rows(model, &first.scope, &rows)? else {
            return Ok(Err(Ran::Static));
        };
        for (target, ..) in &named {
            if let Some(read) = related_scope(w.state, w.caller, *target, Operation::Read)?
                && reads_any(&read.rows, &[&model.table])
            {
                return Ok(Err(Ran::Static));
            }
        }
        for (target, ids, _) in &named {
            let seen: HashSet<i64> = w.readable(*target, ids).await?.into_iter().collect();
            if ids.iter().any(|id| !seen.contains(id)) {
                return Ok(Err(Ran::Unreadable));
            }
        }
        w.update_run(model, filter, &rows).await
    }
}

/// What the runs of the write path did since start (rule 20; read by `metrics.rs` as
/// `zn_write_runs_total`, `zn_write_run_ops_alone_total`, `zn_write_run_ops_unsettled_total` and
/// `zn_write_settles_total`): runs written together, runs that
/// went op by op after their checks, their locking read or their write, or because their
/// transaction set its savepoints, by reason, the ops a static reason sent op by op, and the
/// settles before a delete or an update of a record a condition may lock. Counts
/// only, never a tenant (rule 20); runs of one op are not counted.
#[derive(Debug, Default)]
pub struct RunMeter {
    together: AtomicU64,
    skipped: AtomicU64,
    mismatched: AtomicU64,
    unreadable: AtomicU64,
    static_ops: AtomicU64,
    savepoints: AtomicU64,
    unsettled_ops: AtomicU64,
    settles_named: AtomicU64,
    settles_every: AtomicU64,
}

/// A snapshot of [`RunMeter`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunStat {
    /// Runs written together.
    pub together: u64,
    /// Runs whose locking read left out a row another transaction holds.
    pub skipped: u64,
    /// Runs whose locking read missed a row that is gone or no longer matches, or whose write met
    /// one no longer matching.
    pub mismatched: u64,
    /// Runs with a value naming a record the caller cannot read.
    pub unreadable: u64,
    /// Ops of runs a static reason sent op by op (decisions 2.3 "Writes in runs").
    pub static_ops: u64,
    /// Runs sent op by op because their transaction set its savepoints already
    /// ([`zn_sql::db::SAVEPOINTS`]).
    pub savepoints: u64,
    /// Ops of delete runs sent op by op because the run's own deletes change a stored value its
    /// rule reads.
    pub unsettled_ops: u64,
    /// Settles before a delete, or an update of a record a condition may lock, of the computes its
    /// rules read ([`Writer::settle_reads`]).
    pub settles_named: u64,
    /// Those of every due compute, for a rule with a column the write path cannot place.
    pub settles_every: u64,
}

impl RunMeter {
    fn record(&self, ran: Ran, ops: usize) {
        let (counter, n) = match ran {
            Ran::Together => (&self.together, 1),
            Ran::Skipped => (&self.skipped, 1),
            Ran::Mismatch => (&self.mismatched, 1),
            Ran::Unreadable => (&self.unreadable, 1),
            Ran::Static => (&self.static_ops, u64::try_from(ops).unwrap_or(u64::MAX)),
            Ran::Savepoints => (&self.savepoints, 1),
            Ran::Unsettled => (&self.unsettled_ops, u64::try_from(ops).unwrap_or(u64::MAX)),
        };
        counter.fetch_add(n, Ordering::Relaxed);
    }

    /// Counts one settle before a delete, or an update of a record a condition may lock, of `every`
    /// due compute or of those its rules read.
    pub(super) fn settled(&self, every: bool) {
        let counter = if every {
            &self.settles_every
        } else {
            &self.settles_named
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// The counts since start.
    #[must_use]
    pub fn snapshot(&self) -> RunStat {
        RunStat {
            together: self.together.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
            mismatched: self.mismatched.load(Ordering::Relaxed),
            unreadable: self.unreadable.load(Ordering::Relaxed),
            static_ops: self.static_ops.load(Ordering::Relaxed),
            savepoints: self.savepoints.load(Ordering::Relaxed),
            unsettled_ops: self.unsettled_ops.load(Ordering::Relaxed),
            settles_named: self.settles_named.load(Ordering::Relaxed),
            settles_every: self.settles_every.load(Ordering::Relaxed),
        }
    }
}

/// Writes one update or delete of record `id` as the op it is, after checking the records its
/// values name; answers the series dates an update filled ([`Writer::update`]).
async fn write_one<'m>(
    w: &mut Writer<'_>,
    model: &'m Model,
    scope: &Scope,
    id: i64,
    write: Write<'_>,
) -> Result<Vec<&'m str>, ApiError> {
    match write {
        Write::Update { changes, refs } => {
            check_refs(w, &refs).await?;
            w.update(model, scope, id, None, changes).await
        }
        Write::Delete => {
            if w.delete(model, scope, id).await? {
                Ok(Vec::new())
            } else {
                Err(ApiError::no_record(id))
            }
        }
    }
}

/// Checks the records `refs` name, field by field in order ([`readable`]).
async fn check_refs(w: &Writer<'_>, refs: &Named<'_>) -> Result<(), ApiError> {
    for (field, ids) in refs {
        readable(w, field, ids).await?;
    }
    Ok(())
}

// ── A record written then deleted in one set | #702 ──

/// The records whose scope the handler checks after a write set, in op order, indexed by record so
/// a delete takes its own at once ([`Checks::take`]): linear in the set whatever the order of its
/// ops. Each entry is a create's or update's record with the caller's scope of that op, keyed by
/// its model and id (generic only so a unit test needs no registry).
struct Checks<E, K = ModelRef> {
    /// The entries in op order; `None` once taken.
    items: Vec<Option<E>>,
    /// Where each record's entries are in `items`.
    at: HashMap<(K, i64), Vec<usize>>,
}

/// The scope checks of a write set: a model, the caller's scope of the op, the record's id. The
/// model keys its records' table: each model has a table of its own (the planner creates one per
/// model, named from its id or kept from its catalog entry), so no two models share an id space.
type ScopeChecks<'s> = Checks<Judged<'s>>;

impl<E, K> Default for Checks<E, K> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            at: HashMap::new(),
        }
    }
}

impl<E, K: std::hash::Hash + Eq + Copy> Checks<E, K> {
    fn push(&mut self, key: K, id: i64, entry: E) {
        self.at.entry((key, id)).or_default().push(self.items.len());
        self.items.push(Some(entry));
    }

    /// Takes out the entries of the records `ids` of `key`, in op order.
    fn take(&mut self, key: K, ids: impl IntoIterator<Item = i64>) -> Vec<E> {
        let mut at: Vec<usize> = ids
            .into_iter()
            .filter_map(|id| self.at.remove(&(key, id)))
            .flatten()
            .collect();
        at.sort_unstable();
        at.into_iter()
            .filter_map(|i| self.items.get_mut(i).and_then(Option::take))
            .collect()
    }

    /// The entries not taken, in op order.
    fn into_vec(self) -> Vec<E> {
        self.items.into_iter().flatten().collect()
    }
}

impl<'s> ScopeChecks<'s> {
    fn check(&mut self, judged: Judged<'s>) {
        self.push(judged.model.handle(), judged.id, judged);
    }
}

/// Checks, before the first delete of a run deleting the records `ids` of `model`, the scope and
/// the caller checks of those an earlier op of the set created or updated, as they stand then, and
/// takes them out of `checks`: a record deleted by the set is gone at the check after the write,
/// which would count it out of scope although it was not, while a create or update that really left
/// the caller's scope still answers `ZN-H403`, before the delete as in op order. The stored computes
/// those scopes and the delete's own (`delete_scope`) read are settled first
/// ([`Writer::settle_reads`]), so each is judged on what the ops so far leave. What a delete earlier
/// in the same run changes is not seen. One statement per model and scope, only when such a record
/// is deleted (rule 17).
async fn check_before_delete<'s>(
    w: &mut Writer<'s>,
    model: &Model,
    delete_scope: &Scope,
    ids: impl IntoIterator<Item = i64>,
    checks: &mut ScopeChecks<'s>,
) -> Result<(), ApiError> {
    let taken = checks.take(model.handle(), ids);
    if taken.is_empty() {
        return Ok(());
    }
    // Walked only when a compute is due.
    let deleted: Vec<i64> = taken.iter().map(|j| j.id).collect();
    let scopes = taken
        .iter()
        .map(|j| (j.model, &j.scope.rows, std::slice::from_ref(&j.id)));
    w.settle_reads(std::iter::once((model, &delete_scope.rows, &deleted[..])).chain(scopes))
        .await?;
    let written: Vec<Written<'_>> = taken.iter().map(Judged::written).collect();
    w.check_scopes(&written).await
}

/// The stored computes a condition reads.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Reads {
    /// The compute groups writing the columns it reads of the judged rows themselves, each with the
    /// ids of those rows.
    pub own: BTreeMap<(ModelRef, usize), Vec<i64>>,
    /// Those writing the columns it reads of related rows.
    pub related: BTreeSet<(ModelRef, usize)>,
    /// Whether it names a column on an alias nothing places: it may read any of them.
    pub unknown: bool,
}

impl Reads {
    /// Adds what `cond`, judging the rows `ids` of `table`, reads of the stored computes `stored`
    /// (by table), on any path: its own columns and every related table its subqueries join. Linear
    /// in `cond`, and in `ids` per own group read.
    pub fn add(&mut self, cond: &Cond, table: &Ident, ids: &[i64], stored: &StoredColumns) {
        let mut found = Self::default();
        found.walk(cond, &mut vec![(ROOT_ALIAS, table)], stored);
        for group in found.own.into_keys() {
            self.own.entry(group).or_default().extend(ids);
        }
        self.related.extend(found.related);
        self.unknown |= found.unknown;
    }

    /// Reads the judged rows' own values as a related row's: for whatever row they are due.
    pub fn any_row(&mut self) {
        self.related
            .extend(std::mem::take(&mut self.own).into_keys());
    }

    fn col(&mut self, col: &Col, aliases: &[(&str, &Ident)], stored: &StoredColumns) {
        // The first alias is the judged row's own.
        let Some(at) = aliases
            .iter()
            .rposition(|(alias, _)| *alias == col.alias.as_str())
        else {
            self.unknown = true;
            return;
        };
        let group = aliases
            .get(at)
            .and_then(|(_, table)| stored.get(*table))
            .and_then(|c| c.get(&col.column));
        if let Some(&group) = group {
            if at == 0 {
                self.own.entry(group).or_default();
            } else {
                self.related.insert(group);
            }
        }
    }

    fn walk<'c>(
        &mut self,
        cond: &'c Cond,
        aliases: &mut Vec<(&'c str, &'c Ident)>,
        stored: &StoredColumns,
    ) {
        match cond {
            Cond::True | Cond::False => {}
            Cond::Cmp { col, .. }
            | Cond::Local { col, .. }
            | Cond::In { col, .. }
            | Cond::IsNull { col, .. }
            | Cond::Like { col, .. } => self.col(col, aliases, stored),
            Cond::Row { terms, .. } => {
                for (col, _) in terms {
                    self.col(col, aliases, stored);
                }
            }
            Cond::RowIn { cols, .. } => {
                for col in cols {
                    self.col(col, aliases, stored);
                }
            }
            Cond::Cascade(term) => {
                for col in term.cols() {
                    self.col(col, aliases, stored);
                }
            }
            Cond::And(parts) | Cond::Or(parts) => {
                for part in parts {
                    self.walk(part, aliases, stored);
                }
            }
            Cond::Not(c) => self.walk(c, aliases, stored),
            Cond::Exists(e) => {
                aliases.push((e.from.alias.as_str(), &e.from.table));
                for (inner, outer) in &e.join {
                    self.col(inner, aliases, stored);
                    self.col(outer, aliases, stored);
                }
                self.walk(&e.filter, aliases, stored);
                aliases.pop();
            }
        }
    }
}

// ── What a write set still sends after an op | docs/decisions.md 7.20 part 4, #912 ──

/// The writes of `set` by op, for [`Writer::coming_from`]: an op naming a model that is not
/// installed, or sending mail, writes nothing (the first stops the set).
pub(super) fn coming(registry: &Registry, set: &WriteSet) -> Coming {
    let mut coming = Coming::default();
    for (i, op) in set.ops.iter().enumerate() {
        match op {
            WriteOp::Create { model, .. } | WriteOp::Delete { model, .. } => {
                if let Some(m) = registry.model(model) {
                    coming.rows(i, m.handle());
                }
            }
            WriteOp::Update { model, values, .. } => {
                if let Some(m) = registry.model(model) {
                    // What a record holds is not read here, so a date the op may fill counts.
                    let fills = m.date_fills(|name| values.get(name).and_then(Json::as_str));
                    let dates = fills.map(|f| f.date.name.as_str());
                    let names = values.keys().map(String::as_str);
                    coming.fields(i, m.handle(), names.chain(dates));
                }
            }
            WriteOp::SendMail { .. } => {}
        }
    }
    coming
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delete_takes_its_records_checks_in_op_order_and_leaves_the_rest() {
        let mut checks: Checks<&str, u8> = Checks::default();
        checks.push(1, 10, "create 10");
        checks.push(1, 11, "update 11");
        checks.push(2, 10, "update 10 of another model");
        checks.push(1, 10, "update 10");
        checks.push(1, 12, "update 12");
        // Asked in any order, with a record never written and one asked twice.
        assert_eq!(
            checks.take(1, [12, 99, 10, 12]),
            vec!["create 10", "update 10", "update 12"]
        );
        assert_eq!(checks.take(1, [10]), Vec::<&str>::new(), "taken once");
        assert_eq!(checks.take(3, [11]), Vec::<&str>::new(), "another key");
        checks.push(1, 10, "update 10 again");
        assert_eq!(
            checks.into_vec(),
            vec!["update 11", "update 10 of another model", "update 10 again"]
        );
        let empty: Checks<&str, u8> = Checks::default();
        assert_eq!(empty.into_vec(), Vec::<&str>::new());
    }

    fn id(name: &str) -> Ident {
        Ident::new(name).unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn col(alias: &str, column: &str) -> Col {
        Col {
            alias: id(alias),
            column: id(column),
        }
    }

    /// A condition on one column.
    fn cmp(alias: &str, column: &str) -> Cond {
        Cond::Cmp {
            col: col(alias, column),
            op: zn_sql::query::CmpOp::Eq,
            value: Value::Bool(false),
        }
    }

    /// The orders' `locked` and the contacts' `score`, each written by one of [`groups`].
    fn stored() -> StoredColumns {
        let (locked, score) = groups();
        StoredColumns::from([
            (id("shop_order"), HashMap::from([(id("locked"), locked)])),
            (id("shop_contact"), HashMap::from([(id("score"), score)])),
        ])
    }

    /// What `cond` on the orders reads, judging the rows 4 and 7.
    fn reads(cond: &Cond) -> Reads {
        let mut reads = Reads::default();
        reads.add(cond, &id("shop_order"), &[4, 7], &stored());
        reads
    }

    /// Reads of `group` of the judged rows themselves.
    fn own(group: (ModelRef, usize)) -> Reads {
        Reads {
            own: BTreeMap::from([(group, vec![4, 7])]),
            ..Reads::default()
        }
    }

    /// Reads of `group` of related rows.
    fn far(group: (ModelRef, usize)) -> Reads {
        Reads {
            related: BTreeSet::from([group]),
            ..Reads::default()
        }
    }

    /// A subquery on the contacts as `t1`, joined by (its column, the outer row's).
    fn related(join: (&str, &str), filter: Cond) -> Cond {
        use zn_sql::query::{Exists, TableRef};
        Cond::Exists(Box::new(Exists {
            from: TableRef {
                table: id("shop_contact"),
                alias: id("t1"),
            },
            join: vec![(col("t1", join.0), col("t0", join.1))],
            filter,
        }))
    }

    #[test]
    fn a_condition_names_the_stored_computes_it_reads_on_any_path() {
        let (locked, score) = groups();
        let none = Reads::default();
        assert_eq!(reads(&Cond::True), none);
        assert_eq!(reads(&Cond::False), none);
        assert_eq!(reads(&cmp("t0", "locked")), own(locked));
        assert_eq!(reads(&cmp("t0", "stage")), none);
        // The same column name on another table is not that table's compute.
        assert_eq!(reads(&cmp("t0", "score")), none);
        // A column on an alias nothing names may be any of them.
        let unplaced = Reads {
            unknown: true,
            ..Reads::default()
        };
        assert_eq!(reads(&cmp("t9", "stage")), unplaced);
        // Through a related table: its filter, or its join.
        assert_eq!(
            reads(&related(("id", "customer"), cmp("t1", "score"))),
            far(score)
        );
        assert_eq!(reads(&related(("id", "customer"), cmp("t1", "name"))), none);
        assert_eq!(
            reads(&related(("score", "customer"), Cond::True)),
            far(score)
        );
        // The outer side of a join is a column of the judged row.
        assert_eq!(reads(&related(("id", "locked"), Cond::True)), own(locked));
        // The subquery's alias ends with it.
        assert_eq!(
            reads(&Cond::And(vec![
                related(("id", "customer"), cmp("t1", "score")),
                cmp("t1", "name"),
            ])),
            Reads {
                unknown: true,
                ..far(score)
            }
        );
    }

    #[test]
    fn conditions_add_up_each_with_the_rows_it_judges() {
        let (locked, score) = groups();
        let (order, stored) = (id("shop_order"), stored());
        let mut both = Reads::default();
        for (cond, ids) in [
            (cmp("t0", "locked"), &[1][..]),
            (cmp("t0", "locked"), &[2][..]),
            (related(("id", "customer"), cmp("t1", "score")), &[3][..]),
        ] {
            both.add(&cond, &order, ids, &stored);
        }
        assert_eq!(
            both,
            Reads {
                own: BTreeMap::from([(locked, vec![1, 2])]),
                related: BTreeSet::from([score]),
                unknown: false,
            }
        );
    }

    #[test]
    fn every_kind_of_condition_names_what_it_reads() {
        use zn_sql::query::CmpOp;
        let (locked, _) = groups();
        let other = [
            Cond::In {
                col: col("t0", "locked"),
                values: vec![],
                negated: false,
            },
            Cond::IsNull {
                col: col("t0", "locked"),
                negated: true,
            },
            Cond::Like {
                col: col("t0", "locked"),
                pattern: "x".into(),
                case_insensitive: false,
                negated: false,
            },
            Cond::Row {
                terms: vec![
                    (col("t0", "stage"), Value::Int(1)),
                    (col("t0", "locked"), Value::Int(1)),
                ],
                op: CmpOp::Gt,
            },
            Cond::RowIn {
                cols: vec![col("t0", "stage"), col("t0", "locked")],
                rows: vec![],
            },
        ];
        for cond in other {
            let nested = Cond::Not(Box::new(Cond::Or(vec![Cond::False, cond])));
            assert_eq!(reads(&nested), own(locked));
        }
    }

    /// A delete job term reads its row's id and its reference columns, like any condition.
    #[test]
    fn a_delete_job_term_names_the_stored_computes_of_its_columns() {
        use zn_sql::query::{CascadeTerm, NotRelied};
        let id = |n: &str| Ident::new(n).unwrap_or_else(|e| panic!("{e:?}"));
        let (group, _) = groups();
        let order = id("shop_order");
        let stored = StoredColumns::from([(order.clone(), HashMap::from([(id("held"), group)]))]);
        for (column, expected) in [
            ("id", BTreeMap::new()),
            ("held", BTreeMap::from([(group, vec![4])])),
        ] {
            let term = Cond::Cascade(Box::new(CascadeTerm::NotRelied(NotRelied {
                table: order.clone(),
                id: Col {
                    alias: id(ROOT_ALIAS),
                    column: id(column),
                },
                own_job: None,
            })));
            let mut reads = Reads::default();
            reads.add(&term, &order, &[4], &stored);
            assert_eq!(
                reads,
                Reads {
                    own: expected,
                    ..Reads::default()
                },
                "{column}"
            );
        }
    }

    /// Two compute groups of two models of the demo registry.
    fn groups() -> ((ModelRef, usize), (ModelRef, usize)) {
        let reg = crate::records::demo();
        match reg.models() {
            [a, b, ..] => ((a.handle(), 0), (b.handle(), 1)),
            _ => panic!("two models"),
        }
    }

    #[test]
    fn reads_for_any_row_keep_every_group_and_no_id() {
        let (a, b) = groups();
        let mut read = Reads {
            own: BTreeMap::from([(a, vec![1, 2])]),
            related: BTreeSet::from([b]),
            unknown: true,
        };
        read.any_row();
        assert!(read.own.is_empty() && read.unknown);
        assert_eq!(read.related, BTreeSet::from([a, b]));
    }

    #[test]
    fn the_run_meter_counts_runs_by_outcome_and_static_ops_one_by_one() {
        let meter = RunMeter::default();
        assert_eq!(meter.snapshot(), RunStat::default());
        for (ran, ops) in [
            (Ran::Together, 100),
            (Ran::Together, 2),
            (Ran::Skipped, 5),
            (Ran::Mismatch, 3),
            (Ran::Unreadable, 4),
            (Ran::Static, 7),
            (Ran::Static, 2),
            (Ran::Savepoints, 6),
            (Ran::Savepoints, 2),
            (Ran::Unsettled, 3),
            (Ran::Unsettled, 5),
        ] {
            meter.record(ran, ops);
        }
        for every in [false, true, false] {
            meter.settled(every);
        }
        assert_eq!(
            meter.snapshot(),
            RunStat {
                together: 2,
                skipped: 1,
                mismatched: 1,
                unreadable: 1,
                static_ops: 9,
                savepoints: 2,
                unsettled_ops: 8,
                settles_named: 2,
                settles_every: 1,
            }
        );
    }
}
