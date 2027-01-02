//! Recomputing stored computes after an install or upgrade (`docs/decisions.md` sections 2.2 and 5):
//! when a module's `logic.sha256` changed, every stored compute it declares; otherwise those that are
//! new or whose `function` or `depends` changed. The calls are the groups of [`zn_logic::Plan`], the
//! same the write path runs: one per (model, declaring module, function), whose result holds every
//! stored field naming that function; they run in the tenant's runtime of [`zn_logic::Runtime`].
//!
//! A data migration: keyset pages in id order, one transaction per page that writes the changed values
//! and the step's cursor (`zn_module_step`) together, so a run that stopped resumes after the last page
//! that committed and a second run changes nothing (only values that differ are written). A page
//! locks its rows as it reads them (`FOR NO KEY UPDATE`, in id order like a write's wave) and holds
//! them until it commits, so an edit of one of them between the read and the write waits for the
//! page and is never overwritten with a value computed from what it replaced; an edit already in
//! flight is waited for (at most [`crate::PageLock`], below the request writers' lock wait, then
//! the page rolls back, releasing its rows, and is tried again) and its committed values are what
//! the page computes from. Rows a page reads through a path (a
//! `ref`, `children`) are not locked: an edit of one recomputes its dependents on the write path,
//! whose write of a locked row waits for the page and lands after it (docs/decisions.md section 5
//! "Recompute pages"). [`crate::PageRows`] sets the page size. A page whose compute call runs past
//! the logic deadline (`ZN-L601`) or out of its memory limit (`ZN-L602`) is rolled back and tried
//! again at half its rows, which stay halved for the rest of that group's pass over the tenant; a
//! page of one row past either holds the tenant (`ZN-M130`, [`crate::hold`]) after one more try
//! when it held one row on its first try. The deadline is [`crate::ComputeDeadline`]. Computes
//! receive empty params, so a stored value never depends on who or when. A page that commits after
//! holding its rows longer than [`crate::PageBudget`] (from its locking read to its commit) keeps
//! what it did, and the next pages ask for half the rows it held; after four committed pages in a
//! row held within half the budget the rows double again, never above what the compute limits
//! left ([`Pacer`]). A page of more than one row runs its statements under a `statement_timeout`
//! below the request writers' lock wait ([`statement_ceiling`]); a statement cancelled by it
//! (`57014`) rolls the page back and halves the rows like an overrun, and a page of one row keeps
//! the install pool's own bound, so every row is still recomputed. A compute call refused because
//! the tenant's last build of the module's runtime failed (`ZN-L608` carrying the rest of its
//! window) is waited out once, at most `ZN_LOGIC_LOAD_BACKOFF_MS` ([`Runtime::load_backoff`]), and
//! the same page is tried again; refused again, the step fails and the next run resumes from its
//! cursor (docs/decisions.md section 5 "Recompute pages"). Framework writes leave
//! `version`, `updated_at` and `updated_by` alone: no user changed the record.
//!
//! A new logic constraint does not check existing rows; it holds from the next write of each.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
#[cfg(feature = "test-clock")]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use zn_engine::manifest::{Field, Manifest};
use zn_engine::registry::{Field as RegistryField, Model, ModelRef, Registry};
use zn_logic::plan::{Group, Plan, Target};
use zn_logic::{Runtime, load, mixed, values};
use zn_runtime::{Batch, Call, ColumnSpec, Expect, LogicCode, Output};
use zn_sql::query::{CmpOp, Col, Cond, Dir, OrderBy, Select, TableRef, Update, Value};
use zn_sql::{Db, DbError, Ident, Opening};

use crate::apply::Retry;
use crate::error::{InstallError, PastLimit, Refused, RefusedBy};
use crate::record;
use crate::retrying::retrying_counted;

/// The stored computes `manifest` declares (on its own models and the models it extends), with the
/// id of the model each is on.
fn stored(manifest: &Manifest) -> Vec<(String, &Field)> {
    let own = manifest
        .models
        .iter()
        .flat_map(|m| m.fields.iter().map(move |f| (m.id.clone(), f)));
    let ext = manifest
        .extensions
        .iter()
        .flat_map(|e| e.fields.iter().map(move |f| (e.target.clone(), f)));
    own.chain(ext)
        .filter(|(_, f)| f.compute.as_ref().is_some_and(|c| c.store))
        .collect()
}

/// The stored computes of `target` to recompute against the tenant's `before` record, as (model id,
/// field name): all of them when the logic changed or the module is new to the tenant, else those
/// that are new or whose compute changed.
#[must_use]
pub fn due_fields(
    target: &Manifest,
    before: Option<&Manifest>,
    logic_changed: bool,
) -> BTreeSet<(String, String)> {
    let previous: BTreeMap<(String, u32), &Field> = before.map_or_else(BTreeMap::new, |b| {
        stored(b)
            .into_iter()
            .map(|(m, f)| ((m, f.stable_id), f))
            .collect()
    });
    stored(target)
        .into_iter()
        .filter(|(model, field)| {
            logic_changed
                || before.is_none()
                || previous
                    .get(&(model.clone(), field.stable_id))
                    .is_none_or(|old| old.compute != field.compute)
        })
        .map(|(model, field)| (model, field.name.clone()))
        .collect()
}

/// One call to recompute: the group at `index` of the plan's computes of `model`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Due {
    pub model: ModelRef,
    pub index: usize,
}

impl Due {
    /// The plan's group this names.
    #[must_use]
    pub fn group<'a>(&self, plan: &'a Plan) -> Option<&'a Group> {
        plan.computes(self.model).get(self.index)
    }
}

/// The groups a due group's result makes due: those watching one of the fields it writes.
fn feeds(plan: &Plan, due: Due) -> Vec<Due> {
    let Some(group) = due.group(plan) else {
        return vec![];
    };
    plan.watches(due.model)
        .iter()
        .filter(|w| group.fields.iter().any(|f| w.triggers.contains(f)))
        .filter_map(|w| match w.target {
            Target::Compute(index) => Some(Due {
                model: w.owner,
                index,
            }),
            Target::Constraint(_) => None,
        })
        .collect()
}

