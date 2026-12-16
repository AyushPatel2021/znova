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
//! what it did, and the next page asks for half the rows it held, which stay halved for the rest
//! of the pass as well; a page of one row past it changes nothing. Framework writes leave
//! `version`, `updated_at` and `updated_by` alone: no user changed the record.
//!
//! A new logic constraint does not check existing rows; it holds from the next write of each.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use zn_engine::manifest::{Field, Manifest};
use zn_engine::registry::{Field as RegistryField, Model, ModelRef, Registry};
use zn_logic::plan::{Group, Plan, Target};
use zn_logic::{Runtime, load, values};
use zn_runtime::{Batch, Call, ColumnSpec, Expect, LogicCode, Output};
use zn_sql::query::{CmpOp, Col, Cond, Dir, OrderBy, Select, TableRef, Update, Value};
use zn_sql::{Db, Ident, Opening};

use crate::apply::Retry;
use crate::error::{InstallError, PastLimit};
use crate::pages::PageClock;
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
    /// What times a page's hold against `page_budget` ([`crate::PageClock`]).
    pub page_clock: PageClock,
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
}

/// Recomputes `due` for the job's tenant; returns how many rows changed and adds its pages to
/// `paging`.
///
/// # Errors
/// `ZN-M080` database, `ZN-M081` logic, `ZN-M083` a value that does not fit, `ZN-M079` a group the
/// plan does not hold or whose module has no logic.
pub(crate) async fn run(job: &Job<'_>, due: Due, paging: &mut Paging) -> Result<u64, InstallError> {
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
        "recompute:{}:{}:{}:{}",
        job.target_sha256, model.id, group.module, group.function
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
    };
    let mut written = 0;
    let retry = page_retry(job.retry, job.page_lock);
    let mut rows = job.rows;
    // Times each page's hold against the page budget, for the whole pass.
    let meter = Meter::new(job.page_clock);
    // What the page at the cursor met past the deadline or the memory limit so far: reset when
    // the cursor moves.
    let mut here = Tried::default();
    // Each page is one transaction, tried again from its cursor after a lost deadlock or a row held
    // past the page lock wait (rolled back, so it holds nothing while it pauses), and at half its
    // rows after a compute call past the deadline or the memory limit (rolled back too; the engine
    // discarded that runtime, so the next call loads a fresh one). The rows only ever shrink in a
    // pass, so it sees at most log2(rows) + 1 calls past either limit before it ends or holds the
    // tenant, and a page of one row on its first try at the cursor gets one more (`next_try`).
    loop {
        let tried = retrying_counted(retry, &step, &mut paging.lock_retries, async || {
            one_page(job, &pass, &meter, cursor, rows).await
        })
        .await;
        match tried {
            Ok(Some(page)) => {
                written += page.written;
                cursor = page.last;
                here = Tried::default();
                rows = committed(job, &step, &page, rows, paging);
            }
            Ok(None) => return Ok(written),
            Err(InstallError::PageLimit(page)) => match next_try(page.rows, rows, here) {
                Next::Halve(half) => {
                    tracing::warn!(
                        tenant = job.tenant.0,
                        step,
                        rows = page.rows,
                        half = half.get(),
                        error = %page,
                        "a recompute page ran past a logic limit; trying it at half the rows"
                    );
                    rows = half;
                    here.halved = true;
                    paging.halvings += 1;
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
                }
                Next::Hold => return Err(InstallError::PageLimit(page)),
            },
            Err(e) => return Err(e),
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
}

/// Recomputes the page after `cursor` in one transaction, advancing the step's cursor with it;
/// returns what the page did, or `None` past the last row.
async fn one_page(
    job: &Job<'_>,
    p: &Pass<'_>,
    meter: &Meter,
    cursor: i64,
    rows: NonZeroU32,
) -> Result<Option<Paged>, InstallError> {
    let model = p.model;
    let started = Instant::now();
    // The page lock wait rides in the BEGIN text: no statement more.
    let opening = Opening {
        statement: None,
        lock: Some(job.page_lock),
    };
    let tx = job
        .db
        .begin_with(job.tenant, opening)
        .await
        .map_err(InstallError::db("opening a transaction"))?;
    // The page holds its first row from this read on: its hold is timed from here to the commit.
    let locking = meter.now();
    let page = page(&tx, model, p.columns, cursor, rows).await?;
    let Some(&last) = page.ids.last() else {
        tx.rollback()
            .await
            .map_err(InstallError::db("ending a read"))?;
        return Ok(None);
    };
    let batch = load::load(
        &tx,
        job.registry,
        model,
        &page.ids,
        p.tree,
        false,
        &load::Trusted,
    )
    .await?;
    let computing = Instant::now();
    let result = match compute(job, p.group, p.specs, batch).await {
        Ok(result) => result,
        Err(e) => {
            // Ended here rather than dropped, so the connection stays open for the next try.
            if let Err(rolled) = tx.rollback().await {
                tracing::warn!(error = %rolled, "ending a page whose compute failed");
            }
            return Err(past_limit(e, model, &page, rows));
        }
    };
    let compute_took = computing.elapsed();
    let mut to_write = changed(model, p.fields, p.specs, &result, &page)?;
    let written = to_write.len() as u64;
    // One statement, or more when the page's values pass the protocol's bind parameters.
    let most = write_rows(p.columns.len());
    let per = job.write_rows.map_or(most, |n| n.get().min(most));
    while !to_write.is_empty() {
        let rest = to_write.split_off(to_write.len().min(per));
        tx.update(&Update {
            tenant: job.tenant,
            from: TableRef {
                table: model.table.clone(),
                alias: ident("r")?,
            },
            columns: p.columns.to_vec(),
            computed: Vec::new(),
            rows: to_write,
            filter: Cond::True,
        })
        .await
        .map_err(InstallError::db(format!("writing {}", model.id)))?;
        to_write = rest;
    }
    record::advance(&tx, &p.group.module, p.step, last).await?;
    tx.commit().await.map_err(InstallError::db(format!(
        "committing a page of {}",
        model.id
    )))?;
    let held = meter.now().saturating_sub(locking);
    Ok(Some(Paged {
        last,
        written,
        took: started.elapsed(),
        compute: compute_took,
        rows: u32::try_from(page.ids.len()).unwrap_or(rows.get()),
        held,
    }))
}

/// `e`, the error of a page's compute call, as `ZN-M130` when the call ran past the logic deadline
/// (`logic.timeout`) or out of its memory limit (`logic.memory`), naming the page's rows; any other
/// error unchanged. Both discard the runtime, and both usually mean the batch is too big for the
/// function, so both halve the page alike.
fn past_limit(e: InstallError, model: &Model, page: &Page, rows: NonZeroU32) -> InstallError {
    match e {
        InstallError::Logic {
            module,
            function,
            error,
        } if matches!(error.code, LogicCode::Timeout | LogicCode::Memory) => {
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
        other => other,
    }
}

/// Rows one page write sends in one statement: each row binds its id and one value per output
/// column, and the statement binds the tenant, within the protocol's `zn_sql::render::MAX_PARAMS`.
/// A page of [`crate::PageRows::DEFAULT`] rows is one statement up to 31 output columns, a page of
/// [`crate::PageRows::MAX`] up to 5.
fn write_rows(columns: usize) -> usize {
    ((zn_sql::render::MAX_PARAMS - 1) / columns.saturating_add(1)).max(1)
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

// ── Page budget (docs/decisions.md section 5 "Recompute pages") ──

/// After a page committed: whether the pages after it keep their rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pace {
    /// It held its rows within the budget: the rows stay.
    Within,
    /// It held them past the budget: the next pages ask for these rows.
    Halve(NonZeroU32),
    /// It held them past the budget with one row, which cannot shrink: the rows stay.
    Smallest,
}

/// What follows a page that held `read` rows (of `asked`) for `held` against `budget`: within it
/// (at the budget included) nothing changes; past it the next pages ask for half the rows it held
/// (the last page may hold fewer than asked), rounded down, unless it held one. The rows only ever
/// shrink in a pass, so a pass halves at most log2(rows) times, overruns and compute limits
/// together, and every row is still recomputed.
fn pace(held: Duration, budget: Duration, read: u32, asked: NonZeroU32) -> Pace {
    if held <= budget {
        return Pace::Within;
    }
    let rows = NonZeroU32::new(read).map_or(asked, |r| r.min(asked));
    halve(rows).map_or(Pace::Smallest, Pace::Halve)
}

/// Counts `page`, which committed when `rows` were asked for, in `paging`, and returns the rows of
/// the pages after it: halved when it held its rows past the job's page budget ([`pace`]; logged).
fn committed(
    job: &Job<'_>,
    step: &str,
    page: &Paged,
    rows: NonZeroU32,
    paging: &mut Paging,
) -> NonZeroU32 {
    paging.pages += 1;
    paging.longest_page = paging.longest_page.max(page.took);
    paging.longest_compute = paging.longest_compute.max(page.compute);
    match pace(page.held, job.page_budget, page.rows, rows) {
        Pace::Within => rows,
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
            half
        }
        Pace::Smallest => {
            paging.overruns += 1;
            rows
        }
    }
}

/// The clock of one pass's page holds ([`PageClock`]): readings as the time since the pass began.
struct Meter {
    clock: PageClock,
    origin: Instant,
    /// How many readings a [`PageClock::Steps`] clock has given.
    readings: AtomicU64,
}

impl Meter {
    fn new(clock: PageClock) -> Self {
        Self {
            clock,
            origin: Instant::now(),
            readings: AtomicU64::new(0),
        }
    }

    /// The time since the pass began: by the wall clock, or one step more than the last reading.
    fn now(&self) -> Duration {
        match self.clock {
            PageClock::Wall => self.origin.elapsed(),
            PageClock::Steps(step) => {
                let n = self.readings.fetch_add(1, Ordering::Relaxed);
                step.saturating_mul(u32::try_from(n).unwrap_or(u32::MAX))
            }
        }
    }
}

#[cfg(test)]
mod tests;