/// The groups to recompute, in dependency order: every group holding a `due` field, plus every group
/// that watches a field a due group writes (on any model, through any path), transitively. A group
/// runs after every due group feeding it; a cycle (which `zn check` refuses) keeps discovery order.
#[must_use]
pub fn schedule(registry: &Registry, plan: &Plan, due: &BTreeSet<(String, String)>) -> Vec<Due> {
    let mut found: Vec<Due> = Vec::new();
    for model in registry.models() {
        for (index, group) in plan.computes(model.handle()).iter().enumerate() {
            if group
                .fields
                .iter()
                .any(|f| due.contains(&(model.id.clone(), f.clone())))
            {
                found.push(Due {
                    model: model.handle(),
                    index,
                });
            }
        }
    }
    let mut next = 0;
    while let Some(&at) = found.get(next) {
        for fed in feeds(plan, at) {
            if !found.contains(&fed) {
                found.push(fed);
            }
        }
        next += 1;
    }
    let mut before: BTreeMap<Due, BTreeSet<Due>> = BTreeMap::new();
    for &at in &found {
        for fed in feeds(plan, at) {
            if fed != at {
                before.entry(fed).or_default().insert(at);
            }
        }
    }
    let mut placed: BTreeSet<Due> = BTreeSet::new();
    let mut order = Vec::with_capacity(found.len());
    while let Some(&ready) = found.iter().find(|d| {
        !placed.contains(*d)
            && before
                .get(*d)
                .is_none_or(|b| b.iter().all(|p| placed.contains(p)))
    }) {
        placed.insert(ready);
        order.push(ready);
    }
    order.extend(found.into_iter().filter(|d| !placed.contains(d)));
    order
}

/// A row to write: its id and the new value of every output column.
type Changed = (i64, Vec<Option<Value>>);

/// One page: the ids read and the stored values of the output columns.
struct Page {
    ids: Vec<i64>,
    current: Vec<Vec<Option<Value>>>,
}

impl Page {
    /// Takes the records `out` out, which are in the page's order.
    fn leave_out(&mut self, out: &[i64]) {
        let mut left = out.iter().peekable();
        let (ids, current) = (
            std::mem::take(&mut self.ids),
            std::mem::take(&mut self.current),
        );
        (self.ids, self.current) = ids
            .into_iter()
            .zip(current)
            .filter(|(id, _)| left.next_if_eq(&id).is_none())
            .unzip();
    }
}

fn ident(s: &str) -> Result<Ident, InstallError> {
    Ident::new(s).map_err(|e| InstallError::Record(e.to_string()))
}

async fn page(
    tx: &zn_sql::Tx,
    model: &Model,
    columns: &[Ident],
    after: i64,
    rows: NonZeroU32,
) -> Result<Page, InstallError> {
    let alias = ident("r")?;
    let col = |c: &Ident| Col {
        alias: alias.clone(),
        column: c.clone(),
    };
    let id = ident("id")?;
    let mut select = vec![col(&id)];
    select.extend(columns.iter().map(col));
    let q = Select {
        tenant: tx.tenant(),
        from: TableRef {
            table: model.table.clone(),
            alias: alias.clone(),
        },
        columns: select,
        filter: Cond::Cmp {
            col: col(&id),
            op: CmpOp::Gt,
            value: Value::Int(after),
        },
        order: vec![OrderBy {
            col: col(&id),
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit: Some(rows.get()),
        offset: None,
    };
    // Locked until the page commits: see the module documentation.
    let found = tx
        .select_for_update(&q)
        .await
        .map_err(InstallError::db(format!("reading {}", model.id)))?;
    let mut page = Page {
        ids: Vec::with_capacity(found.len()),
        current: Vec::with_capacity(found.len()),
    };
    for mut row in found {
        if let Some(Some(Value::Int(id))) = row.first().cloned() {
            row.remove(0);
            page.ids.push(id);
            page.current.push(row);
        }
    }
    Ok(page)
}

/// What one recompute needs besides its group.
pub(crate) struct Job<'a> {
    pub db: &'a Db,
    pub tenant: zn_sql::query::TenantId,
    pub registry: &'a Registry,
    pub plan: &'a Plan,
    pub runtime: &'a Arc<Runtime>,
    /// The step key prefix: the SHA-256 of the whole target (every module and its manifest's SHA-256),
    /// so progress toward another target is never reused.
    pub target_sha256: &'a str,
    pub rows: NonZeroU32,
    /// The page transactions' `lock_timeout` ([`crate::PageLock`]).
    pub page_lock: Duration,
    /// How long each page's compute call may run ([`crate::ComputeDeadline`]).
    pub compute: Duration,
    /// The most rows per write statement (`None`: as many as the bind parameters allow).
    pub write_rows: Option<NonZeroUsize>,
    /// How often a page that lost a deadlock or found its locks busy is tried again, before
    /// [`page_retry`] stretches it to the page lock wait.
    pub retry: Retry,
    /// How long a page may hold its rows before the next is halved ([`crate::PageBudget`]).
    pub page_budget: Duration,
    /// The `statement_timeout` of a page of more than one row ([`statement_ceiling`]).
    pub page_statement: Duration,
    /// What times a page's hold against `page_budget`.
    pub clock: &'a Clock,
    /// Whether a page's write refuses a computed reference it newly points at a record a delete job
    /// is deleting, passing the tenant over ([`InstallError::Frozen`]): on for every tenant but a
    /// held one, whose jobs cannot move until its data does (docs/decisions.md 2.2 "Deletes too
    /// big for one request").
    pub frozen_refs: bool,
    /// The stored computes the tenant had before this run: a total among them whose rows mix
    /// currencies keeps its stored value ([`had_before`]).
    pub had: &'a mixed::Had,
}

/// What the recompute pages of one tenant's run did (rule 20), for picking `ZN_INSTALL_PAGE_ROWS`
/// and `ZN_INSTALL_PAGE_LOCK_MS` from real numbers: reported per tenant and logged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Paging {
    /// Pages committed (the read that finds no more rows is not one).
    pub pages: u64,
    /// The longest committed page, from opening its transaction to its commit.
    pub longest_page: Duration,
    /// The longest compute call of one page (its deadline is [`crate::ComputeDeadline`]).
    pub longest_compute: Duration,
    /// Page tries that lost a deadlock or waited past the page lock wait and were tried again.
    pub lock_retries: u64,
    /// Page tries whose compute call ran past the logic deadline or out of its memory limit and
    /// were tried again at half the rows (at most `log2` of the page rows per compute group,
    /// docs/decisions.md section 5 "Recompute pages").
    pub halvings: u64,
    /// Pages of one row past the logic deadline or memory limit on their first try, never halved,
    /// that were given
    /// their one more try on a fresh runtime before the tenant would be held.
    pub second_tries: u64,
    /// Pages committed after holding their rows past the page budget ([`crate::PageBudget`]),
    /// each halving the next page unless it held one row (docs/decisions.md section 5 "Recompute
    /// pages").
    pub overruns: u64,
    /// Times the rows doubled back after pages held within half the budget ([`Pacer`]).
    pub growths: u64,
    /// Page tries whose statement ran past the page's `statement_timeout` ([`statement_ceiling`])
    /// and were tried again at half the rows.
    pub cancels: u64,
}

/// Recomputes `due` for the job's tenant; returns how many rows changed, adds its pages to
/// `paging` and the records whose total mixes currencies and kept its value to `kept`. `later`
/// holds the groups this run schedules after it ([`pass_fits`]).
///
/// # Errors
/// `ZN-M080` database, `ZN-M081` logic, `ZN-M083` a value that does not fit, `ZN-M160` values the
/// tenant's own records refuse, `ZN-M079` a group the plan does not hold or whose module has no
/// logic.
pub(crate) async fn run(
    job: &Job<'_>,
    due: Due,
    later: &[Due],
    paging: &mut Paging,
    (kept, empty): (&mut mixed::KeptTotals, &mut mixed::KeptTotals),
) -> Result<u64, InstallError> {
    let mut found = Stayed::default();
    let ran = pass(job, due, later, paging, &mut found).await;
    // Said also when the pass stopped: its committed pages are not read again.
    log_kept(job.tenant, &found.mixed);
    log_empty(job.tenant, "compute", &found.empty);
    if let (Some(model), Some(group)) = (job.registry.get(due.model), due.group(job.plan)) {
        kept.replace(model, group, found.mixed);
        empty.replace(model, group, found.empty);
    }
    ran
}

/// The records a pass left with their stored value.
#[derive(Default)]
struct Stayed {
    /// Their total mixes currencies.
    mixed: mixed::KeptTotals,
    /// A required field the compute reads holds no value (docs/decisions.md 5 "A held bridge").
    empty: mixed::KeptTotals,
}

/// [`run`] without the log of what it kept.
async fn pass(
    job: &Job<'_>,
    due: Due,
    later: &[Due],
    paging: &mut Paging,
    kept: &mut Stayed,
) -> Result<u64, InstallError> {
    let (Some(model), Some(group)) = (job.registry.get(due.model), due.group(job.plan)) else {
        return Err(InstallError::Record(
            "a recompute the installed plan does not hold".into(),
        ));
    };
    if !job.runtime.has(&group.module) {
        return Err(InstallError::Record(format!(
            "{} has stored computes but no logic bundle",
            group.module
        )));
    }
    let mut fields = Vec::new();
    let mut specs = Vec::new();
    let mut columns = Vec::new();
    for name in &group.fields {
        let field = model.field(name).filter(|f| f.column().is_some());
        let spec = field.and_then(|f| values::spec(name, &f.kind, f.required));
        let (Some(field), Some(spec)) = (field, spec) else {
            return Err(InstallError::Record(format!(
                "the stored compute {}.{name} has no column",
                model.id
            )));
        };
        if let Some(c) = field.column() {
            columns.push(c.clone());
        }
        fields.push(field);
        specs.push(spec);
    }
    let tree = load::Tree::of(group.depends.iter().map(String::as_str));
    let step = format!(
        "{}{}:{}:{}:{}",
        record::RECOMPUTE,
        job.target_sha256,
        model.id,
        group.module,
        group.function
    );
    let begin = InstallError::db("opening a transaction");
    let tx = job.db.begin(job.tenant).await.map_err(begin)?;
    let mut cursor = record::cursor(&tx, &group.module, &step).await?;
    tx.rollback()
        .await
        .map_err(InstallError::db("ending a read"))?;
    let pass = Pass {
        model,
        group,
        fields: &fields,
        specs: &specs,
        columns: &columns,
        tree: &tree,
        step: &step,
        later,
        refs: job.frozen_refs
            && fields
                .iter()
                .any(|f| matches!(f.kind, zn_engine::manifest::FieldKind::Ref { .. })),
    };
    let mut written = 0;
    let retry = page_retry(job.retry, job.page_lock);
    let mut pacer = Pacer::new(job.rows);
    // Times each page's hold against the page budget, for the whole pass.
    let meter = Meter::new(job.clock);
    // What the page at the cursor met past the deadline or the memory limit so far: reset when
    // the cursor moves.
    let mut here = Tried::default();
    // Each page is one transaction, tried again from its cursor after a lost deadlock or a row held
    // past the page lock wait (rolled back, so it holds nothing while it pauses), and at half its
    // rows after a compute call past the deadline or the memory limit (rolled back too; the engine
    // discarded that runtime, so the next call loads a fresh one). Those halvings set the pass's
    // ceiling, which only ever shrinks, so it sees at most log2(rows) + 1 calls past either limit
    // before it ends or holds the tenant, and a page of one row on its first try at the cursor
    // gets one more (`next_try`). Below the ceiling the budget paces the rows ([`Pacer`]), and a
    // statement cancelled by the page's statement bound halves them too.
    loop {
        let rows = pacer.rows;
        let tried = retrying_counted(retry, &step, &mut paging.lock_retries, async || {
            one_page(job, &pass, &meter, cursor, rows).await
        })
        .await;
        match tried {
            Ok(Some(page)) => {
                written += page.written;
                cursor = page.last;
                here = Tried::default();
                kept.mixed.add(model, group, &page.kept);
                kept.empty.add(model, group, &page.empty);
                committed(job, &step, &page, &mut pacer, paging);
            }
            Ok(None) => return Ok(written),
            Err(InstallError::PageLimit(page)) => {
                limited(job, &step, page, &mut pacer, &mut here, paging)?;
            }
            Err(e) if rows.get() > 1 && cancelled(&e) => {
                halved_after_cancel(job, &step, &e, &mut pacer, paging);
            }
            Err(e) => match refused_build(&e, job.runtime.load_backoff()) {
                Some(wait) if !here.waited => {
                    wait_out_build(job, &step, &e, wait).await;
                    here.waited = true;
                }
                _ => return Err(e),
            },
        }
    }
}

/// The rows of a page tried again after its compute call ran past the deadline or the memory
/// limit: half of `rows`, rounded down, or `None` for a page of one row, which cannot shrink.
#[must_use]
pub fn halve(rows: NonZeroU32) -> Option<NonZeroU32> {
    NonZeroU32::new(rows.get() / 2)
}

/// What the page at the cursor met past the deadline or the memory limit so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Tried {
    /// It was halved: its row was already tried in bigger pages, each on a fresh runtime.
    halved: bool,
    /// Its one more try at one row was used.
    again: bool,
    /// A refused build of its compute call was waited out once ([`refused_build`]).
    waited: bool,
}

/// After a page try past the deadline or the memory limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Try again at these rows.
    Halve(NonZeroU32),
    /// Try the page of one row once more, on a fresh runtime: a page that held one row on its
    /// first try at the cursor (a last page of one row, or one row per page) was tried only once.
    Again,
    /// Hold the tenant (`ZN-M130`).
    Hold,
}

/// What follows a try past the deadline or the memory limit of a page that held `read` rows when
/// `asked` were asked for: half the rows it held (the last page may hold fewer than asked), or, at
/// one row, one more try unless the page got there by halving or already had it. Bounded: every
/// halving shrinks the rows, and one row is tried at most twice.
fn next_try(read: u32, asked: NonZeroU32, here: Tried) -> Next {
    let held = NonZeroU32::new(read).map_or(asked, |r| r.min(asked));
    match halve(held) {
        Some(half) => Next::Halve(half),
        None if !here.halved && !here.again => Next::Again,
        None => Next::Hold,
    }
}

/// Calls the group's function on one page in the tenant's runtime of its module.
async fn compute(
    job: &Job<'_>,
    group: &Group,
    specs: &[ColumnSpec],
    batch: Batch,
) -> Result<Batch, InstallError> {
    let call = Call::new(&group.function, batch, Expect::Columns(specs.to_vec()))
        .params(json!({}))
        .cpu(job.compute);
    match job.runtime.call(job.tenant.0, &group.module, call).await? {
        Output::Columns(result) => Ok(result),
        _ => Err(InstallError::Record("a compute returned no columns".into())),
    }
}

/// The rows of `page` whose returned values differ from the stored ones, checked against their field.
fn changed(
    model: &Model,
    fields: &[&RegistryField],
    specs: &[ColumnSpec],
    result: &Batch,
    page: &Page,
) -> Result<Vec<Changed>, InstallError> {
    let mut rows = Vec::new();
    for (i, (&id, current)) in page.ids.iter().zip(&page.current).enumerate() {
        let mut next = Vec::with_capacity(fields.len());
        for (field, spec) in fields.iter().zip(specs) {
            let value = result
                .column(&spec.name)
                .ok_or_else(|| format!("column {} is missing", spec.name))
                .and_then(|c| values::read(&field.kind, c, i))
                .map_err(|message| InstallError::Value {
                    model: model.id.clone(),
                    field: field.name.clone(),
                    message,
                })?;
            next.push(value);
        }
        let same = next
            .iter()
            .zip(current)
            .all(|(a, b)| values::same(a.as_ref(), b.as_ref()));
        if !same {
            rows.push((id, next));
        }
    }
    Ok(rows)
}

/// One recompute of a group over every row of its model: what each page needs.
struct Pass<'a> {
    model: &'a Model,
    group: &'a Group,
    fields: &'a [&'a RegistryField],
    specs: &'a [ColumnSpec],
    columns: &'a [Ident],
    tree: &'a load::Tree,
    /// The step key of the cursor.
    step: &'a str,
    /// The groups this run schedules after this pass ([`pass_fits`]).
    later: &'a [Due],
    /// Whether the page's writes check the references they newly set ([`Job::frozen_refs`] and a
    /// reference among the group's fields).
    refs: bool,
}

/// One committed page: its last id, the rows it changed, how long it took and how long its compute
/// call took, how many rows it read and how long it held them (by the pass's [`Meter`]).
struct Paged {
    last: i64,
    written: u64,
    took: Duration,
    compute: Duration,
    rows: u32,
    held: Duration,
    /// Its records whose total mixes currencies and kept the stored value.
    kept: Vec<i64>,
    /// Its records whose compute reads a required field without a value: not computed.
    empty: Vec<i64>,
}

/// Recomputes the page after `cursor` in one transaction, advancing the step's cursor with it;
/// returns what the page did, or `None` past the last row. The records whose total mixes currencies
/// keep their stored value when the tenant had the total before ([`Job::had`]), and the others are
/// written with the page; a new total holds the tenant ([`compute_page`]).
async fn one_page(
    job: &Job<'_>,
    p: &Pass<'_>,
    meter: &Meter<'_>,
    cursor: i64,
    rows: NonZeroU32,
) -> Result<Option<Paged>, InstallError> {
    let model = p.model;
    let started = Instant::now();
    // The page lock wait and the statement bound ride in the BEGIN text: no statement more. A page
    // of one row keeps the install pool's own bound, so no row is ever refused for its time.
    let opening = Opening {
        statement: (rows.get() > 1).then_some(job.page_statement),
        lock: Some(job.page_lock),
        ..Opening::default()
    };
    let tx = job
        .db
        .begin_with(job.tenant, opening)
        .await
        .map_err(InstallError::db("opening a transaction"))?;
    // The page holds its first row from this read on: its hold is timed from here to the commit.
    let locking = Instant::now();
    let page = page(&tx, model, p.columns, cursor, rows).await?;
    let Some(&last) = page.ids.last() else {
        tx.rollback()
            .await
            .map_err(InstallError::db("ending a read"))?;
        return Ok(None);
    };
    let read = u32::try_from(page.ids.len()).unwrap_or(rows.get());
    let Computed {
        page,
        to_write,
        kept,
        empty,
        took: compute_took,
    } = match compute_page(job, p, meter, &tx, page, rows).await {
        Ok(computed) => computed,
        Err(e) => {
            // Ended here rather than dropped, so the connection stays open for the next try.
            if let Err(rolled) = tx.rollback().await {
                tracing::warn!(error = %rolled, "ending a page whose compute failed");
            }
            return Err(e);
        }
    };
    let written = to_write.len() as u64;
    if let Some(checked) = write_changed(job, p, &tx, &page, to_write).await? {
        // The page's read locked its rows, so none went meanwhile: a row the write left out points
        // at a record being deleted, and no read is needed to tell. The page rolls back and the
        // tenant is passed over.
        tx.rollback()
            .await
            .map_err(InstallError::db("ending a page that met a delete job"))?;
        return Err(InstallError::Frozen {
            model: model.id.clone(),
            target: checked.first().map_or_default(|c| c.target.clone()),
            checked,
        });
    }
    record::advance(&tx, &p.group.module, p.step, last).await?;
    tx.commit().await.map_err(InstallError::db(format!(
        "committing a page of {}",
        model.id
    )))?;
    let held = meter.held(locking);
    Ok(Some(Paged {
        last,
        written,
        took: started.elapsed(),
        compute: compute_took,
        rows: read,
        held,
        kept,
        empty,
    }))
}

/// A page's computed values: the page without the records it keeps as stored, the rows to write,
/// those records (their total mixes currencies, or a required field they read holds no value) and
/// how long the compute calls took.
struct Computed {
    page: Page,
    to_write: Vec<Changed>,
    kept: Vec<i64>,
    empty: Vec<i64>,
    took: Duration,
}

/// Loads `page`'s batch and calls the group on it. When the call refuses a total whose rows mix
/// currencies (`ZN-H871`), the records that mix were found in that same batch ([`mixed::found`]): a
/// total the tenant had keeps its stored value for them, and the others are loaded and computed
/// once more, together, in the same transaction (one batch and one call more for a page that mixes,
/// however many of its records do); a new total has nothing to keep and is the hold's error, naming
/// the first of them. A record that reads a required field without a value is not computed either,
/// whether the value is new or not: the batch says which, and the others are loaded again together.
async fn compute_page(
    job: &Job<'_>,
    p: &Pass<'_>,
    meter: &Meter<'_>,
    tx: &zn_sql::Tx,
    mut page: Page,
    rows: NonZeroU32,
) -> Result<Computed, InstallError> {
    let (model, group) = (p.model, p.group);
    let loader = load::Loader {
        tx,
        registry: job.registry,
        visible: &load::Trusted,
        input_bytes: job.runtime.input_bytes(),
        hidden: false,
    };
    let mut kept: Vec<i64> = Vec::new();
    let mut without: Vec<i64> = Vec::new();
    let mut took = Duration::ZERO;
    let to_write = loop {
        if page.ids.is_empty() {
            break Vec::new();
        }
        let (batch, empty) = loader
            .judged(model, &page.ids, p.tree, false)
            .await
            .map_err(|e| over_input(e, group, model, &page, rows))?;
        if !empty.is_empty() {
            let found = empty.iter().filter_map(|e| page.ids.get(e.row).copied());
            let found: Vec<i64> = found.collect();
            page.leave_out(&found);
            without.extend(found);
            continue;
        }
        let mixes = mixed::found(job.registry, model, group, &page.ids, &batch);
        let computing = Instant::now();
        let computed = match meter.refused(group) {
            Some(refused) => Err(refused),
            None => compute(job, group, p.specs, batch).await,
        };
        took += computing.elapsed();
        match computed {
            Ok(result) => break changed(model, p.fields, p.specs, &result, &page)?,
            // Once: the records left hold none that mixes.
            Err(InstallError::Logic { error, .. })
                if kept.is_empty() && !mixes.is_empty() && mixed::refused(model, group, &error) =>
            {
                if !job.had.holds(model, group) {
                    let first = mixes.first().map(|&id| (id, id));
                    return Err(two_currencies(model, first, error));
                }
                page.leave_out(&mixes);
                kept = mixes;
            }
            Err(e) => return Err(past_limit(e, group, model, &page, rows)),
        }
    };
    Ok(Computed {
        page,
        to_write,
        kept,
        empty: without,
        took,
    })
}

/// `ZN-M160` for a new total of `model` whose rows mix currencies, in the records `rows` (first and
/// last).
fn two_currencies(
    model: &Model,
    rows: Option<(i64, i64)>,
    error: zn_runtime::LogicError,
) -> InstallError {
    InstallError::ComputeRefused(Box::new(Refused {
        model: model.id.clone(),
        rows,
        error: RefusedBy::Mixed(error),
    }))
}

/// `e`, the error of a page's compute call, as `ZN-M130` when the call ran past the logic deadline
/// (`logic.timeout`) or out of its memory limit (`logic.memory`), naming the page's rows; as
/// `ZN-M160` when a formula's total mixes currencies (`ZN-H871`, [`mixed::refused`]) in a record
/// its batch does not show ([`compute_page`] finds the others), naming the page's rows: that holds
/// the tenant, whose own rows need a person, and no other tenant waits for that; any other error
/// unchanged. The first two discard the runtime, and both usually mean the batch is too big for the
/// function, so both halve the page alike.
fn past_limit(
    e: InstallError,
    group: &Group,
    model: &Model,
    page: &Page,
    rows: NonZeroU32,
) -> InstallError {
    match e {
        InstallError::Logic {
            module,
            function,
            error,
        } if matches!(
            error.code,
            LogicCode::Timeout | LogicCode::Memory | LogicCode::InputBudget
        ) =>
        {
            InstallError::PageLimit(Box::new(PastLimit {
                model: model.id.clone(),
                module,
                function,
                rows: u32::try_from(page.ids.len()).unwrap_or(rows.get()),
                first: page.ids.first().copied().unwrap_or_default(),
                last: page.ids.last().copied().unwrap_or_default(),
                error,
            }))
        }
        InstallError::Logic { error, .. } if mixed::refused(model, group, &error) => {
            let rows = page.ids.first().copied().zip(page.ids.last().copied());
            two_currencies(model, rows, error)
        }
        other => other,
    }
}

/// Rows one page write sends in one statement: each row binds its id and one value per output
/// column, and the statement binds the tenant and, for each of `checked_refs` reference columns
/// whose new targets its filter checks ([`Pass::refs`]), two more (the work rows' model and the
/// array of ids, whatever the rows), within the protocol's `zn_sql::render::MAX_PARAMS`. A page of
/// [`crate::PageRows::DEFAULT`] rows is one statement up to 31 output columns, a page of
/// [`crate::PageRows::MAX`] up to 5, checked references or not.
fn write_rows(columns: usize, checked_refs: usize) -> usize {
    let fixed = checked_refs.saturating_mul(2).saturating_add(1);
    (zn_sql::render::MAX_PARAMS.saturating_sub(fixed) / columns.saturating_add(1)).max(1)
}

/// The retries of a page whose transaction waits `lock` for a held row: `retry` (made for the install
/// pool's 5 s lock wait, `zn_sql::db::INSTALL_LOCK`) stretched to as many tries as keep the same
/// patience with the shorter wait, pausing at most 1 s between them, so a page that keeps finding a
/// row held waits as long in all as it did before but holds its rows for at most `lock` at a time.
/// Never fewer tries than `retry` has, and one try stays one try. The patience counted is the
/// longest: every lock wait plus every pause in full.
#[must_use]
pub fn page_retry(retry: Retry, lock: Duration) -> Retry {
    if retry.attempts <= 1 {
        return retry;
    }
    let patience = |r: &Retry, wait: Duration| -> Duration {
        (0..r.attempts.saturating_sub(1))
            .map(|n| r.delay(n))
            .fold(wait.saturating_mul(r.attempts), Duration::saturating_add)
    };
    let budget = patience(&retry, zn_sql::db::INSTALL_LOCK);
    let mut page = Retry {
        attempts: retry.attempts,
        first_delay: retry.first_delay,
        max_delay: retry.max_delay.min(Duration::from_secs(1)),
    };
    // Bounded: each try adds at least the lock wait, 1 ms or more.
    while patience(&page, lock) < budget && page.attempts < MAX_PAGE_TRIES {
        page.attempts += 1;
    }
    page
}

/// The most tries [`page_retry`] gives a page.
const MAX_PAGE_TRIES: u32 = 100_000;

// ── Page budget (docs/decisions.md section 5 "Recompute pages", "Page budget") ──

/// Committed pages in a row held within half the budget after which the rows double.
const CALM_PAGES: u32 = 4;

/// The rows of one pass's pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pacer {
    /// The most rows a page asks for: the configured rows, halved for good by each compute call
    /// past a logic limit.
    ceiling: NonZeroU32,
    /// The rows the next page asks for, at most `ceiling`: halved by a page past the budget or a
    /// cancelled statement, doubled after [`CALM_PAGES`] calm pages in a row.
    rows: NonZeroU32,
    /// Committed pages in a row held within half the budget since the rows last changed.
    calm: u32,
}

/// What a committed page did to the rows of the pages after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pace {
    /// The rows stay.
    Within,
    /// It held its rows past the budget: the next pages ask for these rows.
    Halve(NonZeroU32),
    /// It held them past the budget with one row, which cannot shrink: the rows stay.
    Smallest,
    /// It was the last of [`CALM_PAGES`] calm pages in a row: the next pages ask for these rows.
    Grow(NonZeroU32),
}

impl Pacer {
    fn new(rows: NonZeroU32) -> Self {
        Self {
            ceiling: rows,
            rows,
            calm: 0,
        }
    }

    /// After a page that held `read` rows for `held` against `budget`: past the budget the next
    /// pages ask for half the rows it held (the last page may hold fewer than asked), rounded
    /// down, unless it held one; within half the budget it counts as calm, and the last of
    /// [`CALM_PAGES`] calm pages in a row doubles the rows up to the ceiling; in between (and at
    /// the budget) the rows stay. A stall that has nothing to do with the page's size (a lock
    /// wait, a slow fsync, a noisy machine) therefore costs a few smaller pages, never the rest of
    /// the pass; every row is still recomputed.
    fn committed(&mut self, held: Duration, budget: Duration, read: u32) -> Pace {
        if held > budget {
            self.calm = 0;
            let rows = NonZeroU32::new(read).map_or(self.rows, |r| r.min(self.rows));
            return halve(rows).map_or(Pace::Smallest, |half| {
                self.rows = half;
                Pace::Halve(half)
            });
        }
        if held > budget / 2 {
            self.calm = 0;
            return Pace::Within;
        }
        self.calm = self.calm.saturating_add(1);
        if self.calm < CALM_PAGES || self.rows >= self.ceiling {
            return Pace::Within;
        }
        self.calm = 0;
        self.rows = self
            .rows
            .saturating_mul(NonZeroU32::MIN.saturating_add(1))
            .min(self.ceiling);
        Pace::Grow(self.rows)
    }

    /// After a compute call past a logic limit, halved to `half` ([`next_try`]): the ceiling for
    /// the rest of the pass.
    fn limited(&mut self, half: NonZeroU32) {
        self.ceiling = half;
        self.rows = half;
        self.calm = 0;
    }

    /// After a statement cancelled by the page's statement bound: half the rows, or `None` at one
    /// row (a page of one row runs without that bound, so its cancel came from elsewhere).
    fn cancelled(&mut self) -> Option<NonZeroU32> {
        let half = halve(self.rows)?;
        self.rows = half;
        self.calm = 0;
        Some(half)
    }
}

/// Counts `page` in `paging` and paces the rows of the pages after it ([`Pacer::committed`];
/// a halving and a growth are logged).
fn committed(job: &Job<'_>, step: &str, page: &Paged, pacer: &mut Pacer, paging: &mut Paging) {
    paging.pages += 1;
    paging.longest_page = paging.longest_page.max(page.took);
    paging.longest_compute = paging.longest_compute.max(page.compute);
    match pacer.committed(page.held, job.page_budget, page.rows) {
        Pace::Within => {}
        Pace::Halve(half) => {
            tracing::warn!(
                tenant = job.tenant.0,
                step,
                rows = page.rows,
                half = half.get(),
                held_ms = page.held.as_millis(),
                budget_ms = job.page_budget.as_millis(),
                "a recompute page held its rows past the page budget; halving the next pages"
            );
            paging.overruns += 1;
        }
        Pace::Smallest => paging.overruns += 1,
        Pace::Grow(rows) => {
            tracing::info!(
                tenant = job.tenant.0,
                step,
                rows = rows.get(),
                "recompute pages held their rows well within the page budget; doubling the rows"
            );
            paging.growths += 1;
        }
    }
}

/// After a page whose compute call ran past a logic limit: halves the pass's ceiling, gives a
/// page of one row its one more try, or holds the tenant.
///
/// # Errors
/// `ZN-M130` when the page of one row is held.
fn limited(
    job: &Job<'_>,
    step: &str,
    page: Box<PastLimit>,
    pacer: &mut Pacer,
    here: &mut Tried,
    paging: &mut Paging,
) -> Result<(), InstallError> {
    let next = match next_try(page.rows, pacer.rows, *here) {
        // A batch over the input limit stays over on another try: a page of one row holds at once.
        Next::Again if page.error.code == LogicCode::InputBudget => Next::Hold,
        next => next,
    };
    match next {
        Next::Halve(half) => {
            tracing::warn!(
                tenant = job.tenant.0,
                step,
                rows = page.rows,
                half = half.get(),
                error = %page,
                "a recompute page ran past a logic limit; trying it at half the rows"
            );
            pacer.limited(half);
            here.halved = true;
            paging.halvings += 1;
            Ok(())
        }
        Next::Again => {
            tracing::warn!(
                tenant = job.tenant.0,
                step,
                error = %page,
                "a recompute page of one row ran past a logic limit; one more try"
            );
            here.again = true;
            paging.second_tries += 1;
            Ok(())
        }
        Next::Hold => Err(InstallError::PageLimit(page)),
    }
}

/// Whether `e` is a statement cancelled by its `statement_timeout` (`57014`).
fn cancelled(e: &InstallError) -> bool {
    matches!(e, InstallError::Db { error, .. } if error.sqlstate() == Some(QUERY_CANCELED))
}

/// `query_canceled`: a statement ran past `statement_timeout`.
const QUERY_CANCELED: &str = "57014";

/// After a page of more than one row whose statement ran past the page's statement bound (rolled
/// back: its transaction is dropped, as after a lock wait): the next try asks for half the rows.
fn halved_after_cancel(
    job: &Job<'_>,
    step: &str,
    e: &InstallError,
    pacer: &mut Pacer,
    paging: &mut Paging,
) {
    let rows = pacer.rows.get();
    if let Some(half) = pacer.cancelled() {
        tracing::warn!(
            tenant = job.tenant.0,
            step,
            rows,
            half = half.get(),
            statement_ms = job.page_statement.as_millis(),
            error = %e,
            "a recompute page's statement ran past its bound; trying it at half the rows"
        );
        paging.cancels += 1;
    }
}

/// The `statement_timeout` of a recompute page of more than one row: the page lock wait plus the
/// page budget, so a statement that waited out the lock wait still has the budget to finish (less,
/// when the cap below leaves under the budget over the lock wait; with no room a held row cancels it
/// and the page is halved), but at most the request writers' lock wait `writers` less 1 ms, so no
/// single statement of a page holds a user's edit as long as that edit waits, and never under 1 ms.
#[must_use]
pub fn statement_ceiling(page_lock: Duration, budget: Duration, writers: Duration) -> Duration {
    let floor = Duration::from_millis(1);
    page_lock
        .saturating_add(budget)
        .min(writers.saturating_sub(floor))
        .max(floor)
}

/// What times a recompute page's hold: the wall clock, or, in builds with the feature
/// `test-clock`, a script ([`crate::PageClock`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Clock {
    #[default]
    Wall,
    #[cfg(feature = "test-clock")]
    Holds(Arc<[Duration]>),
    /// The wall clock, and compute calls answered in turn by a script of refused builds
    /// ([`crate::PageClock::Refused`]).
    #[cfg(feature = "test-clock")]
    Refused(Arc<[Option<Duration>]>),
}

impl Clock {
    /// The clock `options` asks for.
    #[cfg_attr(
        not(feature = "test-clock"),
        expect(unused_variables, reason = "only the test clock reads the options")
    )]
    pub(crate) fn of(options: &crate::Options) -> Self {
        #[cfg(feature = "test-clock")]
        if let crate::PageClock::Holds(holds) = &options.page_clock {
            return Self::Holds(holds.as_slice().into());
        }
        #[cfg(feature = "test-clock")]
        if let crate::PageClock::Refused(script) = &options.page_clock {
            return Self::Refused(script.as_slice().into());
        }
        Self::Wall
    }
}

/// One pass's clock of page holds.
struct Meter<'a> {
    clock: &'a Clock,
    /// How many holds a scripted clock has given.
    #[cfg(feature = "test-clock")]
    given: AtomicUsize,
    /// How many compute calls a script of refused builds has answered or let through.
    #[cfg(feature = "test-clock")]
    calls: AtomicUsize,
}

impl<'a> Meter<'a> {
    fn new(clock: &'a Clock) -> Self {
        Self {
            clock,
            #[cfg(feature = "test-clock")]
            given: AtomicUsize::new(0),
            #[cfg(feature = "test-clock")]
            calls: AtomicUsize::new(0),
        }
    }

    /// How long a page that took its first row lock at `since` held its rows, read at its
    /// commit: by the wall clock, or the script's next hold.
    fn held(&self, since: Instant) -> Duration {
        match self.clock {
            Clock::Wall => since.elapsed(),
            #[cfg(feature = "test-clock")]
            Clock::Refused(_) => since.elapsed(),
            #[cfg(feature = "test-clock")]
            Clock::Holds(holds) => {
                let n = self.given.fetch_add(1, Ordering::Relaxed);
                holds
                    .get(n)
                    .or_else(|| holds.last())
                    .copied()
                    .unwrap_or_default()
            }
        }
    }

    /// The answer a script of refused builds gives the pass's next compute call
    /// ([`crate::PageClock::Refused`]): a refused build of `group`'s module, carrying the rest of
    /// its window as the engine pool's refusal does; `None`: make the call.
    #[cfg_attr(
        not(feature = "test-clock"),
        expect(
            unused_variables,
            clippy::unused_self,
            reason = "only a scripted clock refuses a call"
        )
    )]
    fn refused(&self, group: &Group) -> Option<InstallError> {
        #[cfg(feature = "test-clock")]
        if let Clock::Refused(script) = self.clock {
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            if let Some(Some(wait)) = script.get(n) {
                let error = zn_runtime::LogicError::new(
                    LogicCode::Unavailable,
                    "a scripted refused build of the module's runtime",
                )
                .retry_in(*wait);
                return Some(InstallError::Logic {
                    module: group.module.clone(),
                    function: group.function.clone(),
                    error,
                });
            }
        }
        None
    }
}

// ── Pages over the logic input limit (RT-5) ──

/// `e`, the error of loading a page's batch, as `ZN-M130` when the batch is over the logic engine's
/// input limit (`logic.input_budget`, found while it was read) or its rows got no answer memory
/// (`ZN-S335`, which a big batch meets before the limit), naming the page's rows and the group's
/// function, so the page is halved like one past the deadline; any other error as it is.
fn over_input(
    e: zn_logic::LogicFault,
    group: &Group,
    model: &Model,
    page: &Page,
    rows: NonZeroU32,
) -> InstallError {
    let error = match e {
        zn_logic::LogicFault::Budget { limit, read, .. } => {
            zn_logic::error::over_input(limit, read)
        }
        zn_logic::LogicFault::Db {
            error: error @ zn_sql::DbError::AnswerMemory { .. },
            ..
        } => zn_logic::error::over_memory(&error),
        other => return other.into(),
    };
    let logic = InstallError::Logic {
        module: group.module.clone(),
        function: group.function.clone(),
        error,
    };
    past_limit(logic, group, model, page, rows)
}

// ── Recomputed values the database refuses (SDK-12) ──

/// A database refusal of a page's computed values: `ZN-M160` for an integrity error (class `23`),
/// which holds the tenant (a retry never gets past it), else `ZN-M080`.
fn refused(model: &Model, page: &Page) -> impl FnOnce(DbError) -> InstallError {
    let model = model.id.clone();
    let first = page.ids.first().copied().unwrap_or_default();
    let last = page.ids.last().copied().unwrap_or_default();
    move |error| {
        // A computed amount that does not fit its currency (docs/decisions.md 7.20 part 4) is
        // refused data too: a retry never gets past it.
        if error.sqlstate().is_some_and(|s| s.starts_with("23"))
            || matches!(error, DbError::Money { .. })
        {
            InstallError::ComputeRefused(Box::new(Refused {
                model,
                rows: Some((first, last)),
                error: RefusedBy::Db(error),
            }))
        } else {
            InstallError::Db {
                step: format!("writing {model}"),
                error,
            }
        }
    }
}

#[cfg(test)]
mod tests;

// ── A refused build waited out once (#559) ──

/// How long to wait before trying a page again whose compute call was refused because the
/// tenant's last build of the module's runtime failed (`logic.unavailable` carrying the rest of
/// its window, docs/decisions.md 2.1 "Failed builds back off"): that rest, at most `cap`
/// ([`Runtime::load_backoff`], `ZN_LOGIC_LOAD_BACKOFF_MS`). `None` for every other error, a busy
/// pool's `logic.unavailable` included: it carries no window.
fn refused_build(e: &InstallError, cap: Duration) -> Option<Duration> {
    match e {
        InstallError::Logic { error, .. } if error.code == LogicCode::Unavailable => {
            error.retry_after().map(|wait| wait.min(cap))
        }
        _ => None,
    }
}

/// Waits out a refused build once before the same page is tried again (its transaction already
/// rolled back, so it holds nothing while it waits): a loaded host that failed one build usually
/// builds the next, and the wait is bounded by the backoff cap.
async fn wait_out_build(job: &Job<'_>, step: &str, e: &InstallError, wait: Duration) {
    tracing::warn!(
        tenant = job.tenant.0,
        step,
        wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
        error = %e,
        "a recompute page's compute call met a refused build; waiting it out once"
    );
    tokio::time::sleep(wait).await;
}

// ── computed references to records being deleted | docs/decisions.md 2.2 "Deletes too big for one request" ──

/// Writes a page's `to_write` rows: one statement, or more when the values and the filter's binds
/// pass the protocol's bind parameters ([`write_rows`]). With [`Pass::refs`], each write refuses a
/// reference it newly sets that points at a record a delete job is deleting, in its own filter
/// ([`zn_logic::effects::ref_checks`], no statement more); `Some` with every checked column's new
/// targets as soon as a write leaves rows out, the rest unwritten: the write cannot tell which
/// check left a row out, so the tenant waits until none of them is being deleted.
async fn write_changed(
    job: &Job<'_>,
    p: &Pass<'_>,
    tx: &zn_sql::Tx,
    page: &Page,
    mut to_write: Vec<Changed>,
) -> Result<Option<Vec<zn_logic::effects::Checked>>, InstallError> {
    let model = p.model;
    // The stored values the references are compared with, only when they are checked.
    let current: HashMap<i64, Vec<Option<Value>>> = if p.refs {
        page.ids
            .iter()
            .copied()
            .zip(page.current.iter().cloned())
            .collect()
    } else {
        HashMap::new()
    };
    let checked = if p.refs {
        zn_logic::effects::checked_columns(job.registry, model, p.columns)
    } else {
        0
    };
    let most = write_rows(p.columns.len(), checked);
    let per = job.write_rows.map_or(most, |n| n.get().min(most));
    // Every computed amount is fitted to its currency in the writing statement (7.20 part 4).
    let money = pass_fits(job.registry, job.plan, model, p.columns, p.later)?;
    while !to_write.is_empty() {
        let rest = to_write.split_off(to_write.len().min(per));
        let (filter, checked) = if p.refs {
            zn_logic::effects::ref_checks(job.registry, model, p.columns, &to_write, &current)?
        } else {
            (Cond::True, Vec::new())
        };
        let sent = to_write.len();
        let wrote = tx
            .update(&Update {
                tenant: job.tenant,
                from: TableRef {
                    table: model.table.clone(),
                    alias: ident("r")?,
                },
                columns: p.columns.to_vec(),
                computed: Vec::new(),
                rows: to_write,
                filter,
                old: Vec::new(),
                money: money.clone(),
            })
            .await
            .map_err(refused(model, page))?;
        if !checked.is_empty() && usize::try_from(wrote).ok() != Some(sent) {
            return Ok(Some(checked));
        }
        to_write = rest;
    }
    Ok(None)
}

// ── A currency the pass writes: re-fits a later pass recomputes (docs/decisions.md 7.20, #940) ──

/// The money fits of a pass's writes of `columns` of `model`, given the groups this run schedules
/// `later`. A computed amount the pass leaves out while it writes its currency is left out of the
/// statement when its own group runs later in this run, or its depends reach that currency
/// ([`zn_engine::money::fits_deferring`]): each page commits alone, so nothing can wait in memory.
/// The later pass writes a changed value through the fit (refused as `ZN-M160`); a value it leaves
/// unchanged is counted by the stored-values step right after the recomputes (`ZN-H870`, kept until
/// next written, 7.20 part 15). Any other amount is fitted in the statement, on its final value.
///
/// # Errors
/// `ZN-H873` or `ZN-F299` as [`zn_engine::money::fits_deferring`] refuses them.
fn pass_fits(
    registry: &Registry,
    plan: &Plan,
    model: &Model,
    columns: &[Ident],
    later: &[Due],
) -> Result<Vec<zn_sql::query::Fit>, InstallError> {
    let scheduled = |f: &RegistryField| {
        later.iter().any(|d| {
            d.model == model.handle() && d.group(plan).is_some_and(|g| g.fields.contains(&f.name))
        })
    };
    zn_engine::money::fits_deferring(
        registry,
        model,
        columns,
        zn_engine::money::Write::Update,
        scheduled,
    )
    .map(|(now, _)| now)
    .map_err(|e| InstallError::Value {
        model: model.id.clone(),
        field: match &e {
            zn_engine::money::Refusal::Decimals { field } => field.clone(),
            zn_engine::money::Refusal::Internal(_) => String::new(),
        },
        message: format!(
            "{}: the amounts cannot be fitted to their currency",
            e.code()
        ),
    })
}

// ── Older totals whose rows mix currencies (docs/decisions.md 7.20 part 5) | #996 ──

/// The stored computes of `target` whose column the tenant already has, by its record of each
/// module (`before`): their stable id was there with a column. The stored value alone does not
/// tell: a new required field starts at its default.
#[must_use]
pub(crate) fn had_before(
    target: &[Manifest],
    before: &BTreeMap<String, crate::record::Installed>,
) -> mixed::Had {
    let column = |f: &Field| f.compute.as_ref().is_none_or(|c| c.store);
    let mut had = Vec::new();
    for manifest in target {
        let Some(old) = before.get(&manifest.module.name).map(|b| &b.manifest) else {
            continue;
        };
        // An own model by its stable id and an extension by the id its target has now, since a
        // release may rename both.
        let models = manifest.models.iter().filter_map(|m| {
            let was = old.models.iter().find(|o| o.stable_id == m.stable_id)?;
            Some((&m.id, &m.fields, &was.fields))
        });
        let extensions = manifest.extensions.iter().filter_map(|e| {
            let was = old.extensions.iter().find(|o| {
                let installed = before.values().map(|b| &b.manifest);
                zn_schema::current_id(installed, target, &o.target) == e.target
            })?;
            Some((&e.target, &e.fields, &was.fields))
        });
        for (model, fields, was) in models.chain(extensions) {
            let kept: BTreeSet<u32> = was
                .iter()
                .filter(|f| column(f))
                .map(|f| f.stable_id)
                .collect();
            had.extend(
                fields
                    .iter()
                    .filter(|f| f.compute.as_ref().is_some_and(|c| c.store))
                    .filter(|f| kept.contains(&f.stable_id))
                    .map(|f| (model.clone(), f.name.clone())),
            );
        }
    }
    had.into_iter().collect()
}

/// Logs each total of `kept` with its count and first records.
pub(crate) fn log_kept(tenant: zn_sql::query::TenantId, kept: &mixed::KeptTotals) {
    for (model, field, records) in kept.iter() {
        tracing::warn!(
            code = "ZN-H871",
            tenant = tenant.0,
            model,
            field,
            count = records.count,
            first = ?records.first,
            "totals kept as stored: their rows are in two currencies"
        );
    }
}

// ── Records that read a required field without a value (docs/decisions.md 5) | #1083 ──

/// Logs the records whose `what` (a compute or a constraint) was passed over, with their count and
/// the first of them, never a value.
pub(crate) fn log_empty(
    tenant: zn_sql::query::TenantId,
    what: &'static str,
    left: &mixed::KeptTotals,
) {
    for (model, name, records) in left.iter() {
        tracing::warn!(
            tenant = tenant.0,
            model,
            what,
            name,
            count = records.count,
            first = ?records.first,
            "records passed over: a required field their logic reads holds no value"
        );
    }
}
